use crate::{EndpointId, Error, Result, SecretKey};
use rustix::fs::{Mode, OFlags, open};
use std::{
    fs::File,
    io::{Read, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    path::Path,
};

/// Create a private key without replacing any existing file. Share only the returned ID.
pub fn generate_key(path: &Path) -> Result<EndpointId> {
    let secret = SecretKey::generate();
    let mut output = File::options()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?;
    output.write_all(&secret.to_bytes())?;
    output.sync_all()?;
    Ok(secret.public())
}

/// Read a private 32-byte device key. Symlinks, hard links and shared files are rejected.
pub fn read_key(path: &Path) -> Result<SecretKey> {
    let fd = open(
        path,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map_err(std::io::Error::from)?;
    let mut file = File::from(fd);
    let metadata = file.metadata()?;
    if !metadata.is_file()
        || metadata.permissions().mode() & 0o077 != 0
        || metadata.nlink() != 1
        || metadata.len() != 32
    {
        return Err(Error::Invalid(
            "expected a private 32-byte key file (mode 0600)".into(),
        ));
    }
    let mut bytes = [0; 32];
    file.read_exact(&mut bytes)?;
    Ok(SecretKey::from_bytes(&bytes))
}
