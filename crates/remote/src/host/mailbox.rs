use super::*;

impl Mailbox {
    pub(super) fn send(&self, call: Call) -> std::result::Result<(), mpsc::TrySendError<Call>> {
        match self {
            Self::Standalone(owner) => owner.send(call),
            Self::Embedded {
                sender,
                wake,
                cancellation,
                ..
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
    #[cfg(feature = "device")]
    pub(crate) fn owns_processes(&self) -> bool {
        matches!(&self.owner, Mailbox::Standalone(_))
    }

    /// Owner-only revocation. Connected observers remain attached.
    /// A peer's grant still determines whether it may make a new explicit claim.
    pub async fn revoke_control(&self, session: SessionId) -> Result<()> {
        self.ask(
            Uuid::nil(),
            crate::SecretKey::from_bytes(&[0; 32]).public(),
            Access::ALL,
            HostRequest::RevokeControl(session),
            None,
        )
        .await?;
        Ok(())
    }
    /// Inspect the current authoritative writer connection without claiming input.
    /// Correlate this UUID with `Server::active()`. Unknown sessions return an error.
    pub async fn writer(&self, session: SessionId) -> Result<Option<Uuid>> {
        // This internal request has no peer authority and cannot arrive on the wire.
        match self
            .ask(
                Uuid::nil(),
                crate::SecretKey::from_bytes(&[0; 32]).public(),
                Access::READ_ONLY,
                HostRequest::Writer(session),
                None,
            )
            .await?
        {
            Reply::Writer(connection) => Ok(connection),
            _ => unreachable!("writer inspection returns a connection identity"),
        }
    }

    pub(crate) async fn call(
        &self,
        connection: Uuid,
        peer: EndpointId,
        access: Access,
        request: Request,
    ) -> Result<Response> {
        if request.is_subscription() {
            let mut expected = None;
            loop {
                match self
                    .ask(
                        connection,
                        peer,
                        access,
                        HostRequest::Remote(request.clone()),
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
                    Reply::Writer(..) => unreachable!("remote request cannot inspect writers"),
                    Reply::Images(..) => unreachable!("watch cannot request image resources"),
                }
            }
        }
        match self
            .ask(connection, peer, access, HostRequest::Remote(request), None)
            .await?
        {
            Reply::Response(response) => Ok(response),
            Reply::Pending(..) => unreachable!("only watch can wait"),
            Reply::Writer(..) => unreachable!("remote request cannot inspect writers"),
            Reply::Images(..) => unreachable!("remote request cannot request image resources"),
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

    pub(crate) async fn images(
        &self,
        connection: Uuid,
        peer: EndpointId,
        access: Access,
        plan: crate::images::Plan,
    ) -> Result<crate::images::Batch> {
        match self
            .ask(connection, peer, access, HostRequest::Images(plan), None)
            .await?
        {
            Reply::Images(batch) => Ok(batch),
            _ => unreachable!("image request returns image resources"),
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
        let _ = self.queue_disconnect(connection).await;
    }

    pub(crate) fn queue_disconnect(&self, connection: Uuid) -> oneshot::Receiver<()> {
        // Cleanup cannot be rejected by a full request mailbox.
        let (reply, receive) = oneshot::channel();
        {
            let mut controls = self.controls.lock().unwrap();
            if self.owner.stopped() {
                return receive;
            }
            controls.push(Disconnect { connection, reply });
        }
        self.owner.wake();
        receive
    }
}
