//! Minimal Unix terminal host: raw stdin, owner-thread parsing, and VT redraws.
//! Geometry is fixed at startup. Use gpu-terminal for a resizable window host.
use nix::sys::termios::{self, SetArg, Termios};
use std::{
    io::{self, IsTerminal, Read, Write},
    os::{fd::AsRawFd, unix::net::UnixStream},
    sync::mpsc,
    thread,
};
use terminal_engine::{Scheduler, SessionOptions};

struct TerminalGuard(Termios);
impl TerminalGuard {
    fn enter() -> terminal_engine::Result<Self> {
        if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
            return Err("interactive requires terminal stdin and stdout".into());
        }
        let original = termios::tcgetattr(io::stdin()).map_err(io::Error::from)?;
        let mut raw = original.clone();
        termios::cfmakeraw(&mut raw);
        termios::tcsetattr(io::stdin(), SetArg::TCSANOW, &raw).map_err(io::Error::from)?;
        let guard = Self(original);
        io::stdout().write_all(b"\x1b[?1049h\x1b[?25l")?;
        Ok(guard)
    }
}
impl Drop for TerminalGuard {
    fn drop(&mut self) {
        let _ = io::stdout().write_all(b"\x1b[0m\x1b[?25h\x1b[?1049l");
        let _ = io::stdout().flush();
        let _ = termios::tcsetattr(io::stdin(), SetArg::TCSANOW, &self.0);
    }
}

fn run() -> terminal_engine::Result<i32> {
    let _terminal = TerminalGuard::enter()?;
    let mut size = std::mem::MaybeUninit::<libc::winsize>::zeroed();
    // TIOCGWINSZ writes exactly one winsize to this valid pointer.
    let size = if unsafe { libc::ioctl(0, libc::TIOCGWINSZ, size.as_mut_ptr()) } == 0 {
        Some(unsafe { size.assume_init() })
    } else {
        None
    };
    let mut scheduler = Scheduler::default();
    let options = {
        let mut options: SessionOptions = Default::default();
        options.columns = size.as_ref().map_or(80, |s| u32::from(s.ws_col).max(1));
        options.rows = size.as_ref().map_or(24, |s| u32::from(s.ws_row).max(1));
        options
    };
    let arguments: Vec<_> = std::env::args_os().skip(1).collect();
    let id = if let Some(program) = arguments.first() {
        let mut command = std::process::Command::new(program);
        command.args(&arguments[1..]);
        scheduler.spawn_command(options, command)?
    } else {
        scheduler.spawn(options)?
    };
    let (sender, receiver) = mpsc::sync_channel(8);
    let wake = scheduler.wake_handle();
    let (mut cancel, stop) = UnixStream::pair()?;
    let input = thread::spawn(move || {
        let stdin = io::stdin();
        let mut stdin = stdin.lock();
        let mut buffer = [0; 4096];
        loop {
            let mut fds = [
                libc::pollfd {
                    fd: 0,
                    events: libc::POLLIN,
                    revents: 0,
                },
                libc::pollfd {
                    fd: stop.as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                },
            ];
            // Both descriptors remain owned for the duration of this blocking wait.
            if unsafe { libc::poll(fds.as_mut_ptr(), 2, -1) } < 0 {
                if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                break;
            }
            if fds[1].revents != 0 {
                break;
            }
            let message = match stdin.read(&mut buffer) {
                Ok(0) => break,
                Ok(count) => Ok(buffer[..count].to_vec()),
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) => Err(error),
            };
            let failed = message.is_err();
            if sender.send(message).is_err() {
                break;
            }
            wake.wake();
            if failed {
                break;
            }
        }
        wake.wake();
    });
    let result = (|| {
        loop {
            let mut input_closed = false;
            loop {
                match receiver.try_recv() {
                    Ok(bytes) => {
                        let bytes = bytes?;
                        scheduler
                            .with_session(id, |session| session.send(&bytes))
                            .unwrap()
                            .1?;
                    }
                    Err(mpsc::TryRecvError::Empty) => break,
                    Err(mpsc::TryRecvError::Disconnected) => {
                        input_closed = true;
                        break;
                    }
                }
            }
            for update in scheduler.service() {
                if let Some(error) = update.error {
                    return Err(error);
                }
                let session = scheduler.session(id).unwrap();
                let cursor = session.input_modes()?.cursor;
                let mut stdout = io::stdout().lock();
                write!(
                    stdout,
                    "\x1b[?25l\x1b[H\x1b[2J{}\x1b[{};{}H{}",
                    session
                        .read(
                            terminal_engine::ReadScope::Screen,
                            terminal_engine::ReadFormat::Vt
                        )?
                        .replace('\n', "\r\n"),
                    u32::from(cursor.row) + 1,
                    u32::from(cursor.column) + 1,
                    if cursor.visible { "\x1b[?25h" } else { "" }
                )?;
                stdout.flush()?;
                if !update.alive && update.output_drained {
                    return Ok(session
                        .intelligence()
                        .process
                        .ok_or("missing process exit")?
                        .exit_code);
                }
            }
            if input_closed {
                return Err("terminal input closed before the child exited".into());
            }
            scheduler.wait(None);
        }
    })();
    // Dropping the receiver also releases a producer blocked on its bounded channel.
    drop(receiver);
    let _ = cancel.write_all(&[1]);
    input.join().map_err(|_| "terminal input thread panicked")?;
    result
}

fn main() -> terminal_engine::Result<()> {
    let exit = run()?;
    println!("process exit: {exit}");
    if exit != 0 {
        return Err(format!("child exited with {exit}").into());
    }
    Ok(())
}
