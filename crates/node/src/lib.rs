//! Node-API local sessions reuse the binding owner; engine state never enters Node threads.
mod errors;
mod output;
mod policies;
mod records;

use errors::{binding, blocking};
use napi::bindgen_prelude::*;
use napi_derive::napi;
use policies::*;
use records::*;
use std::sync::{
    Arc, LazyLock,
    atomic::{AtomicBool, Ordering},
    mpsc,
};
use terminal_engine_bindings as engine;

// The JavaScript loader checks this before exposing session methods.
#[napi]
pub fn native_build_info() -> String {
    engine::native_build_info()
}

// Finalizers must not join PTY/owner threads on the JavaScript event loop.
fn cleanup() -> Result<&'static mpsc::Sender<Arc<engine::Session>>> {
    static CLEANUP: LazyLock<std::io::Result<mpsc::Sender<Arc<engine::Session>>>> =
        LazyLock::new(|| {
            let (sender, receiver) = mpsc::channel();
            std::thread::Builder::new()
                .name("node-terminal-cleanup".into())
                .spawn(move || {
                    for session in receiver {
                        drop(session);
                    }
                })?;
            Ok(sender)
        });
    CLEANUP
        .as_ref()
        .map_err(|error| Error::new(Status::GenericFailure, format!("IO: {error}")))
}

#[napi]
pub struct LocalSession {
    inner: Option<Arc<engine::Session>>,
    output: Arc<output::Output>,
    cleanup: mpsc::Sender<Arc<engine::Session>>,
}

impl LocalSession {
    fn session(&self) -> Arc<engine::Session> {
        self.inner.as_ref().unwrap().clone()
    }
}

impl Drop for LocalSession {
    fn drop(&mut self) {
        if let Some(session) = self.inner.take() {
            let _ = self.cleanup.send(session);
        }
    }
}

#[napi]
impl LocalSession {
    #[napi(factory)]
    pub async fn spawn(options: SpawnOptions) -> Result<Self> {
        blocking(move || {
            let cleanup = cleanup()?.clone();
            let output = output::Output::new(options.output_limit);
            let listener = (options.output_limit != 0).then(|| {
                Box::new(output::Listener(output.clone())) as Box<dyn engine::EventListener>
            });
            let inner = engine::Session::spawn_with_options(
                engine::SpawnOptions {
                    program: options.program,
                    arguments: options.arguments,
                    columns: options.columns,
                    rows: options.rows,
                    working_directory: options.working_directory,
                    environment: options.environment.unwrap_or_default(),
                    inherit_environment: options.inherit_environment,
                    terminal: options.terminal.map(TerminalSettings::native).transpose()?,
                    retention: options.retention.map(RetentionSettings::native).transpose()?,
                    owner: options.owner.map(OwnerSettings::native).transpose()?,
                    pending_operation_limit: records::counter(
                        options.pending_operation_limit,
                        "pendingOperationLimit",
                    )?,
                },
                listener,
            )
            .map_err(binding)?;
            Ok(Self {
                inner: Some(inner),
                output,
                cleanup,
            })
        })
        .await
    }

    #[napi]
    pub fn send(
        &self,
        env: Env,
        bytes: Buffer,
        guard: Option<RevisionGuard>,
    ) -> Result<AsyncBlock<InputReceipt>> {
        let session = self.session();
        // Own the bytes before returning to JS, which can immediately mutate its Buffer.
        let bytes = bytes.to_vec();
        let guard = guard.map(RevisionGuard::native).transpose()?;
        AsyncBlockBuilder::new(async move {
            blocking(move || {
                session
                    .send(bytes, guard)
                    .map(|inner| InputReceipt { inner })
                    .map_err(binding)
            })
            .await
        })
        .build(&env)
    }

