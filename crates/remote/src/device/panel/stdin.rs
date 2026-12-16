#[cfg(not(unix))]
pub(super) type Reader = tokio::io::Stdin;

#[cfg(not(unix))]
pub(super) fn reader() -> crate::Result<Reader> {
    Ok(tokio::io::stdin())
}

#[cfg(unix)]
pub(super) use unix::{Reader, reader};

#[cfg(unix)]
mod unix {
    use rustix::fs::{OFlags, fcntl_getfl, fcntl_setfl};
    use std::{
        fs::File,
        io::{self, IsTerminal},
        os::{
            fd::{AsRawFd, RawFd},
            unix::fs::FileTypeExt,
        },
        pin::Pin,
        task::{Context, Poll, ready},
    };
    use tokio::io::{AsyncRead, ReadBuf, unix::AsyncFd};

    pub(crate) struct Reader {
        inner: Kind,
    }

    enum Kind {
        Poll(AsyncFd<Nonblocking>),
        File(tokio::fs::File),
    }

    struct Nonblocking {
        file: File,
        original: OFlags,
    }

    impl AsRawFd for Nonblocking {
        fn as_raw_fd(&self) -> RawFd {
            self.file.as_raw_fd()
        }
    }

    impl Drop for Nonblocking {
        fn drop(&mut self) {
            let _ = fcntl_setfl(&self.file, self.original);
        }
    }

    pub(crate) fn reader() -> crate::Result<Reader> {
        let fd = rustix::io::dup(io::stdin()).map_err(io::Error::from)?;
        let file = File::from(fd);
        let kind = file.metadata()?.file_type();
        // Regular files and /dev/null do not support readiness registration.
        if !file.is_terminal() && !kind.is_fifo() && !kind.is_socket() {
            return Ok(Reader {
                inner: Kind::File(tokio::fs::File::from_std(file)),
            });
        }
        let original = fcntl_getfl(&file).map_err(io::Error::from)?;
        fcntl_setfl(&file, original | OFlags::NONBLOCK).map_err(io::Error::from)?;
        // SAFETY: this wrapper owns the duplicate and never replaces or closes it
        // during registration. Drop restores the flags even if registration fails.
        let fd = unsafe { AsyncFd::register(Nonblocking { file, original }) }
            .map_err(io::Error::from)?;
        Ok(Reader {
            inner: Kind::Poll(fd),
        })
    }

    impl AsyncRead for Reader {
        fn poll_read(
            self: Pin<&mut Self>,
            cx: &mut Context<'_>,
            buf: &mut ReadBuf<'_>,
        ) -> Poll<io::Result<()>> {
            match &mut self.get_mut().inner {
                Kind::File(file) => Pin::new(file).poll_read(cx, buf),
                Kind::Poll(fd) => loop {
                    let mut readiness = ready!(fd.poll_read_ready(cx))?;
                    match readiness.try_io(|fd| {
                        rustix::io::read(&fd.get_ref().file, buf.initialize_unfilled())
                            .map_err(io::Error::from)
                    }) {
                        Ok(Ok(length)) => {
                            buf.advance(length);
                            return Poll::Ready(Ok(()));
                        }
                        Ok(Err(error)) if error.kind() == io::ErrorKind::Interrupted => continue,
                        Ok(Err(error)) => return Poll::Ready(Err(error)),
                        Err(_) => continue,
                    }
                },
            }
        }
    }
}
