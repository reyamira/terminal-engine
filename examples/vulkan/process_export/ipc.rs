use std::{
    io::{Read, Write},
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd},
        unix::{net::UnixStream, process::CommandExt},
    },
    process::{Child, Command},
    time::Duration,
};
use terminal_engine::dmabuf::{
    Result,
    transport::{Channel, Limits, wait_readable},
};
pub const LIMIT: Duration = Duration::from_secs(5);
pub fn limits(width: u32, height: u32) -> Limits {
    Limits {
        width,
        height,
        slots: 3,
        storage_bytes: u64::from(width).div_ceil(4096) * 4096 * 4 * u64::from(height) + 65536,
    }
}
pub fn finish(device: &wgpu::Device) -> Result<()> {
    device.poll(wgpu::PollType::Wait {
        submission_index: None,
        timeout: Some(LIMIT),
    })?;
    Ok(())
}
pub fn read_u64(stream: &mut UnixStream) -> Result<u64> {
    let mut bytes = [0; 8];
    stream.read_exact(&mut bytes)?;
    Ok(u64::from_le_bytes(bytes))
}
pub fn write_u64(stream: &mut UnixStream, value: u64) -> Result<()> {
    stream.write_all(&value.to_le_bytes())?;
    Ok(())
}
pub fn configure(stream: &UnixStream) -> Result<()> {
    stream.set_read_timeout(Some(LIMIT))?;
    stream.set_write_timeout(Some(LIMIT))?;
    Ok(())
}

/// Owns exactly one child. pidfd readiness gives bounded, event-driven exit waits.
pub struct Running {
    child: Option<Child>,
    pidfd: OwnedFd,
}
impl Running {
    pub fn spawn(
        mode: &str,
        node: &str,
        width: u32,
        height: u32,
        iterations: u32,
        channel: Channel,
    ) -> Result<(Self, UnixStream)> {
        let (parent, child) = UnixStream::pair()?;
        configure(&parent)?;
        let channel_fd = channel.into_fd();
        let a = channel_fd.as_raw_fd();
        let b = child.as_raw_fd();
        let mut command = Command::new(std::env::current_exe()?);
        command.args([
            mode,
            node,
            &width.to_string(),
            &height.to_string(),
            &iterations.to_string(),
            &a.to_string(),
            &b.to_string(),
        ]);
        // Only the child copy clears CLOEXEC. The parent never exposes inheritable FDs.
        unsafe {
            command.pre_exec(move || {
                for fd in [a, b] {
                    let flags = libc::fcntl(fd, libc::F_GETFD);
                    if flags < 0 || libc::fcntl(fd, libc::F_SETFD, flags & !libc::FD_CLOEXEC) < 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                }
                Ok(())
            });
        }
        let mut process = command.spawn()?;
        let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, process.id(), 0) };
        if fd < 0 {
            let error = std::io::Error::last_os_error();
            let _ = process.kill();
            return Err(error.into());
        }
        let pidfd = unsafe { OwnedFd::from_raw_fd(fd as i32) };
        Ok((
            Self {
                child: Some(process),
                pidfd,
            },
            parent,
        ))
    }
    pub fn finish(&mut self) -> Result<()> {
        use std::os::fd::AsFd;
        wait_readable(self.pidfd.as_fd(), LIMIT)?;
        let status = self.child.as_mut().ok_or("child already reaped")?.wait()?;
        self.child.take();
        if !status.success() {
            return Err(format!("child failed: {status}").into());
        }
        Ok(())
    }
}
impl Drop for Running {
    fn drop(&mut self) {
        use std::os::fd::AsFd;
        if let Some(child) = self.child.as_mut() {
            let _ = child.kill();
            if wait_readable(self.pidfd.as_fd(), LIMIT).is_ok() {
                let _ = child.wait();
            }
        }
    }
}
