use super::{Config, DEADLINE, LIMIT, Result, relay, tls};
use anyhow::{Context, bail, ensure};
use serde::{Serialize, de::DeserializeOwned};
use std::{
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt, symlink},
    path::{Path, PathBuf},
};

#[cfg(test)]
mod tests;

pub(super) fn open(path: &Path) -> Result<PathBuf> {
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path)?;
    let path = fs::canonicalize(path)?;
    private_directory(&path)?;
    let releases = path.join("releases");
    match fs::DirBuilder::new().mode(0o700).create(&releases) {
        Ok(()) => (),
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => (),
        Err(error) => return Err(error.into()),
    }
    private_directory(&releases)?;
    Ok(path)
}

fn private_directory(path: &Path) -> Result<()> {
    let metadata = fs::symlink_metadata(path)?;
    ensure!(
        metadata.is_dir()
            && metadata.uid() == rustix::process::geteuid().as_raw()
            && metadata.mode() & 0o077 == 0,
        "State directory must belong to this user and have mode 0700"
    );
    Ok(())
}

pub(super) fn lock(state: &Path) -> Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags((rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::NONBLOCK).bits() as i32)
        .open(state.join("lock"))?;
    let metadata = file.metadata()?;
    ensure!(
        metadata.is_file()
            && metadata.nlink() == 1
            && metadata.uid() == rustix::process::geteuid().as_raw(),
        "Expected a regular state lock owned by this user"
    );
    file.set_permissions(fs::Permissions::from_mode(0o600))?;
    // Keep flock compatibility with existing deployments.
    file.try_lock().map_err(|error| match error {
        std::fs::TryLockError::WouldBlock => anyhow::anyhow!("Relay state is in use"),
        std::fs::TryLockError::Error(error) => error.into(),
    })?;
    Ok(file)
}

fn source(path: &Path, private: bool) -> Result<(File, fs::Metadata)> {
    // Follow ACME symlinks, but do not block on a FIFO before checking its type.
    let source = OpenOptions::new()
        .read(true)
        .custom_flags(rustix::fs::OFlags::NONBLOCK.bits() as i32)
        .open(path)?;
    let metadata = source.metadata()?;
    ensure!(
        metadata.is_file() && metadata.len() <= LIMIT as u64,
        "Expected a regular file of at most 1 MiB"
    );
    ensure!(
        !private || metadata.mode() & 0o077 == 0,
        "Private key permits group or other access"
    );
    Ok((source, metadata))
}

pub(super) fn read(path: &Path, private: bool) -> Result<Vec<u8>> {
    let (source, metadata) = source(path, private)?;
    let mut data = Vec::with_capacity(metadata.len() as usize);
    source.take(LIMIT as u64 + 1).read_to_end(&mut data)?;
    ensure!(data.len() <= LIMIT, "File exceeds 1 MiB");
    Ok(data)
}

fn read_json<T: DeserializeOwned>(path: &Path) -> Result<T> {
    serde_json::from_slice(&read(path, false)?)
        .map_err(|_| anyhow::anyhow!("Invalid deployment JSON file"))
}

fn sync_directory(path: &Path) -> Result<()> {
    File::open(path)?.sync_all()?;
    Ok(())
}

fn atomic_file(path: &Path, data: &[u8]) -> Result<()> {
    ensure!(data.len() <= LIMIT, "File exceeds 1 MiB");
    let parent = path.parent().context("File has no parent directory")?;
    let mut temporary = tempfile::NamedTempFile::new_in(parent)?;
    temporary
        .as_file()
        .set_permissions(fs::Permissions::from_mode(0o600))?;
    temporary.as_file_mut().write_all(data)?;
    temporary.as_file().sync_all()?;
    temporary.persist(path).map_err(|error| error.error)?;
    sync_directory(parent)
}

fn write_json(path: &Path, value: &impl Serialize) -> Result<()> {
    let mut data = serde_json::to_vec(value)?;
    data.push(b'\n');
    atomic_file(path, &data)
}

fn validate_id(id: &str) -> Result<()> {
    ensure!(
        id.len() == 32
            && id
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)),
        "Invalid release ID"
    );
    Ok(())
}

pub(super) fn release(state: &Path, id: &str) -> Result<PathBuf> {
    validate_id(id)?;
    let path = state.join("releases").join(id);
    ensure!(
        fs::symlink_metadata(&path)?.is_dir(),
        "Release does not exist"
    );
    Ok(path)
}

pub(super) fn current(state: &Path) -> Result<String> {
    let target = fs::read_link(state.join("current"))?;
    let target = target.to_str().context("Invalid current release pointer")?;
    let id = target
        .strip_prefix("releases/")
        .context("Invalid current release pointer")?;
    release(state, id)?;
    Ok(id.to_owned())
}

pub(super) fn activate(state: &Path, id: &str) -> Result<()> {
    release(state, id)?;
    let temporary = state.join(format!(".current-{}", uuid::Uuid::new_v4().simple()));
    symlink(format!("releases/{id}"), &temporary)?;
    let result = (|| {
        fs::rename(&temporary, state.join("current"))?;
        sync_directory(state)
    })();
    let _ = fs::remove_file(temporary);
    result
}

pub(super) fn pending(state: &Path, old: &str, new: &str) -> Result<()> {
    release(state, old)?;
    release(state, new)?;
    write_json(
        &state.join("pending.json"),
        &serde_json::json!({"old": old, "new": new}),
    )
}

pub(super) fn clear_pending(state: &Path) -> Result<()> {
    match fs::remove_file(state.join("pending.json")) {
        Ok(()) => (),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => (),
        Err(error) => return Err(error.into()),
    }
    sync_directory(state)
}

