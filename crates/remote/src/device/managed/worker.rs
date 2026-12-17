use std::{any::Any, panic::AssertUnwindSafe, path::PathBuf, sync::Arc};

use futures_util::FutureExt;

use super::{Config, Device, Host, ManagedStatus, Signals};

pub(super) fn run(
    dir: PathBuf,
    config: Config,
    host: Host,
    signals: Arc<Signals>,
    mut owner_done: tokio::sync::oneshot::Receiver<()>,
) {
    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            signals.record_error(error.to_string());
            signals.publish(ManagedStatus::Stopping {
                error: signals.error(),
            });
            // No executor exists in this branch. Blocking only this dedicated
            // thread still preserves owner-first cleanup after runtime failure.
            let _ = owner_done.blocking_recv();
            drop(host);
            signals.publish(ManagedStatus::Stopped {
                error: signals.error(),
            });
            return;
        }
    };
    runtime.block_on(async {
        // Keep even cancelled startup alive until the owner has released its state.
        // In particular, do not drop the last Host while the owner is still serving.
        let mut startup = std::pin::pin!(Device::start_with_host(&dir, config, host));
        let started = AssertUnwindSafe(async {
            tokio::select! {
                biased;
                _ = signals.stop.cancelled() => None,
                result = &mut startup => Some(result),
            }
        })
        .catch_unwind()
        .await;
        let mut device = match started {
            Ok(Some(Ok(device))) => Some(device),
            Ok(Some(Err(error))) => {
                signals.record_error(error.to_string());
                None
            }
            Ok(None) => None,
            Err(panic) => {
                signals.record_error(panic_message(panic));
                None
            }
        };
        if let Some(device) = device.as_ref() {
            signals.publish(ManagedStatus::Running {
                id: device.id(),
                local_addr: device.local_addr().clone(),
            });
            tokio::select! {
                biased;
                _ = signals.stop.cancelled() => {},
                _ = device.stopped() => {
                    signals.record_error("device service stopped unexpectedly".into());
                },
            }
        }
        signals.stop_owner(&mut owner_done).await;
        if let Some(device) = device.take() {
            match AssertUnwindSafe(device.shutdown()).catch_unwind().await {
                Ok(Ok(())) => {}
                Ok(Err(error)) => signals.record_error(error.to_string()),
                Err(panic) => signals.record_error(panic_message(panic)),
            }
        }
    });
    // Runtime teardown runs on this OS thread, never on the caller's executor.
    drop(runtime);
    signals.publish(ManagedStatus::Stopped {
        error: signals.error(),
    });
}

fn panic_message(panic: Box<dyn Any + Send>) -> String {
    let message = panic
        .downcast_ref::<&str>()
        .copied()
        .or_else(|| panic.downcast_ref::<String>().map(String::as_str))
        .unwrap_or("unknown panic");
    format!("managed device runtime panicked: {message}")
}
