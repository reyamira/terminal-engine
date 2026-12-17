//! Ordered commands, independent streams, and delivery evidence.

use std::sync::Arc;

use iroh::endpoint::Connection;

use super::{
    Client, CommandEvidence, DeliveryEvidence, DeliveryState, REQUEST_TIMEOUT, WriterEvidence,
    deadline, disconnected,
};
use crate::{Error, Request, Response, Result, SessionId, network};

// An exchange can be cancelled after any byte was sent. Closing its connection
// prevents the next command from consuming the cancelled command's response.
pub(super) struct Exchange {
    connection: Connection,
    armed: bool,
    evidence: Option<Arc<std::sync::Mutex<CommandEvidence>>>,
}
impl Exchange {
    pub(super) fn new(connection: &Connection) -> Self {
        Self {
            connection: connection.clone(),
            armed: true,
            evidence: None,
        }
    }
    pub(super) fn complete(&mut self) {
        self.armed = false;
    }
    fn command(
        connection: &Connection,
        evidence: &Arc<std::sync::Mutex<CommandEvidence>>,
        request: &Request,
    ) -> Self {
        if let Request::Input { id, .. } | Request::Key { id, .. } = request {
            evidence.lock().unwrap().input = Some(DeliveryEvidence {
                id: *id,
                state: DeliveryState::Pending,
            });
        }
        Self {
            connection: connection.clone(),
            armed: true,
            evidence: Some(evidence.clone()),
        }
    }
}
impl Drop for Exchange {
    fn drop(&mut self) {
        if self.armed {
            if let Some(evidence) = &self.evidence {
                let mut evidence = evidence.lock().unwrap();
                evidence.writer = WriterEvidence::Uncertain;
                if let Some(input) = &mut evidence.input {
                    if input.state == DeliveryState::Pending {
                        input.state = DeliveryState::Uncertain;
                    }
                }
            }
            self.connection
                .close(1u32.into(), b"cancelled or failed exchange");
        }
    }
}

impl Client {
    /// Calls are never replayed unless they are read-only requests.
    /// A transport failure after a mutation starts returns `Error::Uncertain`.
    pub async fn call(&self, request: Request) -> Result<Response> {
        let safe = safe_read(&request);
        for attempt in 0..2 {
            let result = if independent(&request) {
                self.independent(&request).await
            } else {
                self.ordered(&request).await
            };
            match result {
                Err(error) if safe && transport_error(&error) && attempt == 0 => {
                    self.reconnect_inner(false).await?;
                }
                other => return other,
            }
        }
        unreachable!("the second attempt returns")
    }

    async fn ordered(&self, request: &Request) -> Result<Response> {
        let mut state = self.lock().await?;
        let session = if matches!(request, Request::Attach { .. }) {
            None
        } else {
            state.attachment
        };
        let expected = crate::validation::Expected::new(session, request)?;
        let live = state.live.as_mut().ok_or_else(disconnected)?;
        if live.connection.close_reason().is_some() {
            return Err(disconnected());
        }
        live.protocol.preflight(request)?;
        let mut exchange = Exchange::command(&live.connection, &self.inner.evidence, request);
        let result = self
            .until_closed(deadline(
                async {
                    network::send(&mut live.wire, request).await?;
                    network::receive::<Response>(&mut live.wire).await
                },
                REQUEST_TIMEOUT,
            ))
            .await;
        match result {
            Ok(response) => {
                if matches!(response, Response::Failure(_) | Response::Uncertain(_)) {
                    exchange.complete();
                    self.record_response(state.attachment, request, &response);
                    return response_result(response);
                }
                let response = expected
                    .validate(session, response)
                    .map_err(|error| invalid_response(request, error))?;
                exchange.complete();
                self.record_response(state.attachment, request, &response);
                if let Response::Attached(session) = &response {
                    state.attachment = Some(*session);
                }
                response_result(response)
            }
            Err(error) => Err(exchange_error(request, error)),
        }
    }

    async fn independent(&self, request: &Request) -> Result<Response> {
        let connection = self.connection().await?;
        self.preflight(request).await?;
        self.exchange_on(&connection, request).await
    }

    pub(crate) async fn file_call(
        &self,
        connection: &Connection,
        request: Request,
    ) -> Result<Response> {
        self.preflight(&request).await?;
        self.exchange_on(connection, &request).await
    }

