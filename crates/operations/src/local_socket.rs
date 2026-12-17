use nix::unistd::geteuid;
use std::{
    fs::{self, DirBuilder},
    io,
    os::unix::{
        ffi::OsStrExt,
        fs::{DirBuilderExt, FileTypeExt, MetadataExt, PermissionsExt},
    },
    path::{Component, Path, PathBuf},
};
use tokio::{
    io::{AsyncBufRead, AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::{
        UnixListener, UnixStream,
        unix::{OwnedReadHalf, OwnedWriteHalf},
    },
};
use tokio_util::sync::CancellationToken;

pub(crate) const MAX_FRAME: usize = 1024 * 1024;

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::PermissionDenied, message)
}

fn directory(path: &Path, create: bool) -> io::Result<()> {
    if !path.is_absolute()
        || path
            .as_os_str()
            .as_bytes()
            .split(|byte| *byte == b'/')
            .any(|part| part == b"." || part == b"..")
        || path
            .components()
            .any(|part| !matches!(part, Component::RootDir | Component::Normal(_)))
    {
        return Err(invalid(
            "Use an absolute socket path without . or .. components.",
        ));
    }
    let parent = path
        .parent()
        .ok_or_else(|| invalid("The socket needs a private parent directory."))?;
    let mut current = PathBuf::new();
    for component in parent.components() {
        current.push(component.as_os_str());
        let metadata = match fs::symlink_metadata(&current) {
            Ok(metadata) => metadata,
            Err(error)
                if error.kind() == io::ErrorKind::NotFound && create && current == parent =>
            {
                DirBuilder::new().mode(0o700).create(&current)?;
                fs::symlink_metadata(&current)?
            }
            Err(error) => return Err(error),
        };
        if !metadata.is_dir() || metadata.file_type().is_symlink() {
            return Err(invalid(
                "Socket paths must not contain symlinks or non-directories.",
            ));
        }
        if metadata.uid() != 0 && metadata.uid() != geteuid().as_raw() {
            return Err(invalid(
                "Socket directories must belong to this user or root.",
            ));
        }
        if current == parent
            && (metadata.uid() != geteuid().as_raw() || metadata.mode() & 0o777 != 0o700)
        {
            return Err(invalid(
                "The socket directory must belong to this user and have mode 0700.",
            ));
        }
        // A writable ancestor without the sticky bit permits other users to replace the private directory.
        if current != parent && metadata.mode() & 0o022 != 0 && metadata.mode() & 0o1000 == 0 {
            return Err(invalid(
                "Socket ancestors must not be writable by other users without the sticky bit.",
            ));
        }
    }
    Ok(())
}

pub struct SocketGuard {
    path: PathBuf,
    device: u64,
    inode: u64,
}

impl SocketGuard {
    pub fn bind(path: &Path) -> io::Result<(UnixListener, Self)> {
        directory(path, true)?;
        // bind never removes or replaces an existing file, socket, or symlink.
        let listener = UnixListener::bind(path)?;
        let metadata = fs::symlink_metadata(path)?;
        let guard = Self {
            path: path.into(),
            device: metadata.dev(),
            inode: metadata.ino(),
        };
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
        Ok((listener, guard))
    }
}

impl Drop for SocketGuard {
    fn drop(&mut self) {
        if let Ok(metadata) = fs::symlink_metadata(&self.path) {
            if metadata.file_type().is_socket()
                && metadata.dev() == self.device
                && metadata.ino() == self.inode
            {
                let _ = fs::remove_file(&self.path);
            }
        }
    }
}

pub async fn connect(path: &Path) -> io::Result<UnixStream> {
    directory(path, false)?;
    let metadata = fs::symlink_metadata(path)?;
    if !metadata.file_type().is_socket()
        || metadata.uid() != geteuid().as_raw()
        || metadata.mode() & 0o077 != 0
    {
        return Err(invalid("Expected a user-owned private Unix socket."));
    }
    let stream = UnixStream::connect(path).await?;
    check_peer(&stream)?;
    Ok(stream)
}

pub fn check_peer(stream: &UnixStream) -> io::Result<()> {
    if stream.peer_cred()?.uid() != geteuid().as_raw() {
        return Err(invalid("The socket peer belongs to another user."));
    }
    Ok(())
}

