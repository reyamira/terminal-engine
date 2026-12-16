use std::{
    collections::HashMap,
    fs::File,
    io::{Read, Seek, SeekFrom, Write},
    path::{Component, Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};

use rustix::fs::{AtFlags, Mode, OFlags, linkat, open, openat, unlinkat};
use uuid::Uuid;

use crate::{CHUNK, Error, Request, Response, Result};

mod client;
#[cfg(test)]
mod tests;

const TEMP_PREFIX: &str = ".terminal-engine-transfer-";
const MAX_UPLOADS: usize = 64;

type UploadKey = (Uuid, String);

/// An explicitly shared directory, with a bound on each file and all staged uploads.
///
/// File names are single components. Existing files and symbolic links are never
/// overwritten. The directory descriptor remains anchored if its path is renamed.
pub struct Files {
    inner: Arc<Inner>,
}

struct Inner {
    root: Arc<File>,
    max_bytes: u64,
    connections: Mutex<HashMap<Uuid, Arc<AtomicBool>>>,
    uploads: Mutex<HashMap<UploadKey, StagedFile>>,
}

struct StagedFile {
    root: Arc<File>,
    name: String,
    file: File,
    offset: u64,
}

impl Files {
    pub fn new(root: PathBuf, max_bytes: u64) -> Result<Self> {
        Ok(Self {
            inner: Arc::new(Inner {
                root: Arc::new(open_directory(&root)?),
                max_bytes,
                connections: Mutex::new(HashMap::new()),
                uploads: Mutex::new(HashMap::new()),
            }),
        })
    }

    pub(crate) async fn call(&self, connection: Uuid, request: Request) -> Result<Response> {
        let cancelled = self
            .inner
            .connections
            .lock()
            .unwrap()
            .entry(connection)
            .or_insert_with(|| Arc::new(AtomicBool::new(false)))
            .clone();
        let inner = self.inner.clone();
        blocking(move || match request {
            Request::Download { name, offset } => {
                validate_name(&name)?;
                if cancelled.load(Ordering::Acquire) {
                    return Err(Error::Disconnected("file connection closed".into()));
                }
                let mut file = open_regular(&inner.root, Path::new(&name))?;
                let length = file.metadata()?.len();
                if length > inner.max_bytes || offset > length {
                    return Err(Error::Invalid(
                        "download size or offset exceeds limit".into(),
                    ));
                }
                file.seek(SeekFrom::Start(offset))?;
                let mut bytes = vec![0; ((length - offset).min(CHUNK as u64)) as usize];
                file.read_exact(&mut bytes)?;
                let eof = offset + bytes.len() as u64 == length;
                Ok(Response::Chunk { offset, bytes, eof })
            }
            Request::Upload {
                name,
                offset,
                bytes,
                finish,
            } => {
                validate_name(&name)?;
                let mut uploads = inner.uploads.lock().unwrap();
                if cancelled.load(Ordering::Acquire) {
                    return Err(Error::Disconnected("file connection closed".into()));
                }
                let key = (connection, name);
                // Take ownership so every failed request also removes its partial file.
                let staged = uploads.remove(&key);
                let used = uploads.values().map(|file| file.offset).sum::<u64>();
                let next = offset
                    .checked_add(bytes.len() as u64)
                    .ok_or_else(|| Error::Invalid("upload offset overflow".into()))?;
                if bytes.len() > CHUNK
                    || next > inner.max_bytes
                    || next > inner.max_bytes.saturating_sub(used)
                {
                    return Err(Error::Invalid("upload exceeds transfer limit".into()));
                }
                let mut staged = match staged {
                    Some(staged) => staged,
                    None if offset == 0 && uploads.len() < MAX_UPLOADS => {
                        StagedFile::new(inner.root.clone())?
                    }
                    None if offset != 0 => {
                        return Err(Error::Invalid("no upload at this offset".into()));
                    }
                    None => return Err(Error::Busy),
                };
                if staged.offset != offset {
                    return Err(Error::Invalid("upload offset does not match".into()));
                }
                staged.file.write_all(&bytes)?;
                staged.offset = next;
                if finish {
                    staged.publish(Path::new(&key.1))?;
                } else {
                    uploads.insert(key, staged);
                }
                Ok(Response::Uploaded { offset: next })
            }
            _ => Err(Error::Invalid("not a file request".into())),
        })
        .await
    }

    pub(crate) async fn disconnect(&self, connection: Uuid) {
        if let Some(cancelled) = self.inner.connections.lock().unwrap().remove(&connection) {
            cancelled.store(true, Ordering::Release);
        }
        let inner = self.inner.clone();
        let _ = blocking(move || {
            inner
                .uploads
                .lock()
                .unwrap()
                .retain(|(id, _), _| *id != connection);
            Ok(())
        })
        .await;
    }
}

fn validate_name(name: &str) -> Result<()> {
    let mut components = Path::new(name).components();
    if name.is_empty()
        || name.len() > 255
        || name.contains(['/', '\\', '\0'])
        || name.starts_with(TEMP_PREFIX)
        || !matches!(components.next(), Some(Component::Normal(_)))
        || components.next().is_some()
    {
        return Err(Error::Invalid(
            "file name must be one safe component".into(),
        ));
    }
    Ok(())
}

fn open_directory(path: &Path) -> Result<File> {
    let path = path.components().collect::<PathBuf>();
    let descriptor = open(
        &path,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC | OFlags::NOFOLLOW,
        Mode::empty(),
    )
    .map_err(std::io::Error::from)?;
    Ok(File::from(descriptor))
}

fn open_regular(root: &File, name: &Path) -> Result<File> {
    let descriptor = openat(
        root,
        name,
        OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK,
        Mode::empty(),
    )
    .map_err(std::io::Error::from)?;
    let file = File::from(descriptor);
    if !file.metadata()?.is_file() {
        return Err(Error::Invalid(
            "only regular files can be transferred".into(),
        ));
    }
    Ok(file)
}

impl StagedFile {
    fn new(root: Arc<File>) -> Result<Self> {
        let name = format!("{TEMP_PREFIX}{}", Uuid::new_v4());
        let descriptor = openat(
            root.as_ref(),
            name.as_str(),
            OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::CLOEXEC | OFlags::NOFOLLOW,
            Mode::RUSR | Mode::WUSR,
        )
        .map_err(std::io::Error::from)?;
        Ok(Self {
            root,
            name,
            file: File::from(descriptor),
            offset: 0,
        })
    }

    fn publish(self, destination: &Path) -> Result<()> {
        self.file.sync_all()?;
        // linkat is atomic and fails if destination exists, including a symlink.
        linkat(
            self.root.as_ref(),
            self.name.as_str(),
            self.root.as_ref(),
            destination,
            AtFlags::empty(),
        )
        .map_err(std::io::Error::from)?;
        Ok(())
    }
}

impl Drop for StagedFile {
    fn drop(&mut self) {
        let _ = unlinkat(self.root.as_ref(), self.name.as_str(), AtFlags::empty());
    }
}

async fn blocking<T: Send + 'static>(
    operation: impl FnOnce() -> Result<T> + Send + 'static,
) -> Result<T> {
    tokio::task::spawn_blocking(operation)
        .await
        .map_err(|error| Error::Remote(format!("file operation failed: {error}")))?
}
