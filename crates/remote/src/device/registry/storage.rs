use super::{State, VERSION};
use crate::{EndpointId, Error, Result, SecretKey};
use rustix::fs::{Mode, OFlags, open};
use serde::Serialize;
use std::{
    fs::{self, File},
    io::{BufWriter, Read, Write},
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
};
use tempfile::TempDir;

const STATE: &str = "registry.json";
const MAX_STATE: u64 = 16 * 1024 * 1024;

fn invalid(message: &str) -> Error {
    Error::Invalid(message.into())
}

fn private_directory(dir: &Path) -> Result<File> {
    let fd = open(
        dir,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map_err(std::io::Error::from)?;
    let file = File::from(fd);
    if file.metadata()?.permissions().mode() & 0o077 != 0 {
        return Err(invalid("device directory must be private (mode 0700)"));
    }
    Ok(file)
}

fn private_file(path: &Path) -> Result<File> {
    let fd = open(
        path,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map_err(std::io::Error::from)?;
    let file = File::from(fd);
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.permissions().mode() & 0o077 != 0 || metadata.nlink() != 1 {
        return Err(invalid(
            "registry files must be private regular files without hard links",
        ));
    }
    Ok(file)
}

fn key(dir: &Path, name: &str) -> Result<SecretKey> {
    let mut file = private_file(&dir.join(name))?;
    if file.metadata()?.len() != 32 {
        return Err(invalid("expected a private 32-byte key file (mode 0600)"));
    }
    let mut bytes = [0; 32];
    file.read_exact(&mut bytes)?;
    Ok(SecretKey::from_bytes(&bytes))
}

pub(super) fn load(dir: &Path) -> Result<State> {
    private_directory(dir)?;
    let file = private_file(&dir.join(STATE))?;
    if file.metadata()?.len() > MAX_STATE {
        return Err(invalid("device registry exceeds its size limit"));
    }
    let mut bytes = Vec::new();
    file.take(MAX_STATE + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_STATE {
        return Err(invalid("device registry exceeds its size limit"));
    }
    // Decode the typed state first so duplicate fields are rejected too.
    let mut state: State = serde_json::from_slice(&bytes)
        .map_err(|err| Error::Invalid(format!("invalid device registry: {err}")))?;
    validate_format(
        &serde_json::from_slice(&bytes)
            .map_err(|err| Error::Invalid(format!("invalid device registry: {err}")))?,
    )?;
    state.upgrade();
    state.validate()?;
    if key(dir, "device.key")?.public() != state.device
        || key(dir, "owner.key")?.public() != state.owner
    {
        return Err(invalid("device registry does not match its key files"));
    }
    Ok(state)
}

fn validate_format(value: &serde_json::Value) -> Result<()> {
    // Wire grants permit omitted scopes. Stored grants must retain the explicit
    // null or scoped value written by this registry; omission must not widen them.
    let identity = |value: &serde_json::Value| -> Result<()> {
        let grant = value
            .get("grant")
            .and_then(serde_json::Value::as_object)
            .ok_or_else(|| invalid("stored identity is missing its grant"))?;
        if !grant.contains_key("session") || !grant.contains_key("expires") {
            return Err(invalid("stored grant is missing its authorization scope"));
        }
        Ok(())
    };
    let version = value.get("version").and_then(serde_json::Value::as_u64);
    if version == Some(u64::from(VERSION)) {
        for field in [
            "revoked",
            "require_explicit_approval",
            "generation",
            "invalidated",
            "tailnet",
        ] {
            if value.get(field).is_none() {
                return Err(invalid("current registry is missing enrollment state"));
            }
        }
    } else if version != Some(1) {
        return Err(invalid("unsupported registry version"));
    }
    if let Some(snapshot) = value.get("snapshot") {
        for role in ["devices", "apps", "publishers", "pending"] {
            if let Some(entries) = snapshot.get(role).and_then(serde_json::Value::as_object) {
                for entry in entries.values() {
                    identity(entry)?;
                }
            }
        }
        if let Some(guests) = snapshot
            .get("guests")
            .and_then(serde_json::Value::as_object)
        {
            for guest in guests.values() {
                identity(&guest["identity"])?;
            }
        }
    }
    if let Some(invitations) = value
        .get("invitations")
        .and_then(serde_json::Value::as_object)
    {
        for invitation in invitations.values() {
            identity(&invitation["identity"])?;
            if version == Some(u64::from(VERSION))
                && ["generation", "guest"]
                    .iter()
                    .any(|field| invitation.get(field).is_none())
            {
                return Err(invalid("stored invitation is missing its enrollment scope"));
            }
        }
    }
    Ok(())
}

pub(super) fn save(dir: &Path, state: &State) -> Result<()> {
    let directory = private_directory(dir)?;
    // Use a reserved namespace so interrupted writes cannot obstruct recovery.
    let mut temporary = tempfile::Builder::new()
        .prefix(".registry-")
        .suffix(".tmp")
        .tempfile_in(dir)?;
    serialize(temporary.as_file_mut(), state)?;
    temporary
        .persist(dir.join(STATE))
        .map_err(|err| Error::Io(err.error))?;
    directory
        .sync_all()
        .map_err(|err| Error::Uncertain(format!("device registry commit: {err}")))?;
    Ok(())
}

fn parent(path: &Path) -> Result<&Path> {
    if path.file_name().is_none() {
        return Err(invalid("device path must name a directory"));
    }
    Ok(path
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or(Path::new(".")))
}

fn stage(destination: &Path) -> Result<TempDir> {
    let directory = tempfile::Builder::new()
        .prefix(".device-")
        .tempdir_in(parent(destination)?)?;
    fs::set_permissions(directory.path(), fs::Permissions::from_mode(0o700))?;
    Ok(directory)
}

fn write_file(path: &Path, bytes: &[u8]) -> Result<()> {
    use std::os::unix::fs::OpenOptionsExt;
    let mut output = File::options()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?;
    output.write_all(bytes)?;
    output.sync_all()?;
    Ok(())
}

fn populate(directory: &Path, device: &SecretKey, owner: &SecretKey, state: &State) -> Result<()> {
    write_file(&directory.join("device.key"), &device.to_bytes())?;
    write_file(&directory.join("owner.key"), &owner.to_bytes())?;
    // Writing a new directory needs no replacement transaction.
    write_json(&directory.join(STATE), state)?;
    private_directory(directory)?.sync_all()?;
    Ok(())
}

fn serialize(output: &mut File, state: &impl Serialize) -> Result<()> {
    {
        let mut writer = BufWriter::new(&mut *output);
        serde_json::to_writer(&mut writer, state)
            .map_err(|err| Error::Io(std::io::Error::other(err)))?;
        writer.flush()?;
    }
    if output.metadata()?.len() > MAX_STATE {
        return Err(invalid("device registry exceeds its size limit"));
    }
    output.sync_all()?;
    Ok(())
}

fn write_json(path: &Path, state: &impl Serialize) -> Result<()> {
    use std::os::unix::fs::OpenOptionsExt;
    let mut output = File::options()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?;
    serialize(&mut output, state)
}

#[cfg(any(target_os = "linux", target_vendor = "apple"))]
fn rename(source: &Path, destination: &Path, replace: bool) -> Result<()> {
    use rustix::fs::{CWD, RenameFlags, renameat_with};
    let flags = if replace {
        RenameFlags::EXCHANGE
    } else {
        RenameFlags::NOREPLACE
    };
    renameat_with(CWD, source, CWD, destination, flags).map_err(std::io::Error::from)?;
    Ok(())
}

#[cfg(not(any(target_os = "linux", target_vendor = "apple")))]
fn rename(source: &Path, destination: &Path, replace: bool) -> Result<()> {
    // Never degrade an all-or-nothing key change to sequential file writes.
    let _ = (source, destination, replace);
    Err(invalid(
        "atomic offline registry publication requires renameat2 or renameatx_np",
    ))
}

fn publish(temporary: TempDir, destination: &Path, replace: bool) -> Result<()> {
    publish_with_sync(temporary, destination, replace, File::sync_all)
}

fn publish_with_sync(
    temporary: TempDir,
    destination: &Path,
    replace: bool,
    sync: impl Fn(&File) -> std::io::Result<()>,
) -> Result<()> {
    let parent = File::open(parent(destination)?)?;
    rename(temporary.path(), destination, replace)?;
    if let Err(err) = sync(&parent) {
        // The exchange may survive a crash. Keep both complete directories until
        // the caller resolves the uncertain result; dropping TempDir deletes one.
        let _ = temporary.keep();
        return Err(Error::Uncertain(format!("device directory commit: {err}")));
    }
    // After EXCHANGE the temporary path contains the old directory. Its private
    // contents are removed only after the replacement name is durable.
    if replace {
        temporary
            .close()
            .map_err(|err| Error::Uncertain(format!("old device directory cleanup: {err}")))?;
        sync(&parent)
            .map_err(|err| Error::Uncertain(format!("device directory cleanup commit: {err}")))?;
    } else {
        let _ = temporary.keep();
    }
    Ok(())
}

fn fresh_owner(device: &SecretKey) -> SecretKey {
    loop {
        let owner = SecretKey::generate();
        if owner.public() != device.public() {
            return owner;
        }
    }
}

pub(super) fn initialize(dir: &Path) -> Result<()> {
    let temporary = stage(dir)?;
    let device = SecretKey::generate();
    let owner = fresh_owner(&device);
    let state = State::new(device.public(), owner.public());
    populate(temporary.path(), &device, &owner, &state)?;
    publish(temporary, dir, false)
}

fn separate_paths(dir: &Path, backup: &Path) -> Result<()> {
    let original = fs::canonicalize(dir)?;
    let parent = fs::canonicalize(parent(backup)?)?;
    // A nested backup could disappear with the old directory during rotation.
    if parent.starts_with(&original) {
        return Err(invalid("backup must be outside the device directory"));
    }
    let target = parent.join(
        backup
            .file_name()
            .ok_or_else(|| invalid("backup path must name a directory"))?,
    );
    if target == original {
        return Err(invalid("backup must differ from the device directory"));
    }
    Ok(())
}

pub(super) fn backup(dir: &Path, destination: &Path) -> Result<()> {
    separate_paths(dir, destination)?;
    let state = load(dir)?;
    let device = key(dir, "device.key")?;
    let owner = key(dir, "owner.key")?;
    let temporary = stage(destination)?;
    populate(temporary.path(), &device, &owner, &state)?;
    publish(temporary, destination, false)
}

fn replaceable(dir: &Path) -> Result<()> {
    private_directory(dir)?;
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name();
        let staged = name.to_str().is_some_and(|name| {
            name.strip_prefix(".registry-")
                .and_then(|name| name.strip_suffix(".tmp"))
                .is_some_and(|random| {
                    random.len() == 6 && random.bytes().all(|byte| byte.is_ascii_alphanumeric())
                })
        });
        if ![
            "device.key",
            "owner.key",
            STATE,
            "control.json",
            "directory.redb",
        ]
        .iter()
        .any(|name| entry.file_name() == std::ffi::OsStr::new(name))
            && !staged
        {
            return Err(invalid(
                "device directory contains unrelated files; refusing replacement",
            ));
        }
        private_file(&entry.path())?;
    }
    Ok(())
}

pub(super) fn rotate(dir: &Path, destination: &Path) -> Result<EndpointId> {
    let mut state = load(dir)?;
    replaceable(dir)?;
    backup(dir, destination)?;
    let device = SecretKey::generate();
    let owner = fresh_owner(&device);
    state.device = device.public();
    state.owner = owner.public();
    state.invitations.clear();
    state.snapshot.pending.clear();
    state.snapshot.guests.clear();
    state.validate()?;
    let temporary = stage(dir)?;
    populate(temporary.path(), &device, &owner, &state)?;
    publish(temporary, dir, true)?;
    Ok(device.public())
}

pub(super) fn recover(dir: &Path, backup: &Path) -> Result<EndpointId> {
    // Validate both paths before replacing anything. A missing target is allowed
    // for disaster recovery; an existing unsafe target is not silently repaired.
    let existing = match fs::symlink_metadata(dir) {
        Ok(_) => {
            replaceable(dir)?;
            true
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => false,
        Err(err) => return Err(err.into()),
    };
    let state = load(backup)?;
    let canonical_backup = fs::canonicalize(backup)?;
    let target: PathBuf = fs::canonicalize(parent(dir)?)?.join(
        dir.file_name()
            .ok_or_else(|| invalid("device path must name a directory"))?,
    );
    if canonical_backup.starts_with(&target) || target.starts_with(&canonical_backup) {
        return Err(invalid(
            "recovery source and destination must be separate directories",
        ));
    }
    let device = key(backup, "device.key")?;
    let owner = fresh_owner(&device);
    let mut restored = State::new(device.public(), owner.public());
    restored.version = VERSION;
    restored.snapshot.hosts = state.snapshot.hosts;
    restored.revoked = state.revoked;
    restored.generation = state.generation;
    restored.invalidated = state.invalidated;
    restored.require_explicit_approval = true;
    restored.validate()?;
    let temporary = stage(dir)?;
    populate(temporary.path(), &device, &owner, &restored)?;
    publish(temporary, dir, existing)?;
    Ok(device.public())
}

#[cfg(test)]
mod tests;
