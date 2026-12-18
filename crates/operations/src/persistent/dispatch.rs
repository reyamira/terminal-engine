use super::{
    Result,
    contract::{self, SocketAsync, SocketContract},
    failure,
    state::{Attached, State, attachment_error, release},
};
use crate::projection::{ProjectedCall, verify_pin};
use crate::{
    Client,
    contract::{self as terminal, Failure, TerminalRequest},
};
use opcon::JsonValue;
use serde_json::{Value, json};
use terminal_engine::SessionId;
use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;

pub(super) struct Host {
    pub(super) client: Client,
    pub(super) state: Mutex<State>,
    pub(super) config: super::PersistentServiceConfig,
}
struct ConnectionHandler<'a> {
    host: &'a Host,
    attached: &'a mut Option<Attached>,
    cancellation: CancellationToken,
}

impl Host {
    pub(super) async fn dispatch(
        &self,
        attached: &mut Option<Attached>,
        frame: Vec<u8>,
        cancellation: CancellationToken,
    ) -> Result<Value> {
        let call = serde_json::from_slice::<ProjectedCall>(&frame)
            .map_err(|error| failure("invalid_input", error))?;
        drop(frame);
        verify_pin(
            SocketContract::registry(),
            contract::surface(),
            call.contract.as_ref(),
        )?;
        let request = SocketContract::prepare(contract::surface(), &call.tool, call.arguments)
            .map_err(|error| {
                // Preserve socket error categories without copying operation definitions.
                let mut error = Failure::from(error);
                if error.code == "invalid_arguments" {
                    error.code = "invalid_input".into();
                } else if error.code == "unknown_operation" {
                    error.code = "invalid_tool".into();
                }
                error
            })?;
        let mut connection = ConnectionHandler {
            host: self,
            attached,
            cancellation,
        };
        SocketContract::into_result(SocketContract::dispatch_async(&mut connection, request).await)
            .map(Into::into)
    }

    pub(super) async fn disconnect(&self, attached: &mut Option<Attached>) {
        release(&mut *self.state.lock().await, attached);
    }
}

impl ConnectionHandler<'_> {
    async fn terminal(&mut self, mut request: TerminalRequest) -> Result<JsonValue> {
        let mut state = self.host.state.lock().await;
        if matches!(request, TerminalRequest::Spawn { .. }) {
            // Finish admitted mutations even after disconnect; never lose a spawned child.
            let snapshot = self
                .host
                .client
                .dispatch(request, CancellationToken::new())
                .await?;
            let id: SessionId = serde_json::from_value(snapshot["session"]["id"].clone())
                .expect("engine session UUID");
            release(&mut state, self.attached);
            state.attachments.insert(id, snapshot.clone());
            let handle = state.attachments.attach(id).map_err(attachment_error)?;
            *self.attached = Some(Attached {
                handle,
                writer: None,
            });
            return Ok(snapshot.into());
        }
        if matches!(request, TerminalRequest::Delivery { .. })
            || matches!(&request, TerminalRequest::EffectiveConfig { request } if request.session_id.is_none())
        {
            return self
                .host
                .client
                .dispatch(request, self.cancellation.clone())
                .await
                .map(Into::into);
        }
        let current = self
            .attached
            .as_ref()
            .ok_or_else(|| failure("not_attached", "Spawn or attach a session first."))?;
        let id = state
            .attachments
            .validate(&current.handle)
            .map_err(attachment_error)?;
        let writer_required = matches!(
            request,
            TerminalRequest::Send { .. }
                | TerminalRequest::Interact { .. }
                | TerminalRequest::Resize { .. }
                | TerminalRequest::Terminate { .. }
                | TerminalRequest::DocumentStart { .. }
                | TerminalRequest::SubmitReply { .. }
                | TerminalRequest::DocumentStop { .. }
                | TerminalRequest::DocumentClear { .. }
        ) || matches!(&request, TerminalRequest::Workflow { request } if request.has_input());
        let session = match &mut request {
            TerminalRequest::Observe { request } => Some(&mut request.session_id),
            TerminalRequest::Capture { request } => Some(&mut request.session_id),
            TerminalRequest::Send { request } => Some(&mut request.session_id),
            TerminalRequest::Wait { request } => Some(&mut request.session_id),
            TerminalRequest::Interact { request } => Some(&mut request.session_id),
            TerminalRequest::Resize { request } => Some(&mut request.session_id),
            TerminalRequest::SubmitReply { request } => Some(&mut request.session_id),
            TerminalRequest::EffectiveConfig { request } => request.session_id.as_mut(),
            TerminalRequest::Diagnostics { request } => Some(&mut request.session_id),
            TerminalRequest::Terminate { request } => Some(&mut request.session_id),
            TerminalRequest::DocumentStart { request } => Some(&mut request.session_id),
            TerminalRequest::DocumentStop { request } => Some(&mut request.session_id),
            TerminalRequest::DocumentClear { request } => Some(&mut request.session_id),
            TerminalRequest::DocumentHistory { request } => Some(&mut request.session_id),
            TerminalRequest::DocumentSearch { request } => Some(&mut request.session_id),
            TerminalRequest::DocumentPage { request } => Some(&mut request.session_id),
            TerminalRequest::DocumentOutput { request } => Some(&mut request.session_id),
            TerminalRequest::DocumentExport { request } => Some(&mut request.session_id),
            TerminalRequest::Workflow { request } => {
                if request.steps.iter().any(|step| step.session != id) {
                    return Err(failure(
                        "not_attached",
                        "Every workflow step must target this connection's attached session.",
                    ));
                }
                None
            }
            TerminalRequest::Spawn { .. } | TerminalRequest::Delivery { .. } => unreachable!(),
        };
        let session_id = id.to_string();
        if let Some(session) = session {
            if session.as_str() != "latest" && session.as_str() != session_id {
                return Err(failure(
                    "not_attached",
                    "The requested session is not attached to this connection.",
                ));
            }
            *session = session_id;
        }
        if writer_required {
            let lease = current.writer.as_ref().ok_or_else(|| {
                failure(
                    "input_required",
                    "Claim input before changing the attached session or document capture.",
                )
            })?;
            state
                .attachments
                .validate_writer(lease)
                .map_err(attachment_error)?;
        }
        if matches!(
            request,
            TerminalRequest::Wait { .. }
                | TerminalRequest::Interact { .. }
                | TerminalRequest::Capture { .. }
                | TerminalRequest::Workflow { .. }
        ) {
            // Pending work cannot block observer access or disconnect cancellation.
            drop(state);
            return self
                .host
                .client
                .dispatch(request, self.cancellation.clone())
                .await
                .map(Into::into);
        }
        let terminate = matches!(request, TerminalRequest::Terminate { .. });
        let publish = matches!(
            request,
            TerminalRequest::Observe { .. } | TerminalRequest::Resize { .. }
        );
        let result = self
            .host
            .client
            .dispatch(request, CancellationToken::new())
            .await?;
        if terminate {
            state.attachments.remove(id);
            *self.attached = None;
        } else if publish {
            state.publish(id, &result)?;
        }
        Ok(result.into())
    }
}

