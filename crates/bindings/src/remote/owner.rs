//! Blocking foreign calls dispatch onto one owned, cancellable async runtime.
use super::{RemoteError, failed};
use std::{
    future::Future,
    pin::Pin,
    rc::Rc,
    sync::{Mutex, mpsc},
    thread,
};
use tokio::sync::{mpsc as channel, oneshot};

type Result<T, E = RemoteError> = std::result::Result<T, E>;
type Task = Pin<Box<dyn Future<Output = ()>>>;
type Job<C> = Box<dyn FnOnce(Rc<C>) -> Task + Send>;

pub(crate) struct Owner<C> {
    jobs: channel::Sender<Job<C>>,
    stop: Mutex<Option<oneshot::Sender<()>>>,
    thread: Mutex<Option<thread::JoinHandle<()>>>,
}

impl<C: 'static> Owner<C> {
    pub(crate) fn start<I, F, S, G>(name: &str, initialize: I, shutdown: S) -> Result<Self>
    where
        I: FnOnce() -> F + Send + 'static,
        F: Future<Output = Result<C>> + 'static,
        S: FnOnce(Rc<C>) -> G + Send + 'static,
        G: Future<Output = ()> + 'static,
    {
        let (jobs, mut requests) = channel::channel::<Job<C>>(64);
        let (stop, mut stopped) = oneshot::channel();
        let (ready, startup) = mpsc::sync_channel(1);
        let thread = thread::Builder::new()
            .name(name.into())
            .spawn(move || {
                let runtime = match tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                {
                    Ok(runtime) => runtime,
                    Err(error) => {
                        let _ = ready.send(Err(failed(error)));
                        return;
                    }
                };
                let local = tokio::task::LocalSet::new();
                local.block_on(&runtime, async move {
                    let context = match initialize().await {
                        Ok(context) => Rc::new(context),
                        Err(error) => {
                            let _ = ready.send(Err(error));
                            return;
                        }
                    };
                    if ready.send(Ok(())).is_err() {
                        shutdown(context).await;
                        return;
                    }
                    let mut tasks = tokio::task::JoinSet::new();
                    loop {
                        tokio::select! {
                            biased;
                            _ = &mut stopped => break,
                            Some(_) = tasks.join_next(), if !tasks.is_empty() => {},
                            job = requests.recv(), if tasks.len() < 64 => {
                                let Some(job) = job else { break };
                                tasks.spawn_local(job(context.clone()));
                            }
                        }
                    }
                    requests.close();
                    tasks.abort_all();
                    shutdown(context).await;
                    while tasks.join_next().await.is_some() {}
                });
            })
            .map_err(failed)?;
        match startup.recv() {
            Ok(Ok(())) => Ok(Self {
                jobs,
                stop: Mutex::new(Some(stop)),
                thread: Mutex::new(Some(thread)),
            }),
            result => {
                let _ = thread.join();
                match result {
                    Ok(Err(error)) => Err(error),
                    _ => Err(RemoteError::Closed),
                }
            }
        }
    }

    pub(crate) fn run<T, F, G>(&self, operation: F) -> Result<T>
    where
        T: Send + 'static,
        F: FnOnce(Rc<C>) -> G + Send + 'static,
        G: Future<Output = Result<T>> + 'static,
    {
        let (reply, result) = mpsc::sync_channel(1);
        let job: Job<C> = Box::new(move |context| {
            Box::pin(async move {
                let _ = reply.send(operation(context).await);
            })
        });
        self.jobs.try_send(job).map_err(|error| match error {
            channel::error::TrySendError::Full(_) => RemoteError::Overloaded,
            channel::error::TrySendError::Closed(_) => RemoteError::Closed,
        })?;
        result.recv().map_err(|_| RemoteError::Closed)?
    }

    /// Concurrent queue estimate, not the number of active network operations.
    pub(crate) fn queue_pressure(&self) -> serde_json::Value {
        serde_json::json!({
            "capacity": self.jobs.max_capacity(),
            "queued_requests": self.jobs.max_capacity() - self.jobs.capacity(),
            "closed": self.jobs.is_closed(),
        })
    }

    pub(crate) fn close(&self) -> Result<()> {
        if let Some(stop) = self.stop.lock().map_err(failed)?.take() {
            let _ = stop.send(());
        }
        // Hold the join lock until shutdown completes, including concurrent callers.
        if let Some(thread) = self.thread.lock().map_err(failed)?.take() {
            thread
                .join()
                .map_err(|_| failed("remote owner thread panicked"))?;
        }
        Ok(())
    }
}

impl<C> Drop for Owner<C> {
    fn drop(&mut self) {
        if let Ok(stop) = self.stop.get_mut() {
            if let Some(stop) = stop.take() {
                let _ = stop.send(());
            }
        }
        if let Ok(thread) = self.thread.get_mut() {
            if let Some(thread) = thread.take() {
                let _ = thread.join();
            }
        }
    }
}
