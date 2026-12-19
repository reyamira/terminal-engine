use anyhow::Result;
use nix::{
    fcntl::{FcntlArg, FdFlag, OFlag, fcntl},
    pty::openpty,
    sys::signal::{Signal, killpg},
    unistd::{Pid, setsid},
};
use std::{
    fs::File,
    io,
    os::{fd::AsRawFd, unix::process::CommandExt},
    process::{Child, Command, Stdio},
    sync::Arc,
};
use terminal_engine::PtySize;

pub(super) struct Pty {
    pub master: Arc<File>,
    pub child: Child,
}
impl Pty {
    pub fn spawn(arguments: Vec<String>, columns: u16, rows: u16) -> Result<Self> {
        let size = libc::winsize {
            ws_col: columns,
            ws_row: rows,
            ws_xpixel: columns * 8,
            ws_ypixel: rows * 16,
        };
        let pair = openpty(Some(&size), None)?;
        let master = File::from(pair.master);
        let slave = File::from(pair.slave);
        for file in [&master, &slave] {
            fcntl(file, FcntlArg::F_SETFD(FdFlag::FD_CLOEXEC))?;
        }
        let flags = OFlag::from_bits_truncate(fcntl(&master, FcntlArg::F_GETFL)?);
        fcntl(&master, FcntlArg::F_SETFL(flags | OFlag::O_NONBLOCK))?;
        let mut command = Command::new(&arguments[0]);
        command
            .args(&arguments[1..])
            .env("TERM", "xterm-256color")
            .env("COLORTERM", "truecolor")
            .env("TERM_PROGRAM", "terminal-engine-browser-host")
            .env_remove("OSC7577_TOKEN")
            .stdin(Stdio::from(slave.try_clone()?))
            .stdout(Stdio::from(slave.try_clone()?))
            .stderr(Stdio::from(slave));
        // Only async-signal-safe system calls run after fork and before exec.
        unsafe {
            command.pre_exec(|| {
                setsid()?;
                if libc::ioctl(0, libc::TIOCSCTTY as _, 0) < 0 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let child = command.spawn()?;
        Ok(Self {
            master: Arc::new(master),
            child,
        })
    }
}
impl Drop for Pty {
    fn drop(&mut self) {
        // This child owns a new session and process group. Never signal the host group.
        let group = Pid::from_raw(self.child.id() as libc::pid_t);
        let _ = killpg(group, Signal::SIGHUP);
        let _ = killpg(group, Signal::SIGKILL);
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

pub(super) fn resize(master: &File, size: PtySize) -> io::Result<()> {
    let size = libc::winsize {
        ws_col: size.columns,
        ws_row: size.rows,
        ws_xpixel: size.width,
        ws_ypixel: size.height,
    };
    if unsafe { libc::ioctl(master.as_raw_fd(), libc::TIOCSWINSZ, &size) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}
