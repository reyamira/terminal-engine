use super::service::empty_result;
use super::*;
use std::{
    io::Read,
    sync::{Arc, Mutex},
};
use tokio::{
    io::{AsyncRead, AsyncReadExt},
    task::JoinHandle,
    time::Instant,
};
use tokio_util::sync::CancellationToken;

pub(super) type Artifacts = Vec<(Artifact, Vec<u8>)>;

#[cfg(unix)]
struct Child {
    child: tokio::process::Child,
    group: Option<rustix::process::Pid>,
}

#[cfg(unix)]
impl Child {
    fn kill_group(&self) -> std::io::Result<()> {
        if let Some(group) = self.group {
            match rustix::process::kill_process_group(group, rustix::process::Signal::KILL) {
                Ok(()) | Err(rustix::io::Errno::SRCH) => (),
                Err(error) => return Err(error.into()),
            }
        }
        Ok(())
    }
}

#[cfg(unix)]
impl Drop for Child {
    fn drop(&mut self) {
        // The leader has not been reaped while this group handle is armed.
        let _ = self.kill_group();
    }
}

struct Pump {
    data: Arc<Mutex<Capture>>,
    reader: JoinHandle<()>,
}

impl Pump {
    fn start(mut pipe: impl AsyncRead + Unpin + Send + 'static, limit: usize) -> Self {
        let data = Arc::new(Mutex::new(Capture::default()));
        let output = data.clone();
        let reader = tokio::spawn(async move {
            let mut chunk = [0; 8192];
            loop {
                match pipe.read(&mut chunk).await {
                    Ok(0) => return,
                    Ok(count) => {
                        let mut capture = output.lock().unwrap();
                        let keep = count.min(limit.saturating_sub(capture.bytes.len()));
                        capture.bytes.extend_from_slice(&chunk[..keep]);
                        capture.truncated |= keep != count;
                    }
                    Err(error) => {
                        output.lock().unwrap().error = Some(error.to_string());
                        return;
                    }
                }
            }
        });
        Self { data, reader }
    }

    async fn finish(mut self, deadline: Instant) -> Capture {
        // A program can deliberately escape its process group and retain a pipe.
        // Never wait indefinitely for that pipe; partial capture remains readable.
        if tokio::time::timeout_at(deadline, &mut self.reader)
            .await
            .is_err()
        {
            self.reader.abort();
            let _ = (&mut self.reader).await;
            self.data.lock().unwrap().truncated = true;
        }
        std::mem::take(&mut *self.data.lock().unwrap())
    }
}

impl Drop for Pump {
    fn drop(&mut self) {
        self.reader.abort();
    }
}