macro_rules! forward_terminal {
    ($method:ident, $type:ty, $variant:ident => $result:ty) => {
        async fn $method(&mut self, request: $type) -> Result<contract::Payload<$result>> {
            self.terminal(TerminalRequest::$variant { request })
                .await
                .map(Into::into)
        }
    };
}

impl SocketAsync for ConnectionHandler<'_> {
    async fn manifest(&mut self, _: contract::Empty) -> Result<JsonValue> {
        serde_json::to_value(SocketContract::manifest(contract::surface()))
            .map(Into::into)
            .map_err(|error| failure("encode_error", error))
    }

    async fn effective_config(
        &mut self,
        request: terminal::ConfigurationRequest,
    ) -> Result<contract::Payload<contract::EffectiveConfiguration>> {
        let mut result: Value = self
            .terminal(TerminalRequest::EffectiveConfig { request })
            .await?
            .into();
        result
            .as_object_mut()
            .expect("effective terminal configuration object")
            .insert(
                "persistent_service".into(),
                serde_json::to_value(self.host.config).expect("persistent service configuration"),
            );
        Ok(JsonValue::from(result).into())
    }

    async fn list(&mut self, _: contract::Empty) -> Result<JsonValue> {
        let state = self.host.state.lock().await;
        let sessions: Vec<_> = state.attachments.sessions().map(|id| {
            let writer = state.attachments.writer(id);
            let input_owner = self.attached.as_ref().and_then(|attached| attached.writer)
                .is_some_and(|lease| Some(lease) == writer);
            json!({"session":{"id":id},"input_owned":writer.is_some(),"input_owner":input_owner})
        }).collect();
        Ok(json!({"sessions":sessions}).into())
    }

    async fn attach(&mut self, request: contract::Attach) -> Result<JsonValue> {
        let id: SessionId = serde_json::from_value(Value::String(request.session))
            .map_err(|_| failure("invalid_input", "Attach requires a session UUID."))?;
        let mut state = self.host.state.lock().await;
        if state.attachments.state(id).is_none() {
            return Err(failure(
                "missing_session",
                "Attach requires an existing session UUID from spawn or list.",
            ));
        }
        let snapshot = self
            .host
            .client
            .dispatch(
                TerminalRequest::Observe {
                    request: terminal::Observe {
                        session_id: id.to_string(),
                    },
                },
                CancellationToken::new(),
            )
            .await?;
        state.publish(id, &snapshot)?;
        if self
            .attached
            .as_ref()
            .is_none_or(|attached| attached.handle.session_id() != id)
        {
            release(&mut state, self.attached);
            let handle = state.attachments.attach(id).map_err(attachment_error)?;
            *self.attached = Some(Attached {
                handle,
                writer: None,
            });
        }
        Ok(snapshot.into())
    }

    async fn detach(&mut self, _: contract::Empty) -> Result<JsonValue> {
        let mut state = self.host.state.lock().await;
        let id = self
            .attached
            .as_ref()
            .map(|attached| attached.handle.session_id());
        release(&mut state, self.attached);
        Ok(json!({"session_id":id}).into())
    }

    async fn claim(&mut self, _: contract::Empty) -> Result<JsonValue> {
        let mut state = self.host.state.lock().await;
        let attached = self
            .attached
            .as_mut()
            .ok_or_else(|| failure("not_attached", "Attach a session before claiming input."))?;
        attached.writer = Some(
            state
                .attachments
                .claim_writer(&attached.handle)
                .map_err(attachment_error)?,
        );
        Ok(json!({"session_id":attached.handle.session_id(),"input_owner":true}).into())
    }

    async fn release(&mut self, _: contract::Empty) -> Result<JsonValue> {
        let mut state = self.host.state.lock().await;
        let attached = self
            .attached
            .as_mut()
            .ok_or_else(|| failure("not_attached", "Attach a session before releasing input."))?;
        if let Some(writer) = attached.writer.take() {
            state
                .attachments
                .release_writer(&writer)
                .map_err(attachment_error)?;
        } else if state
            .attachments
            .writer(attached.handle.session_id())
            .is_some()
        {
            return Err(failure(
                "input_owned",
                "Another connection owns input for this session.",
            ));
        }
        Ok(json!({"session_id":attached.handle.session_id(),"input_owner":false}).into())
    }

    async fn sync(&mut self, request: contract::Sync) -> Result<JsonValue> {
        let cursor = request.cursor;
        let mut state = self.host.state.lock().await;
        let attached = self
            .attached
            .as_ref()
            .ok_or_else(|| failure("not_attached", "Spawn or attach a session first."))?;
        let id = state
            .attachments
            .validate(&attached.handle)
            .map_err(attachment_error)?;
        let snapshot = self
            .host
            .client
            .dispatch(
                TerminalRequest::Observe {
                    request: terminal::Observe {
                        session_id: id.to_string(),
                    },
                },
                self.cancellation.clone(),
            )
            .await?;
        state.publish(id, &snapshot)?;
        state.sync(&attached.handle, cursor).map(Into::into)
    }

    forward_terminal!(spawn, terminal::Spawn, Spawn => terminal::Snapshot);
    forward_terminal!(observe, terminal::Observe, Observe => terminal::Snapshot);
    forward_terminal!(diagnostics, terminal::Observe, Diagnostics => terminal_engine::SessionDiagnostics);
    forward_terminal!(capture, crate::capture::CaptureRequest, Capture => crate::capture::Captured);
    forward_terminal!(send, terminal::Send, Send => terminal::Sent);
    forward_terminal!(delivery, terminal::Delivery, Delivery => terminal_engine::InputDelivery);
    forward_terminal!(wait, terminal::Wait, Wait => terminal::Snapshot);
    forward_terminal!(interact, terminal::Interact, Interact => terminal::Interaction);
    forward_terminal!(workflow, crate::workflow::Request, Workflow => crate::workflow::WorkflowOutput);
    forward_terminal!(resize, terminal::Resize, Resize => terminal::Snapshot);
    forward_terminal!(terminate, terminal::Terminate, Terminate => terminal::Terminated);
    forward_terminal!(submit_reply, terminal::SubmitReply, SubmitReply => terminal::ReplySubmitted);
    forward_terminal!(document_start, crate::document::Start, DocumentStart => crate::document::CaptureState);
    forward_terminal!(document_stop, terminal::Observe, DocumentStop => crate::document::CaptureState);
    forward_terminal!(document_clear, terminal::Observe, DocumentClear => crate::document::Cleared);
    forward_terminal!(document_history, crate::document::History, DocumentHistory => crate::document::HistoryResult);
    forward_terminal!(document_search, crate::document::Search, DocumentSearch => crate::document::SearchResult);
    forward_terminal!(document_page, crate::document::PageRequest, DocumentPage => crate::document::PageResult);
    forward_terminal!(document_output, crate::document::OutputRequest, DocumentOutput => crate::document::OutputResult);
    forward_terminal!(document_export, crate::document::ExportRequest, DocumentExport => crate::document::ExportResult);
}
