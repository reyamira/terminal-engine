//! Own all tasks in one relay generation, including upstream detached upgrades.
use super::*;
use tokio::sync::oneshot;

pub(super) struct Generation {
    launch: Option<oneshot::Sender<()>>,
    ready: Option<oneshot::Receiver<()>>,
    stop: Option<oneshot::Sender<()>>,
    completed: oneshot::Receiver<Result<()>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Generation {
    /// Allocate the runtime and thread without accepting connections yet.
    /// Preparation failure must not stop the previous, healthy generation.
    pub(super) async fn prepare(config: ServerConfig) -> Result<Self> {
        let (allocated, allocation) = oneshot::channel();
        let (launch, launched) = oneshot::channel();
        let (ready, readiness) = oneshot::channel();
        let (stop, stopped) = oneshot::channel();
        let (complete, completed) = oneshot::channel();
        let thread = std::thread::Builder::new()
            .name("private-relay".into())
            .spawn(move || {
                // Construct and destroy the runtime on its own thread, including
                // allocation failures. Never drop a runtime inside the caller's runtime.
                let runtime = match tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                {
                    Ok(runtime) => runtime,
                    Err(error) => {
                        let _ = allocated.send(Err(Error::from(error)));
                        return;
                    }
                };
                let _ = allocated.send(Ok(()));
                let result = runtime.block_on(async move {
                    if launched.await.is_err() {
                        return Ok(());
                    }
                    serve(config, ready, stopped).await
                });
                // Server::shutdown only snapshots registered clients. Runtime destruction
                // cancels and drops detached upgrade/authentication futures as well.
                // Publish completion only after every old task and socket is gone.
                drop(runtime);
                let _ = complete.send(result);
            })?;
        let generation = Self {
            launch: Some(launch),
            ready: Some(readiness),
            stop: Some(stop),
            completed,
            thread: Some(thread),
        };
        allocation.await.map_err(|_| {
            Error::Remote("private relay runtime stopped during preparation".into())
        })??;
        Ok(generation)
    }

    pub(super) async fn start(mut self) -> Result<Self> {
        let _ = self.launch.take().unwrap().send(());
        if self.ready.take().unwrap().await.is_err() {
            self.wait().await?;
            return Err(Error::Remote("private relay stopped during startup".into()));
        }
        Ok(self)
    }

    pub(super) fn running(&self) -> bool {
        self.thread
            .as_ref()
            .is_some_and(|thread| !thread.is_finished())
    }

    /// Cancellation-safe until completion: no await occurs after consuming the result.
    pub(super) async fn wait(&mut self) -> Result<()> {
        let result = (&mut self.completed).await;
        // Completion is sent only after runtime teardown, so this joins an exiting
        // thread rather than blocking an async worker on pending network tasks.
        self.thread
            .take()
            .unwrap()
            .join()
            .map_err(|_| Error::Remote("private relay runtime thread panicked".into()))?;
        result
            .map_err(|_| Error::Remote("private relay runtime stopped without a result".into()))?
    }

    pub(super) async fn shutdown(mut self) -> Result<()> {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        self.wait().await
    }
}

impl Drop for Generation {
    fn drop(&mut self) {
        // Cancellation cannot leave an independently running generation behind.
        // Closing launch also releases a prepared generation that never started.
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
    }
}

async fn serve(
    config: ServerConfig,
    ready: oneshot::Sender<()>,
    stopped: oneshot::Receiver<()>,
) -> Result<()> {
    let mut server = Server::spawn(config).await.map_err(relay_error)?;
    if ready.send(()).is_err() {
        return server.shutdown().await.map_err(relay_error);
    }
    tokio::select! {
        result = server.join() => result.map_err(relay_error)?.map_err(relay_error),
        _ = stopped => server.shutdown().await.map_err(relay_error),
    }
}
