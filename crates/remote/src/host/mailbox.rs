use super::*;

impl Mailbox {
    pub(super) fn send(&self, call: Call) -> std::result::Result<(), mpsc::TrySendError<Call>> {
        match self {
            Self::Standalone(owner) => owner.send(call),
            Self::Embedded {
                sender,
                wake,
                cancellation,
            } => {
                if cancellation.is_cancelled() {
                    return Err(mpsc::TrySendError::Disconnected(call));
                }
                sender.try_send(call)?;
                wake.wake();
                Ok(())
            }
        }
    }

    pub(super) fn wake(&self) {
        match self {
            Self::Standalone(owner) => owner.wake_handle().wake(),
            Self::Embedded { wake, .. } => wake.wake(),
        };
    }

    pub(super) fn stopped(&self) -> bool {
        matches!(self, Self::Embedded { cancellation, .. } if cancellation.is_cancelled())
    }

    pub(super) async fn cancelled(&self) {
        match self {
            Self::Standalone(_) => std::future::pending().await,
            Self::Embedded { cancellation, .. } => cancellation.cancelled().await,
        }
    }
}

impl Host {
    pub(crate) async fn call(
        &self,
        connection: Uuid,
        peer: EndpointId,
        access: Access,
        request: Request,
    ) -> Result<Response> {
        let visible_only = matches!(&request, Request::View { .. } | Request::ViewWatch { .. });
        if let Request::Watch { since } | Request::ViewWatch { since } = request {
            let mut expected = None;
            loop {
                match self
                    .ask(
                        connection,
                        peer,
                        access,
                        HostRequest::Remote(if visible_only {
                            Request::ViewWatch { since }
                        } else {
                            Request::Watch { since }
                        }),
                        expected,
                    )
                    .await?
                {
                    Reply::Response(response) => return Ok(response),
                    Reply::Pending(handle, mut changed) => {
                        expected = Some(handle);
                        // The owner subscribed before checking this session's cursor.
                        // Do not mark the version seen: output may precede this reply.
                        changed
                            .changed()
                            .await
                            .map_err(|error| Error::Disconnected(error.to_string()))?;
                    }
                    Reply::Artifact(..) => unreachable!("watch cannot start artifact work"),
                }
            }
        }
        match self
            .ask(connection, peer, access, HostRequest::Remote(request), None)
            .await?
        {
            Reply::Response(response) => Ok(response),
            Reply::Pending(..) => unreachable!("only watch can wait"),
            Reply::Artifact(handle, receive) => {
                let result = tokio::select! {
                    result = receive => result.map_err(|error| Error::Disconnected(error.to_string()))?,
                    () = self.owner.cancelled() => return Err(Error::Disconnected("host stopped".into())),
                };
                // Revoke in-flight results when the attachment changes or disconnects.
                self.ask(
                    connection,
                    peer,
                    access,
                    HostRequest::ValidateArtifact(handle),
                    None,
                )
                .await?;
                result
            }
        }
    }

    async fn ask(
        &self,
        connection: Uuid,
        peer: EndpointId,
        access: Access,
        request: HostRequest,
        expected: Option<Attachment>,
    ) -> Result<Reply> {
        let (reply, receive) = oneshot::channel();
        self.owner
            .send(Call {
                connection,
                peer,
                access,
                request,
                expected,
                reply,
            })
            .map_err(|error| match error {
                std::sync::mpsc::TrySendError::Full(_) => Error::Busy,
                std::sync::mpsc::TrySendError::Disconnected(_) => {
                    Error::Disconnected("host stopped".into())
                }
            })?;
        receive
            .await
            .map_err(|error| Error::Disconnected(error.to_string()))?
    }

    pub(crate) async fn disconnect(&self, connection: Uuid) {
        // Cleanup cannot be rejected by a full request mailbox.
        let (reply, receive) = oneshot::channel();
        {
            let mut controls = self.controls.lock().unwrap();
            if self.owner.stopped() {
                return;
            }
            controls.push(Disconnect { connection, reply });
        }
        self.owner.wake();
        let _ = receive.await;
    }
}
