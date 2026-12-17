//! Private, child-lived terminal resources and interactive shell startup.
use std::{
    env,
    ffi::OsString,
    fs::{self, DirBuilder, OpenOptions},
    io::{self, Write},
    os::unix::{
        ffi::OsStrExt,
        fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt},
        process::CommandExt,
    },
    path::Path,
    process::Command,
};

const TERMINFO: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/ghostty.terminfo.bin"));
const GHOSTTY_LICENSE: &[u8] =
    include_bytes!("../../../resources/ghostty/licenses/GHOSTTY-MIT.txt");

/// Respect an explicit environment shell, then consult the account database.
/// POSIX uses /bin/sh when the account has no configured login shell.
pub(crate) fn default_shell() -> io::Result<String> {
    match env::var("SHELL") {
        Ok(shell) if !shell.is_empty() => return Ok(shell),
        Err(env::VarError::NotUnicode(_)) => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "SHELL must be UTF-8",
            ));
        }
        _ => {}
    }
    nix::unistd::User::from_uid(nix::unistd::Uid::current())?
        .map(|user| user.shell.into_os_string())
        .filter(|shell| !shell.is_empty())
        .unwrap_or_else(|| OsString::from("/bin/sh"))
        .into_string()
        .map_err(|_| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "account login shell must be UTF-8",
            )
        })
}

#[derive(Clone, Copy)]
enum Shell {
    Bash,
    Zsh,
    Fish,
}

impl Shell {
    fn detect(executable: &str) -> Option<Self> {
        // Apple's system Bash predates the supported hook facilities.
        if cfg!(target_os = "macos") && executable == "/bin/bash" {
            return None;
        }
        match Path::new(executable).file_name()?.as_bytes() {
            b"bash" => Some(Self::Bash),
            b"zsh" => Some(Self::Zsh),
            b"fish" => Some(Self::Fish),
            _ => None,
        }
    }
}

/// Kept by the PTY until its child is reaped. Never uses HOME, user caches, or shared files.
pub(crate) struct Resources {
    path: tempfile::TempDir,
}

impl Resources {
    fn new() -> io::Result<Self> {
        let path = tempfile::Builder::new()
            .prefix("terminal-engine-resources-")
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir_in("/tmp")?;
        Ok(Self { path })
    }

    fn write(&self, name: &str, data: &[u8]) -> io::Result<()> {
        let path = self.path.path().join(name);
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(path.parent().unwrap())?;
        // The private 0700 directory and exclusive 0600 files prevent collisions and overwrites.
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path)?
            .write_all(data)
    }

    fn install(&self, shell: Option<Shell>) -> io::Result<()> {
        self.write(
            "NOTICE.txt",
            include_bytes!("../../../resources/ghostty/NOTICE.txt"),
        )?;
        if !TERMINFO.is_empty() {
            self.write("terminfo/x/xterm-ghostty", TERMINFO)?;
            DirBuilder::new()
                .mode(0o700)
                .create(self.path.path().join("terminfo/g"))?;
            fs::hard_link(
                self.path.path().join("terminfo/x/xterm-ghostty"),
                self.path.path().join("terminfo/g/ghostty"),
            )?;
            self.write(
                "terminfo/ghostty.terminfo",
                include_bytes!("../../../resources/ghostty/terminfo/ghostty.terminfo"),
            )?;
        }
        macro_rules! install {
            ($name:literal) => {
                self.write(
                    $name,
                    include_bytes!(concat!("../../../resources/ghostty/", $name)),
                )?
            };
        }
        if !TERMINFO.is_empty() || shell.is_some() {
            self.write("licenses/GHOSTTY-MIT.txt", GHOSTTY_LICENSE)?;
        }
        match shell {
            Some(Shell::Bash) => self.write(
                "bash.sh",
                include_bytes!("../../../resources/terminal-engine/bash.sh"),
            )?,
            Some(Shell::Zsh) => self.write(
                "zsh/.zshenv",
                include_bytes!("../../../resources/terminal-engine/zsh/.zshenv"),
            )?,
            Some(Shell::Fish) => {
                install!("shell-integration/fish/vendor_conf.d/ghostty-shell-integration.fish");
                self.write(
                    "shell-integration/fish/vendor_conf.d/terminal-engine.fish",
                    include_bytes!(
                        "../../../resources/terminal-engine/fish/vendor_conf.d/terminal-engine.fish"
                    ),
                )?;
            }
            None => {}
        }
        Ok(())
    }
}

/// Requested shell integration errors are visible; terminfo-only failures use xterm-256color.
/// Only the child command's environment changes; no process-wide environment writes occur.
pub(crate) fn configure(
    command: &mut Command,
    executable: &str,
    integration: bool,
) -> io::Result<Option<Resources>> {
    let shell = if integration {
        Shell::detect(executable)
    } else {
        None
    };
    if shell.is_none() && TERMINFO.is_empty() {
        return Ok(None);
    }
    let prepare = || -> io::Result<Resources> {
        let resources = Resources::new()?;
        resources.install(shell)?;
        Ok(resources)
    };
    let resources = match prepare() {
        Ok(resources) => resources,
        Err(error) if shell.is_some() => {
            return Err(io::Error::new(
                error.kind(),
                format!("cannot prepare shell integration for {executable}: {error}"),
            ));
        }
        Err(_) => return Ok(None),
    };
    if !TERMINFO.is_empty() {
        let database = resources.path.path().join("terminfo");
        let mut search = database.as_os_str().to_os_string();
        if let Some(previous) = env::var_os("TERMINFO").filter(|value| !value.is_empty()) {
            search.push(":");
            search.push(previous);
        }
        search.push(":");
        // An empty final component retains ncurses' system database search.
        search.push(env::var_os("TERMINFO_DIRS").unwrap_or_default());
        command
            .env("TERM", "xterm-ghostty")
            .env("TERMINFO", &database)
            .env("TERMINFO_DIRS", search);
    }
    if let Some(shell) = shell {
        match shell {
            Shell::Bash => {
                // Bash skips --rcfile for a login argv[0]. The hook loads
                // the login profiles instead, without changing POSIX mode.
                command
                    .arg0("bash")
                    .arg("--rcfile")
                    .arg(resources.path.path().join("bash.sh"))
                    .env("ENGINE_LOGIN", "1");
            }
            Shell::Zsh => {
                command
                    .env("ZDOTDIR", resources.path.path().join("zsh"))
                    .env_remove("ENGINE_ZDOTDIR");
                if let Some(previous) = env::var_os("ZDOTDIR") {
                    command.env("ENGINE_ZDOTDIR", previous);
                }
            }
            Shell::Fish => {
                let integration = resources.path.path().join("shell-integration");
                let mut search = integration.as_os_str().to_os_string();
                search.push(":");
                search.push(
                    env::var_os("XDG_DATA_DIRS")
                        .filter(|value| !value.is_empty())
                        .unwrap_or_else(|| OsString::from("/usr/local/share:/usr/share")),
                );
                command
                    .env("GHOSTTY_RESOURCES_DIR", resources.path.path())
                    .env("GHOSTTY_SHELL_FEATURES", "cursor:steady,title")
                    .env("XDG_DATA_DIRS", search)
                    .env("GHOSTTY_SHELL_INTEGRATION_XDG_DIR", integration);
            }
        }
    }
    Ok(Some(resources))
}
