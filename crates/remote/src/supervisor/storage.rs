use super::{Discovery, invalid};
use crate::{EndpointAddr, EndpointId, Result, SecretKey, generate_key, read_key};
use rustix::fs::{Mode, OFlags, open};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::{
    fs::{self, File},
    io::{Read, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    path::Path,
};

const MAX_JSON: u64 = 64 * 1024;

/// Persistent identity pins. Controller, service, and publisher keys are distinct.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Identity {
    pub service: EndpointId,
    pub controller: EndpointId,
    pub publisher: EndpointId,
    pub local: EndpointId,
    pub device: EndpointId,
}

/// Create a new private directory and four independent credentials.
/// Approve only `publisher` as a device publisher. Distribute `controller.key`
/// only to trusted supervisor administrators; ordinary apps use their own grants.
/// This does not read a device owner key or grant its holder any device authority.
pub fn initialize(directory: &Path, device: EndpointId) -> Result<Identity> {
    let _guard = crate::device::lock(directory)?;
    let parent = directory
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let parent_file = File::open(parent)?;
    let temporary = tempfile::Builder::new()
        .prefix(".supervisor-")
        .tempdir_in(parent)?;
    fs::set_permissions(temporary.path(), fs::Permissions::from_mode(0o700))?;
    let identity = Identity {
        service: generate_key(&temporary.path().join("service.key"))?,
        controller: generate_key(&temporary.path().join("controller.key"))?,
        publisher: generate_key(&temporary.path().join("publisher.key"))?,
        local: generate_key(&temporary.path().join("local.key"))?,
        device,
    };
    let mut output = File::options()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(temporary.path().join("identity.json"))?;
    serde_json::to_writer(&mut output, &identity).map_err(|e| invalid(&e.to_string()))?;
    output.sync_all()?;
    private_directory(temporary.path())?.sync_all()?;
    // Publish all credentials together, without replacing an existing identity.
    publish_initialization(temporary.path(), directory)?;
    let _ = temporary.keep();
    parent_file
        .sync_all()
        .map_err(|error| crate::Error::Uncertain(format!("supervisor initialization: {error}")))?;
    Ok(identity)
}

#[cfg(any(target_os = "linux", target_vendor = "apple"))]
fn publish_initialization(source: &Path, destination: &Path) -> Result<()> {
    use rustix::fs::{CWD, RenameFlags, renameat_with};
    renameat_with(CWD, source, CWD, destination, RenameFlags::NOREPLACE)
        .map_err(std::io::Error::from)?;
    Ok(())
}

#[cfg(not(any(target_os = "linux", target_vendor = "apple")))]
fn publish_initialization(_source: &Path, _destination: &Path) -> Result<()> {
    Err(invalid(
        "atomic supervisor initialization requires renameat2 or renameatx_np",
    ))
}

pub(super) fn identity(directory: &Path) -> Result<Identity> {
    private_directory(directory)?;
    let identity: Identity = read_json(&directory.join("identity.json"))?;
    if key(directory, "service.key")?.public() != identity.service
        || key(directory, "controller.key")?.public() != identity.controller
        || key(directory, "publisher.key")?.public() != identity.publisher
        || key(directory, "local.key")?.public() != identity.local
        || [
            identity.service,
            identity.controller,
            identity.publisher,
            identity.device,
        ]
        .contains(&identity.local)
        || identity.service == identity.controller
        || identity.service == identity.publisher
        || identity.controller == identity.publisher
        || identity.device == identity.publisher
        || identity.device == identity.service
        || identity.device == identity.controller
    {
        return Err(invalid(
            "supervisor identity does not match distinct credentials",
        ));
    }
    Ok(identity)
}

pub(super) fn key(directory: &Path, name: &str) -> Result<SecretKey> {
    private_file(&directory.join(name))?;
    read_key(&directory.join(name))
}

pub(super) fn save_discovery(directory: &Path, discovery: &Discovery) -> Result<()> {
    let root = private_directory(directory)?;
    let mut output = tempfile::NamedTempFile::new_in(directory)?;
    serde_json::to_writer(&mut output, discovery).map_err(|e| invalid(&e.to_string()))?;
    output.flush()?;
    output.as_file().sync_all()?;
    output
        .persist(directory.join("supervisor.json"))
        .map_err(|e| e.error)?;
    root.sync_all()?;
    Ok(())
}

pub(super) fn remove_discovery(directory: &Path) -> Result<()> {
    let root = private_directory(directory)?;
    fs::remove_file(directory.join("supervisor.json"))?;
    root.sync_all()?;
    Ok(())
}

pub(super) fn discovery(directory: &Path) -> Result<Discovery> {
    let identity = identity(directory)?;
    let discovery: Discovery = read_json(&directory.join("supervisor.json"))?;
    super::ipc::validate_address(&discovery.address)?;
    if discovery.address.id != identity.service
        || discovery.publisher != identity.publisher
        || discovery.device != identity.device
    {
        return Err(invalid("supervisor discovery identity mismatch"));
    }
    if let Some(local) = &discovery.local {
        super::ipc::validate_address(local)?;
        if local.id != identity.local {
            return Err(invalid("local app discovery identity mismatch"));
        }
    }
    Ok(discovery)
}

/// Read the device owner's current private control file for explicit republication.
/// Its containing directory must be private and cannot be a symbolic link.
/// Do not copy an untrusted address into this file: it authorizes the recipient
/// to enforce device grants for the selected sessions.
pub fn read_device_address(path: &Path) -> Result<EndpointAddr> {
    private_directory(
        path.parent()
            .filter(|path| !path.as_os_str().is_empty())
            .unwrap_or(Path::new(".")),
    )?;
    let address = read_json(path)?;
    super::ipc::validate_address(&address)?;
    Ok(address)
}

fn read_json<T: DeserializeOwned>(path: &Path) -> Result<T> {
    let file = private_file(path)?;
    if file.metadata()?.len() > MAX_JSON {
        return Err(invalid("supervisor metadata exceeds limit"));
    }
    let mut bytes = Vec::new();
    file.take(MAX_JSON + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_JSON {
        return Err(invalid("supervisor metadata exceeds limit"));
    }
    serde_json::from_slice(&bytes).map_err(|e| invalid(&e.to_string()))
}

fn private_directory(path: &Path) -> Result<File> {
    let fd = open(
        path,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map_err(std::io::Error::from)?;
    let file = File::from(fd);
    if file.metadata()?.permissions().mode() & 0o077 != 0 {
        return Err(invalid("supervisor directory must be private (0700)"));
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
            "supervisor files must be private regular files without hard links",
        ));
    }
    Ok(file)
}