pub(super) fn remember(state: &Path, id: &str) -> Result<()> {
    release(state, id)?;
    write_json(
        &state.join("previous.json"),
        &serde_json::json!({"release": id}),
    )
}

pub(super) fn previous(state: &Path) -> Result<String> {
    #[derive(serde::Deserialize)]
    struct Previous {
        release: String,
    }
    let previous: Previous = read_json(&state.join("previous.json"))?;
    release(state, &previous.release)?;
    Ok(previous.release)
}

fn exists(path: &Path) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error.into()),
    }
}

pub(super) fn ensure_clean(state: &Path) -> Result<()> {
    ensure!(
        !exists(&state.join("pending.json"))?,
        "Unfinished deployment requires offline recovery"
    );
    Ok(())
}

pub(super) fn config(state: &Path, id: &str) -> Result<Config> {
    read_json(&release(state, id)?.join("relay.json"))
}

pub(super) fn check_rollback(state: &Path, old: &str, target: &str) -> Result<()> {
    ensure!(
        config(state, target)?
            .approved
            .is_subset(&config(state, old)?.approved),
        "Rollback would restore admission; stage an explicit policy change instead"
    );
    Ok(())
}

pub(super) async fn preflight(directory: &Path) -> Result<()> {
    let config: Config = read_json(&directory.join("relay.json"))?;
    source(&directory.join(&config.certificate), false)?;
    source(&directory.join(&config.private_key), true)?;
    // Upstream diagnostics can contain private paths. Keep that error private.
    let report = tokio::time::timeout(DEADLINE, relay::preflight(&directory.join("relay.json")))
        .await
        .map_err(|_| anyhow::anyhow!("Relay preflight exceeded its deadline"))?
        .map_err(|_| anyhow::anyhow!("Relay preflight rejected the release"))?;
    ensure!(
        report.enabled && report.http_bind.port() != 0 && report.https_bind.port() != 0,
        "Deployment requires an enabled relay with fixed ports"
    );
    Ok(())
}

async fn snapshot(
    state: &Path,
    mut config: Config,
    certificate: &[u8],
    private_key: &[u8],
    probe_url: &str,
    ca: Option<&[u8]>,
    validate_tls: bool,
) -> Result<String> {
    ensure!(
        certificate.len() <= LIMIT
            && private_key.len() <= LIMIT
            && ca.is_none_or(|ca| ca.len() <= LIMIT),
        "File exceeds 1 MiB"
    );
    tls::validate_url(probe_url)?;
    let certificate_sha256 = tls::fingerprint(certificate)?;
    let id = uuid::Uuid::new_v4().simple().to_string();
    // A failed or cancelled snapshot removes only its own new release.
    let staged = tempfile::Builder::new()
        .prefix(&id)
        .rand_bytes(0)
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir_in(state.join("releases"))?;
    let directory = staged.path();
    atomic_file(&directory.join("relay.crt"), certificate)?;
    atomic_file(&directory.join("relay.key"), private_key)?;
    config.certificate = "relay.crt".into();
    config.private_key = "relay.key".into();
    write_json(&directory.join("relay.json"), &config)?;
    if let Some(ca) = ca {
        atomic_file(&directory.join("ca.crt"), ca)?;
    }
    write_json(
        &directory.join("deployment.json"),
        &tls::Deployment {
            probe_url: probe_url.to_owned(),
            custom_ca: ca.is_some(),
            certificate_sha256,
        },
    )?;
    preflight(directory).await?;
    if validate_tls {
        tls::validate(directory)?;
    }
    sync_directory(directory)?;
    sync_directory(&state.join("releases"))?;
    let _ = staged.keep();
    Ok(id)
}

pub(super) async fn stage(
    state: &Path,
    config_path: &Path,
    probe_url: &str,
    ca_file: Option<&Path>,
) -> Result<String> {
    let config_path = std::path::absolute(config_path)?;
    let config: Config = read_json(&config_path)?;
    let parent = config_path
        .parent()
        .context("Configuration has no parent directory")?;
    let certificate = read(&parent.join(&config.certificate), false)?;
    let private_key = read(&parent.join(&config.private_key), true)?;
    let ca = ca_file.map(|path| read(path, false)).transpose()?;
    snapshot(
        state,
        config,
        &certificate,
        &private_key,
        probe_url,
        ca.as_deref(),
        false,
    )
    .await
}

pub(super) async fn renewal(
    state: &Path,
    old: &str,
    certificate: &[u8],
    private_key: &[u8],
) -> Result<String> {
    ensure_clean(state)?;
    let directory = release(state, old)?;
    let deployment: tls::Deployment = read_json(&directory.join("deployment.json"))?;
    let ca = if deployment.custom_ca {
        Some(read(&directory.join("ca.crt"), false)?)
    } else {
        None
    };
    snapshot(
        state,
        config(state, old)?,
        certificate,
        private_key,
        &deployment.probe_url,
        ca.as_deref(),
        true,
    )
    .await
}

pub(super) async fn initialize(state: &Path, id: &str, recover: bool) -> Result<()> {
    let _lock = lock(state)?;
    preflight(&release(state, id)?).await?;
    if recover {
        ensure!(
            exists(&state.join("pending.json"))?,
            "No unfinished deployment to recover"
        );
        #[derive(serde::Deserialize)]
        struct Transaction {
            new: String,
        }
        let transaction: Transaction = read_json(&state.join("pending.json"))?;
        check_rollback(state, &transaction.new, id)?;
    } else if exists(&state.join("current"))? || exists(&state.join("pending.json"))? {
        bail!("Bootstrap requires an unused state directory");
    }
    activate(state, id)?;
    clear_pending(state)
}