pub async fn read_frame(reader: &mut (impl AsyncBufRead + Unpin)) -> io::Result<Option<Vec<u8>>> {
    let mut frame = Vec::new();
    loop {
        let available = reader.fill_buf().await?;
        if available.is_empty() {
            return if frame.is_empty() {
                Ok(None)
            } else {
                Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "Incomplete JSON line.",
                ))
            };
        }
        let length = available
            .iter()
            .position(|byte| *byte == b'\n')
            .map(|index| index + 1)
            .unwrap_or(available.len());
        if frame.len() + length > MAX_FRAME {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "JSON lines must not exceed 1 MiB.",
            ));
        }
        frame.extend_from_slice(&available[..length]);
        reader.consume(length);
        if frame.last() == Some(&b'\n') {
            return Ok(Some(frame));
        }
    }
}

pub struct Remote {
    reader: BufReader<OwnedReadHalf>,
    writer: OwnedWriteHalf,
}

impl Remote {
    pub async fn new(path: &Path) -> io::Result<Self> {
        let (reader, writer) = connect(path).await?.into_split();
        Ok(Self {
            reader: BufReader::new(reader),
            writer,
        })
    }

    pub async fn call(
        &mut self,
        tool: &str,
        arguments: serde_json::Value,
    ) -> Result<serde_json::Value, crate::contract::Failure> {
        self.call_cancellable(tool, arguments, CancellationToken::new())
            .await
    }

    /// Cancel future input by closing the request side, then retain the owner's final reply.
    /// Cancellation ends this connection; it never retries an accepted operation.
    pub async fn call_cancellable(
        &mut self,
        tool: &str,
        arguments: serde_json::Value,
        cancellation: CancellationToken,
    ) -> Result<serde_json::Value, crate::contract::Failure> {
        self.call_pinned(tool, arguments, None, cancellation).await
    }

    /// Pin operations to the compiled socket contract, including after reconnect.
    /// Manifest discovery has no implicit pin. An explicit pin always reaches the server.
    pub async fn call_pinned(
        &mut self,
        tool: &str,
        arguments: serde_json::Value,
        pin: Option<&serde_json::Value>,
        cancellation: CancellationToken,
    ) -> Result<serde_json::Value, crate::contract::Failure> {
        static EXPECTED: std::sync::LazyLock<serde_json::Value> = std::sync::LazyLock::new(|| {
            serde_json::to_value(
                crate::persistent::contract::SocketContract::registry()
                    .identity(crate::persistent::contract::surface()),
            )
            .expect("contract identity serializes")
        });
        if cancellation.is_cancelled() {
            return Err(crate::contract::Failure {
                code: "cancelled".into(),
                message: "The operation was cancelled.".into(),
            });
        }
        let pin = pin.or_else(|| (tool != "manifest").then(|| &*EXPECTED));
        self.exchange(tool, arguments, pin, cancellation)
            .await
            .unwrap_or_else(|error| {
                Err(crate::contract::Failure {
                    code: "connection".into(),
                    message: error.to_string(),
                })
            })
    }

    /// Discover the peer's manifest without a pin, attachment, or mutation.
    pub async fn manifest(&mut self) -> Result<opcon::Manifest, crate::contract::Failure> {
        let value = self
            .exchange(
                "manifest",
                serde_json::json!({}),
                None,
                CancellationToken::new(),
            )
            .await
            .map_err(|error| crate::contract::Failure::new("connection", error))??;
        serde_json::from_value(value)
            .map_err(|error| crate::contract::Failure::new("invalid_data", error))
    }

    async fn exchange(
        &mut self,
        tool: &str,
        arguments: serde_json::Value,
        pin: Option<&serde_json::Value>,
        cancellation: CancellationToken,
    ) -> io::Result<Result<serde_json::Value, crate::contract::Failure>> {
        #[derive(serde::Serialize)]
        struct Envelope<'a> {
            tool: &'a str,
            arguments: serde_json::Value,
            #[serde(skip_serializing_if = "Option::is_none")]
            contract: Option<&'a serde_json::Value>,
        }
        let mut frame = serde_json::to_vec(&Envelope {
            tool,
            arguments,
            contract: pin,
        })?;
        frame.push(b'\n');
        if frame.len() > MAX_FRAME {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "JSON lines must not exceed 1 MiB.",
            ));
        }
        self.writer.write_all(&frame).await?;
        let response = read_frame(&mut self.reader);
        tokio::pin!(response);
        let frame = tokio::select! {
            frame = &mut response => frame?,
            _ = cancellation.cancelled() => {
                self.writer.shutdown().await?;
                response.await?
            }
        }
        .ok_or_else(|| io::Error::new(io::ErrorKind::UnexpectedEof, "The host disconnected."))?;
        let mut value: serde_json::Value = serde_json::from_slice(&frame)?;
        if value["ok"] == true {
            Ok(Ok(value["result"].take()))
        } else {
            Ok(Err(serde_json::from_value(value["error"].take())?))
        }
    }
}
