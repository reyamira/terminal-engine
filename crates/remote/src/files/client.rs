use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

use tokio::io::{AsyncReadExt, AsyncWriteExt};

use super::{StagedFile, blocking, open_directory, open_regular, validate_name};
use crate::{CHUNK, Client, Error, Request, Response, Result};

impl Client {
    /// Download to a new local file. A failed or cancelled transfer removes its partial file.
    pub async fn download(&self, name: &str, path: &Path) -> Result<()> {
        validate_name(name)?;
        let (parent, destination) = split_path(path)?;
        let (staged, writer) = blocking(move || {
            let root = Arc::new(open_directory(&parent)?);
            let staged = StagedFile::new(root)?;
            let writer = staged.file.try_clone()?;
            Ok((staged, writer))
        })
        .await?;
        let mut writer = tokio::fs::File::from_std(writer);
        let mut offset = 0u64;
        loop {
            let response = self
                .call(Request::Download {
                    name: name.into(),
                    offset,
                })
                .await?;
            let Response::Chunk {
                offset: received,
                bytes,
                eof,
            } = response
            else {
                return Err(Error::Remote("unexpected download response".into()));
            };
            if received != offset || bytes.len() > CHUNK || (bytes.is_empty() && !eof) {
                return Err(Error::Remote("invalid download chunk".into()));
            }
            offset = offset
                .checked_add(bytes.len() as u64)
                .ok_or_else(|| Error::Remote("download offset overflow".into()))?;
            writer.write_all(&bytes).await?;
            if eof {
                writer.flush().await?;
                drop(writer);
                return blocking(move || staged.publish(&destination)).await;
            }
        }
    }

    /// Upload a regular local file to a new name in the explicitly shared directory.
    ///
    /// Uploads are not replayed after connection loss. Cancelling an upload closes
    /// its connection, which also removes the server's unfinished uploads.
    pub async fn upload(&self, path: &Path, name: &str) -> Result<()> {
        validate_name(name)?;
        let (parent, source) = split_path(path)?;
        let (reader, length) = blocking(move || {
            let root = open_directory(&parent)?;
            let reader = open_regular(&root, &source)?;
            let length = reader.metadata()?.len();
            Ok((reader, length))
        })
        .await?;
        let mut reader = tokio::fs::File::from_std(reader);
        let mut guard = UploadGuard {
            connection: self.connection().await?,
            armed: false,
        };
        let mut offset = 0u64;
        loop {
            let size = (length - offset).min(CHUNK as u64) as usize;
            let mut bytes = vec![0; size];
            reader.read_exact(&mut bytes).await?;
            let next = offset + size as u64;
            let finish = next == length;
            guard.armed = true;
            let response = self
                .file_call(
                    &guard.connection,
                    Request::Upload {
                        name: name.into(),
                        offset,
                        bytes,
                        finish,
                    },
                )
                .await?;
            match response {
                Response::Uploaded { offset: accepted } if accepted == next => {}
                _ => return Err(Error::Remote("invalid upload acknowledgement".into())),
            }
            offset = next;
            if finish {
                guard.armed = false;
                return Ok(());
            }
        }
    }
}

struct UploadGuard {
    connection: iroh::endpoint::Connection,
    armed: bool,
}

impl Drop for UploadGuard {
    fn drop(&mut self) {
        if self.armed {
            self.connection.close(1u32.into(), b"upload cancelled");
        }
    }
}

fn split_path(path: &Path) -> Result<(PathBuf, PathBuf)> {
    let name = path
        .file_name()
        .ok_or_else(|| Error::Invalid("transfer path must name a file".into()))?;
    let parent = path
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    Ok((parent.to_owned(), PathBuf::from(name)))
}