    async fn exchange_on(&self, connection: &Connection, request: &Request) -> Result<Response> {
        let session = self.lock().await?.attachment;
        let expected = crate::validation::Expected::new(session, request)?;
        // Read-only streams are independent. Cancelling a watch must not
        // tear down the command stream or release its writer lease.
        let mut exchange =
            matches!(request, Request::Upload { .. }).then(|| Exchange::new(connection));
        let work = async {
            // Opening and sending a Watch still have deadlines; waiting for an
            // update does not. Idle readers must not generate reconnect traffic.
            let mut wire = deadline(
                async {
                    let mut wire = network::open(&connection).await?;
                    network::send(&mut wire, request).await?;
                    Ok(wire)
                },
                REQUEST_TIMEOUT,
            )
            .await?;
            if matches!(
                request,
                Request::Watch { .. } | Request::ViewWatch { .. } | Request::SemanticWatch { .. }
            ) {
                network::receive::<Response>(&mut wire).await
            } else {
                deadline(network::receive::<Response>(&mut wire), REQUEST_TIMEOUT).await
            }
        };
        match self.until_closed(work).await {
            Ok(response) => {
                if matches!(response, Response::Failure(_) | Response::Uncertain(_)) {
                    if let Some(guard) = &mut exchange {
                        guard.complete();
                    }
                    return response_result(response);
                }
                let response = expected
                    .validate(session, response)
                    .map_err(|error| invalid_response(request, error))?;
                if let Some(guard) = &mut exchange {
                    guard.complete();
                }
                Ok(response)
            }
            Err(error) => Err(exchange_error(request, error)),
        }
    }

    fn record_response(
        &self,
        attachment: Option<SessionId>,
        request: &Request,
        response: &Response,
    ) {
        let mut evidence = self.inner.evidence.lock().unwrap();
        match response {
            Response::Attached(session) => {
                evidence.attached = true;
                if attachment != Some(*session) {
                    evidence.writer = WriterEvidence::Unclaimed;
                }
            }
            Response::Ok if matches!(request, Request::Claim) => {
                evidence.writer = WriterEvidence::Claimed
            }
            Response::Ok if matches!(request, Request::Release) => {
                evidence.writer = WriterEvidence::Unclaimed
            }
            Response::Uncertain(_) => evidence.writer = WriterEvidence::Uncertain,
            _ => {}
        }
        if matches!(request, Request::Input { .. } | Request::Key { .. }) {
            if let Some(input) = &mut evidence.input {
                input.state = match response {
                    Response::Input(crate::InputStatus::Accepted { .. }) => DeliveryState::Accepted,
                    Response::Failure(_) => DeliveryState::Rejected,
                    _ => DeliveryState::Uncertain,
                };
            }
        }
        if let Request::Receipt { id } = request
            && let Response::Input(crate::InputStatus::Accepted { .. }) = response
            && let Some(input) = &mut evidence.input
            && input.id == *id
        {
            input.state = DeliveryState::Accepted;
        }
    }
}

fn independent(request: &Request) -> bool {
    matches!(
        request,
        Request::Watch { .. }
            | Request::ViewWatch { .. }
            | Request::SemanticWatch { .. }
            | Request::Download { .. }
            | Request::Upload { .. }
    )
}
fn safe_read(request: &Request) -> bool {
    matches!(
        request,
        Request::List
            | Request::Sync { .. }
            | Request::Watch { .. }
            | Request::View { .. }
            | Request::ViewWatch { .. }
            | Request::Receipt { .. }
            | Request::History { .. }
            | Request::Semantic
            | Request::SemanticWatch { .. }
            | Request::Checkpoint
            | Request::Download { .. }
            | Request::Artifact { .. }
    )
}
pub(super) fn transport_error(error: &Error) -> bool {
    matches!(error, Error::Disconnected(_) | Error::Io(_))
}
fn exchange_error(request: &Request, error: Error) -> Error {
    if !safe_read(request) && transport_error(&error) {
        Error::Uncertain(error.to_string())
    } else {
        error
    }
}
pub(super) fn response_result(response: Response) -> Result<Response> {
    match response {
        Response::Failure(message) => Err(Error::Remote(message)),
        Response::Uncertain(message) => Err(Error::Uncertain(message)),
        other => Ok(other),
    }
}

fn invalid_response(request: &Request, error: Error) -> Error {
    if safe_read(request) {
        error
    } else {
        Error::Uncertain(error.to_string())
    }
}
