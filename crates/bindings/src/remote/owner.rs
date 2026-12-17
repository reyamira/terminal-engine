//! Blocking foreign calls dispatch onto one owned, cancellable async runtime.
use super::{RemoteError, failed};
use std::{
    future::Future,
    panic::{AssertUnwindSafe, catch_unwind},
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
                    // Drop queued requests and active futures before closing their context.
                    drop(requests);
                    tasks.abort_all();
                    while tasks.join_next().await.is_some() {}
                    shutdown(context).await;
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
                let joined = thread.join();
                match result {
                    Ok(Err(error)) => Err(error),
                    _ if joined.is_err() => {
                        Err(failed("remote owner thread panicked during startup"))
                    }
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
                let result = match catch_unwind(AssertUnwindSafe(|| operation(context))) {
                    Ok(future) => {
                        let mut future = std::pin::pin!(future);
                        std::future::poll_fn(|cx| {
                            match catch_unwind(AssertUnwindSafe(|| future.as_mut().poll(cx))) {
                                Ok(result) => result,
                                Err(_) => std::task::Poll::Ready(Err(failed(
                                    "remote operation panicked",
                                ))),
                            }
                        })
                        .await
                    }
                    Err(_) => Err(failed("remote operation panicked")),
                };
                let _ = reply.send(result);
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn task_panics_return_failure_without_closing_the_owner() {
        let startup: Result<Owner<()>> = Owner::start(
            "binding-startup-panic-test",
            || async { panic!("initialization panic") },
            |_| async {},
        );
        assert!(matches!(startup, Err(RemoteError::Failed { .. })));
        let owner = Owner::start("binding-panic-test", || async { Ok(()) }, |_| async {}).unwrap();
        let result: Result<()> = owner.run(|_| async { panic!("operation panic") });
        assert!(matches!(result, Err(RemoteError::Failed { .. })));
        let result: Result<()> = owner.run(|_| -> std::future::Ready<Result<()>> {
            panic!("operation construction panic")
        });
        assert!(matches!(result, Err(RemoteError::Failed { .. })));
        assert_eq!(owner.run(|_| async { Ok(42) }).unwrap(), 42);
        owner.close().unwrap();
    }

    #[test]
    fn shutdown_drops_active_futures_before_closing_the_owned_context() {
        struct ThreadBound(thread::ThreadId);
        impl Drop for ThreadBound {
            fn drop(&mut self) {
                assert_eq!(self.0, thread::current().id());
            }
        }
        let owner = std::sync::Arc::new(
            Owner::start(
                "binding-cancel-test",
                || async { Ok(ThreadBound(thread::current().id())) },
                |context| async move { assert_eq!(Rc::strong_count(&context), 1) },
            )
            .unwrap(),
        );
        let (started, entered) = mpsc::sync_channel(1);
        let waiting = owner.clone();
        let caller = thread::spawn(move || {
            waiting.run(move |context| async move {
                started.send(()).unwrap();
                std::future::pending::<()>().await;
                drop(context);
                Ok(())
            })
        });
        entered.recv_timeout(Duration::from_secs(2)).unwrap();
        owner.close().unwrap();
        assert!(matches!(caller.join().unwrap(), Err(RemoteError::Closed)));
        owner.close().unwrap();
        assert!(matches!(
            owner.run(|_| async { Ok(()) }),
            Err(RemoteError::Closed)
        ));
    }
}