    #[napi]
    pub async fn key(
        &self,
        text: String,
        enter: bool,
        guard: Option<RevisionGuard>,
    ) -> Result<InputReceipt> {
        let session = self.session();
        let guard = guard.map(RevisionGuard::native).transpose()?;
        blocking(move || {
            session
                .key(
                    engine::KeyInput {
                        action: engine::KeyAction::Press,
                        physical_key: if enter {
                            engine::PhysicalKey::Enter
                        } else {
                            engine::PhysicalKey::Unidentified
                        },
                        modifiers: 0,
                        consumed_modifiers: 0,
                        unshifted_codepoint: None,
                        text,
                        composing: false,
                    },
                    guard,
                )
                .map(|inner| InputReceipt { inner })
                .map_err(binding)
        })
        .await
    }

    #[napi]
    pub fn paste(
        &self,
        env: Env,
        bytes: Buffer,
        guard: Option<RevisionGuard>,
    ) -> Result<AsyncBlock<()>> {
        let session = self.session();
        let bytes = bytes.to_vec();
        let guard = guard.map(RevisionGuard::native).transpose()?;
        AsyncBlockBuilder::new(async move {
            blocking(move || session.paste(bytes, guard).map_err(binding)).await
        })
        .build(&env)
    }

    #[napi]
    pub async fn input_delivery(&self, receipt: &InputReceipt) -> Result<InputDelivery> {
        let session = self.session();
        let receipt = receipt.inner.clone();
        blocking(move || {
            session
                .input_delivery(receipt)
                .map(Into::into)
                .map_err(binding)
        })
        .await
    }

    #[napi]
    pub async fn effective_configuration(&self) -> Result<EffectiveConfiguration> {
        let session = self.session();
        blocking(move || {
            session
                .effective_configuration()
                .map(Into::into)
                .map_err(binding)
        })
        .await
    }

    #[napi]
    pub fn submit_host_reply(&self, env: Env, bytes: Buffer) -> Result<AsyncBlock<()>> {
        let session = self.session();
        let bytes = bytes.to_vec();
        AsyncBlockBuilder::new(async move {
            blocking(move || session.submit_host_reply(bytes).map_err(binding)).await
        })
        .build(&env)
    }

    #[napi]
    pub async fn observe(&self) -> Result<Observation> {
        let session = self.session();
        blocking(move || session.observe().map(Into::into).map_err(binding)).await
    }

    #[napi]
    pub async fn read(&self, scope: String, format: String) -> Result<String> {
        let session = self.session();
        blocking(move || session.read(scope, format).map_err(binding)).await
    }

    #[napi]
    pub async fn resize(&self, columns: u32, rows: u32) -> Result<()> {
        let session = self.session();
        blocking(move || session.resize(columns, rows).map_err(binding)).await
    }

    #[napi]
    pub async fn begin_wait(&self, json: String, timeout_ms: u32) -> Result<WaitOperation> {
        let session = self.session();
        blocking(move || {
            let condition = engine::Condition::from_json(json).map_err(binding)?;
            let inner = session.wait(condition, timeout_ms).map_err(binding)?;
            Ok(WaitOperation {
                inner,
                consumed: AtomicBool::new(false),
            })
        })
        .await
    }

    #[napi]
    pub async fn take_events(&self) -> Result<Vec<output::OutputEvent>> {
        let output = self.output.clone();
        blocking(move || output.take()).await
    }

    #[napi]
    pub async fn shutdown(&self) -> Result<()> {
        let session = self.session();
        blocking(move || session.shutdown().map_err(binding)).await
    }
}

#[napi]
pub struct WaitOperation {
    inner: Arc<engine::WaitOperation>,
    consumed: AtomicBool,
}

#[napi]
impl WaitOperation {
    #[napi]
    pub fn cancel(&self) {
        self.inner.cancel();
    }

    #[napi]
    pub async fn result(&self) -> Result<Observation> {
        if self.consumed.swap(true, Ordering::AcqRel) {
            return Err(binding(engine::BindingError::AlreadyCompleted));
        }
        let operation = self.inner.clone();
        blocking(move || operation.result().map(Into::into).map_err(binding)).await
    }
}

impl Drop for WaitOperation {
    fn drop(&mut self) {
        self.inner.cancel();
    }
}