#[cfg(unix)]
pub(super) async fn run(
    operation: &Operation,
    command: &Command,
    limits: &Limits,
    cancel: &CancellationToken,
    stop: &CancellationToken,
    deadline: Instant,
) -> (TaskResult, Artifacts) {
    if cancel.is_cancelled() || stop.is_cancelled() {
        return (empty_result(Status::Cancelled), Vec::new());
    }
    if Instant::now() >= deadline {
        return (empty_result(Status::TimedOut), Vec::new());
    }
    let artifact_directory = match tempfile::tempdir() {
        Ok(directory) => directory,
        Err(error) => {
            let mut result = empty_result(Status::Failed);
            result
                .errors
                .push(format!("artifact directory creation failed: {error}"));
            return (result, Vec::new());
        }
    };
    let mut builder = tokio::process::Command::new(&operation.program);
    builder
        .args(operation.arguments(command))
        .current_dir(&operation.directory)
        .env_clear()
        .envs(&operation.environment)
        .env("TERMINAL_ENGINE_ARTIFACT_DIR", artifact_directory.path())
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true)
        .process_group(0);
    let mut process = match builder.spawn() {
        Ok(child) => Child {
            group: rustix::process::Pid::from_raw(child.id().unwrap() as i32),
            child,
        },
        Err(error) => {
            let mut result = empty_result(Status::Failed);
            result.errors.push(format!("process spawn failed: {error}"));
            return (result, Vec::new());
        }
    };
    let stdout = Pump::start(process.child.stdout.take().unwrap(), limits.output_bytes);
    let stderr = Pump::start(process.child.stderr.take().unwrap(), limits.output_bytes);
    let pid = process.group.unwrap();
    // waitid(WNOWAIT) supplies a real completion event without releasing the PID.
    // Group cleanup MUST precede child.wait(), which reaps the leader.
    let mut exited = tokio::task::spawn_blocking(move || {
        loop {
            match rustix::process::waitid(
                rustix::process::WaitId::Pid(pid),
                rustix::process::WaitIdOptions::EXITED | rustix::process::WaitIdOptions::NOWAIT,
            ) {
                Err(rustix::io::Errno::INTR) => continue,
                result => return result.map(|_| ()),
            }
        }
    });
    let mut result = empty_result(Status::Failed);
    let event = tokio::select! {
        biased;
        _ = cancel.cancelled() => { result.status = Status::Cancelled; None },
        _ = stop.cancelled() => { result.status = Status::Cancelled; None },
        _ = tokio::time::sleep_until(deadline) => { result.status = Status::TimedOut; None },
        event = &mut exited => Some(event),
    };
    let completed = event.is_some();
    match event {
        Some(Ok(Ok(()))) | None => {
            if let Err(error) = process.kill_group() {
                result
                    .errors
                    .push(format!("process-group cleanup failed: {error}"));
            }
        }
        Some(Ok(Err(error))) => {
            // An external reaper invalidates numeric group ownership. Do not signal it.
            process.group = None;
            result
                .errors
                .push(format!("non-reaping process wait failed: {error}"));
        }
        Some(Err(error)) => {
            result
                .errors
                .push(format!("process waiter failed: {error}"));
            if let Err(error) = process.kill_group() {
                result.errors.push(error.to_string());
            }
        }
    }
    if !completed {
        let _ = exited.await;
    }
    match process.child.wait().await {
        Ok(status) => {
            process.group = None;
            result.exit_code = status.code();
            if completed && result.errors.is_empty() {
                result.status = if status.success() {
                    Status::Succeeded
                } else {
                    Status::Failed
                };
            }
        }
        Err(error) => {
            process.group = None;
            result.errors.push(format!("process reap failed: {error}"));
        }
    }
    // This timer limits final drain only; it does not discover process state.
    let drain = Instant::now() + Duration::from_millis(100);
    let (out, err) = tokio::join!(stdout.finish(drain), stderr.finish(drain));
    result.stdout = out;
    result.stderr = err;
    let paths = operation.artifacts.clone();
    let max = limits.artifact_bytes;
    let (artifacts, errors) = match tokio::task::spawn_blocking(move || {
        collect_artifacts(&paths, artifact_directory.path(), max)
    })
    .await
    {
        Ok(collected) => collected,
        Err(error) => (
            Vec::new(),
            vec![format!("artifact collection failed: {error}")],
        ),
    };
    result.errors.extend(errors);
    result.artifacts = artifacts
        .iter()
        .map(|(artifact, _)| artifact.clone())
        .collect();
    (result, artifacts)
}

#[cfg(not(unix))]
pub(super) async fn run(
    _operation: &Operation,
    _command: &Command,
    _limits: &Limits,
    _cancel: &CancellationToken,
    _stop: &CancellationToken,
    _deadline: Instant,
) -> (TaskResult, Artifacts) {
    unreachable!("Server::start rejects unsupported platforms")
}

#[cfg(unix)]
fn collect_artifacts(
    paths: &BTreeMap<String, PathBuf>,
    directory: &std::path::Path,
    max: usize,
) -> (Artifacts, Vec<String>) {
    let mut artifacts = Vec::new();
    let mut errors = Vec::new();
    let mut remaining = max;
    for (name, path) in paths {
        let read = || -> std::io::Result<Vec<u8>> {
            use rustix::fs::{Mode, OFlags, open, openat};
            let mut dir = open(
                directory,
                OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                Mode::empty(),
            )?;
            let mut components = path.components().peekable();
            while let Some(component) = components.next() {
                let name = component.as_os_str();
                if components.peek().is_some() {
                    dir = openat(
                        &dir,
                        name,
                        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                        Mode::empty(),
                    )?;
                } else {
                    let fd = openat(
                        &dir,
                        name,
                        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
                        Mode::empty(),
                    )?;
                    let file = std::fs::File::from(fd);
                    if !file.metadata()?.is_file() {
                        return Err(std::io::Error::other("artifact is not a regular file"));
                    }
                    let mut bytes = Vec::new();
                    file.take(remaining as u64 + 1).read_to_end(&mut bytes)?;
                    if bytes.len() > remaining {
                        return Err(std::io::Error::other("artifact byte ceiling exceeded"));
                    }
                    return Ok(bytes);
                }
            }
            unreachable!("validated relative artifact path")
        };
        match read() {
            Ok(bytes) => {
                remaining -= bytes.len();
                let artifact = Artifact {
                    name: name.clone(),
                    size: bytes.len() as u64,
                    digest: crate::artifact::Id(*blake3::hash(&bytes).as_bytes()),
                };
                artifacts.push((artifact, bytes));
            }
            Err(error) => errors.push(format!("artifact {name}: {error}")),
        }
    }
    (artifacts, errors)
}
