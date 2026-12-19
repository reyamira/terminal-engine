use anyhow::{Context, Result, bail};
use notify::{RecommendedWatcher, RecursiveMode, Watcher};
use std::{
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

pub(crate) struct Token {
    value: String,
    path: PathBuf,
    source: PathBuf,
    identity: (u64, u64),
    modified: std::time::SystemTime,
    revoked: AtomicBool,
}

impl Token {
    pub(crate) fn load(path: &Path) -> Result<Self> {
        let absolute = std::env::current_dir()?.join(path);
        let source = std::fs::canonicalize(absolute.parent().context("token file has no parent")?)?
            .join(absolute.file_name().context("token file has no name")?);
        let path = std::fs::canonicalize(path).context("cannot open token file")?;
        let value = std::fs::read_to_string(&path).context("cannot read token file")?;
        let value = value.trim().to_owned();
        if value.len() != 64 || !value.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            bail!("token file must contain 64 hexadecimal characters");
        }
        let metadata = std::fs::metadata(&path)?;
        Ok(Self {
            value,
            path,
            source,
            identity: (metadata.dev(), metadata.ino()),
            modified: metadata.modified()?,
            revoked: AtomicBool::new(false),
        })
    }

    pub(crate) fn matches(&self, supplied: &str) -> bool {
        if self.revoked.load(Ordering::Acquire) {
            return false;
        }
        let Ok(metadata) = std::fs::metadata(&self.source) else {
            return false;
        };
        if (metadata.dev(), metadata.ino()) != self.identity
            || metadata.modified().ok() != Some(self.modified)
        {
            return false;
        }
        let Ok(current) = std::fs::read_to_string(&self.source) else {
            return false;
        };
        if current.trim() != self.value {
            return false;
        }
        let mut difference = supplied.len() ^ self.value.len();
        for (left, right) in supplied.bytes().zip(self.value.bytes()) {
            difference |= (left ^ right) as usize;
        }
        difference == 0
    }

    pub(crate) fn revoke(&self) {
        self.revoked.store(true, Ordering::Release);
    }

    pub(crate) fn is_asset(&self, path: &Path, metadata: &std::fs::Metadata) -> bool {
        path == self.path
            || path == self.source
            || (metadata.dev(), metadata.ino()) == self.identity
            || std::fs::metadata(&self.source).is_ok_and(|current| {
                (current.dev(), current.ino()) == (metadata.dev(), metadata.ino())
            })
    }

    pub(crate) fn watch(
        self: &Arc<Self>,
        revoke: impl Fn() + Send + 'static,
    ) -> Result<RecommendedWatcher> {
        let path = self.path.clone();
        let source = self.source.clone();
        let mut watcher =
            notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
                // Any relevant filesystem event invalidates the capability, including same-content replacement.
                match event {
                    Ok(event)
                        if event.kind.is_modify()
                            || event.kind.is_remove()
                            || event.kind.is_create() =>
                    {
                        if event.paths.iter().any(|candidate| {
                            candidate == &path
                                || candidate == &source
                                || Some(candidate.as_path()) == path.parent()
                                || Some(candidate.as_path()) == source.parent()
                        }) {
                            revoke();
                        }
                    }
                    Err(_) => revoke(),
                    _ => {}
                }
            })?;
        watcher.watch(
            self.path.parent().context("token file has no parent")?,
            RecursiveMode::NonRecursive,
        )?;
        if self.source.parent() != self.path.parent() {
            watcher.watch(
                self.source.parent().context("token file has no parent")?,
                RecursiveMode::NonRecursive,
            )?;
        }
        Ok(watcher)
    }
}
