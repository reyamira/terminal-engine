use super::{Catalog, invalid};
use crate::{Error, Result};
use rustix::fs::{Mode, OFlags, open};
use std::{
    fs::{self, File},
    io::{Read, Write},
    os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
};

pub(super) struct Storage {
    path: PathBuf,
    directory: File,
    lock: File,
    directory_dirty: bool,
    #[cfg(test)]
    failure: Option<SaveFailure>,
}

#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SaveFailure {
    FileSync,
    Replace,
    DirectorySync,
}

impl Drop for Storage {
    fn drop(&mut self) {
        // A concurrent fork can retain the open file description until exec.
        let _ = self.lock.unlock();
    }
}

impl Storage {
    pub(super) fn open(path: &Path) -> Result<Self> {
        match fs::DirBuilder::new().mode(0o700).create(path) {
            Ok(()) => (),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => (),
            Err(error) => return Err(error.into()),
        }
        let directory = File::from(
            open(
                path,
                OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                Mode::empty(),
            )
            .map_err(std::io::Error::from)?,
        );
        if directory.metadata()?.permissions().mode() & 0o077 != 0 {
            return Err(invalid("directory must be private (0700)"));
        }
        let lock = File::from(
            open(
                path.join("workspace.lock"),
                OFlags::RDWR
                    | OFlags::CREATE
                    | OFlags::NOFOLLOW
                    | OFlags::NONBLOCK
                    | OFlags::CLOEXEC,
                Mode::RUSR | Mode::WUSR,
            )
            .map_err(std::io::Error::from)?,
        );
        private(&lock)?;
        lock.try_lock().map_err(|error| match error {
            std::fs::TryLockError::WouldBlock => Error::Busy,
            std::fs::TryLockError::Error(error) => Error::Io(error),
        })?;
        Ok(Self {
            path: path.to_path_buf(),
            directory,
            lock,
            // A reopened visible catalog can follow an uncertain replacement.
            directory_dirty: true,
            #[cfg(test)]
            failure: None,
        })
    }

    pub(super) fn load(&self, limit: u64) -> Result<Option<Catalog>> {
        let fd = match open(
            self.path.join("workspaces.json"),
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
            Mode::empty(),
        ) {
            Ok(fd) => fd,
            Err(rustix::io::Errno::NOENT) => return Ok(None),
            Err(error) => return Err(std::io::Error::from(error).into()),
        };
        let file = File::from(fd);
        private(&file)?;
        if file.metadata()?.len() > limit {
            return Err(invalid("catalog file budget exceeded"));
        }
        let mut bytes = Vec::new();
        file.take(limit + 1).read_to_end(&mut bytes)?;
        if bytes.len() as u64 > limit {
            return Err(invalid("catalog file budget exceeded"));
        }
        serde_json::from_slice(&bytes).map(Some).map_err(invalid)
    }

    /// A returned error precedes replacement. A returned optional error follows it.
    pub(super) fn save(&mut self, catalog: &Catalog, limit: u64) -> Result<Option<std::io::Error>> {
        let mut temporary = tempfile::NamedTempFile::new_in(&self.path)?;
        {
            let mut writer = Bounded::new(&mut temporary, limit);
            serde_json::to_writer(&mut writer, catalog).map_err(invalid)?;
        }
        #[cfg(test)]
        self.fail_save(SaveFailure::FileSync)?;
        temporary.as_file().sync_all()?;
        #[cfg(test)]
        self.fail_save(SaveFailure::Replace)?;
        temporary
            .persist(self.path.join("workspaces.json"))
            .map_err(|error| error.error)?;
        self.directory_dirty = true;
        Ok(self.sync_directory().err())
    }

    pub(super) fn ensure_durable(&mut self) -> Result<()> {
        if self.directory_dirty {
            self.sync_directory().map_err(|error| {
                Error::Uncertain(format!(
                    "workspace replacement is visible, but directory synchronization failed: {error}"
                ))
            })?;
        }
        Ok(())
    }

    fn sync_directory(&mut self) -> std::io::Result<()> {
        #[cfg(test)]
        self.fail_save(SaveFailure::DirectorySync)?;
        self.directory.sync_all()?;
        self.directory_dirty = false;
        Ok(())
    }

    #[cfg(test)]
    pub(super) fn fail_next_save(&mut self, failure: SaveFailure) {
        self.failure = Some(failure);
    }

    #[cfg(test)]
    fn fail_save(&mut self, stage: SaveFailure) -> std::io::Result<()> {
        if self.failure == Some(stage) {
            self.failure = None;
            return Err(std::io::Error::other(format!("injected {stage:?} failure")));
        }
        Ok(())
    }
}

fn private(file: &File) -> Result<()> {
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.permissions().mode() & 0o077 != 0 || metadata.nlink() != 1 {
        return Err(invalid(
            "files must be private regular files without hard links",
        ));
    }
    Ok(())
}

pub(super) struct Bounded<W> {
    writer: W,
    remaining: u64,
}

impl<W> Bounded<W> {
    pub(super) fn new(writer: W, limit: u64) -> Self {
        Self {
            writer,
            remaining: limit,
        }
    }
}

impl<W: Write> Write for Bounded<W> {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        if bytes.len() as u64 > self.remaining {
            return Err(std::io::Error::other(
                "workspace catalog file budget exceeded",
            ));
        }
        let written = self.writer.write(bytes)?;
        self.remaining -= written as u64;
        Ok(written)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.writer.flush()
    }
}
