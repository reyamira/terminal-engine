use std::{
    fs::{File, Permissions},
    io::{self, Read, Write},
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::Path,
};

use rustix::fs::{Mode, OFlags, open};

use super::SessionRecord;
use crate::{Error, Result};

/// Maximum serialized offline record, including text and intelligence.
pub const MAX_RECORD_BYTES: u64 = 8 * 1024 * 1024;

impl SessionRecord {
    /// Atomically replace a record in an existing private directory (0700).
    /// Files are private (0600). This blocking operation fsyncs data and directory.
    /// Use application-controlled paths; this does not encrypt terminal contents.
    pub fn save(&self, path: &Path) -> Result<()> {
        self.validate()?;
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let directory = private_directory(parent)?;
        let mut temporary = tempfile::NamedTempFile::new_in(parent)?;
        temporary
            .as_file()
            .set_permissions(Permissions::from_mode(0o600))?;
        serde_json::to_writer(
            LimitedWriter {
                inner: &mut temporary,
                remaining: MAX_RECORD_BYTES,
            },
            self,
        )
        .map_err(|error| Error::Invalid(error.to_string()))?;
        temporary.flush()?;
        temporary.as_file().sync_all()?;
        temporary.persist(path).map_err(|error| error.error)?;
        directory
            .sync_all()
            .map_err(|error| Error::Uncertain(format!("session record durability: {error}")))?;
        Ok(())
    }

    /// Read a private regular file without following a final symbolic link.
    /// The byte limit applies before JSON allocation. Cached content is untrusted.
    pub fn load(path: &Path) -> Result<Self> {
        let descriptor = open(
            path,
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .map_err(io::Error::from)?;
        let file = File::from(descriptor);
        let metadata = file.metadata()?;
        if !metadata.is_file()
            || metadata.permissions().mode() & 0o077 != 0
            || metadata.nlink() != 1
        {
            return Err(Error::Invalid(
                "session record must be a private regular file without hard links".into(),
            ));
        }
        if metadata.len() > MAX_RECORD_BYTES {
            return Err(Error::Invalid("session record exceeds byte limit".into()));
        }
        let mut bytes = Vec::new();
        file.take(MAX_RECORD_BYTES + 1).read_to_end(&mut bytes)?;
        if bytes.len() as u64 > MAX_RECORD_BYTES {
            return Err(Error::Invalid("session record exceeds byte limit".into()));
        }
        let record: Self =
            serde_json::from_slice(&bytes).map_err(|error| Error::Invalid(error.to_string()))?;
        record.validate()?;
        Ok(record)
    }
}

fn private_directory(path: &Path) -> Result<File> {
    let descriptor = open(
        path,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map_err(io::Error::from)?;
    let file = File::from(descriptor);
    if file.metadata()?.permissions().mode() & 0o077 != 0 {
        return Err(Error::Invalid(
            "session record directory must be private (0700)".into(),
        ));
    }
    Ok(file)
}

struct LimitedWriter<W> {
    inner: W,
    remaining: u64,
}

impl<W: Write> Write for LimitedWriter<W> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() as u64 > self.remaining {
            return Err(io::Error::other("session record exceeds byte limit"));
        }
        let count = self.inner.write(bytes)?;
        self.remaining -= count as u64;
        Ok(count)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}
