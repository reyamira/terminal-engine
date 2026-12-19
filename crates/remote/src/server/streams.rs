use super::*;
use futures_util::{StreamExt, stream::FuturesUnordered};
use tokio::time::timeout;

impl ConnectionState<'_> {
    pub(super) async fn run(&self, conn: &Connection) -> Result<()> {
        let wire = timeout(
            self.service.config.handshake_timeout,
            network::accept_stream(conn),
        )
        .await
        .map_err(|_| Error::Busy)??;
        let commands = self.commands(wire);
        tokio::pin!(commands);
        let delivery = crate::images::Delivery::new(conn);
        let mut background = FuturesUnordered::new();
        loop {
            tokio::select! {
                result=&mut commands=>return result,
                Some(_)=background.next(), if !background.is_empty()=>{},
                stream=network::accept_stream(conn), if background.len()<self.service.config.auxiliary_streams+2=>{
                    background.push(self.auxiliary(stream?, &delivery));
                }
            }
        }
    }

    async fn commands(&self, mut wire: network::Wire) -> Result<()> {
        let mut first = Some(
            timeout(
                self.service.config.handshake_timeout,
                self.opening(&mut wire),
            )
            .await
            .map_err(|_| Error::Busy)??,
        );
        loop {
            let request = match first.take() {
                Some(request) => request,
                None => network::receive::<Request>(&mut wire).await?,
            };
            let result = match self.grant.authorize(&request) {
                Err(error) => Err(error),
                Ok(()) if request.is_independent() => {
                    Err(Error::Invalid("use a separate stream".into()))
                }
                Ok(()) => self.host_call(request).await,
            };
            reply(
                &mut wire,
                result,
                self.engine_errors(),
                self.remote_errors(),
                self.service.config.reply_timeout,
            )
            .await?;
        }
    }

    async fn auxiliary(
        &self,
        mut wire: network::Wire,
        delivery: &crate::images::Delivery<'_>,
    ) -> Result<()> {
        let opening = timeout(
            self.service.config.handshake_timeout,
            network::receive::<crate::images::Opening>(&mut wire),
        )
        .await
        .map_err(|_| Error::Busy)??;
        let request = match opening {
            crate::images::Opening::Images { session_images } => {
                return self.images(wire, session_images, delivery).await;
            }
            #[cfg(feature = "blobs")]
            crate::images::Opening::Blobs { artifact_blobs } => {
                let _permit = self
                    .auxiliary_requests
                    .try_acquire()
                    .map_err(|_| Error::Busy)?;
                return timeout(crate::blobs::DEADLINE, self.blobs(wire, artifact_blobs))
                    .await
                    .map_err(|_| Error::Busy)?;
            }
            crate::images::Opening::Command(request) => request,
        };
        let _permit = self
            .auxiliary_requests
            .try_acquire()
            .map_err(|_| Error::Busy)?;
        let result = match self.grant.authorize(&request) {
            Err(error) => Err(error),
            Ok(()) => match request {
                request if request.is_subscription() => tokio::select! {
                    _=network::receive::<Request>(&mut wire)=>return Ok(()),
                    response=self.host_call(request)=>response,
                },
                Request::Upload { .. } | Request::Download { .. } => match &self.service.files {
                    Some(files) => files.call(self.id, request).await,
                    None => Err(Error::Denied),
                },
                _ => Err(Error::Invalid("use the ordered command stream".into())),
            },
        };
        reply(
            &mut wire,
            result,
            self.engine_errors(),
            self.remote_errors(),
            self.service.config.reply_timeout,
        )
        .await
    }

    async fn images(
        &self,
        mut wire: network::Wire,
        plan: crate::images::Plan,
        delivery: &crate::images::Delivery<'_>,
    ) -> Result<()> {
        let _attachment = self.attachment.read().await;
        let _permit = match self.image_requests.try_acquire() {
            Ok(permit) => permit,
            Err(_) => {
                return reply(
                    &mut wire,
                    Err(Error::Busy),
                    self.engine_errors(),
                    self.remote_errors(),
                    self.service.config.reply_timeout,
                )
                .await;
            }
        };
        let result = async {
            plan.validate()?;
            if !self
                .image_enabled
                .load(std::sync::atomic::Ordering::Acquire)
                || (self.grant.session.is_some() && !self.grant.access.history)
            {
                return Err(Error::Denied);
            }
            self.grant.authorize(&Request::Sync {
                since: Some(plan.since),
            })?;
            #[cfg(feature = "device")]
            let batch = self.image_batch(plan.clone()).await?;
            #[cfg(not(feature = "device"))]
            let batch = self
                .service
                .host
                .images(self.id, self.peer, self.grant.access, plan.clone())
                .await?;
            if !self.grant.valid() {
                return Err(Error::Denied);
            }
            Ok(batch)
        }
        .await;
        let batch = match result {
            Ok(batch) => batch,
            Err(error) => {
                return reply(
                    &mut wire,
                    Err(error),
                    self.engine_errors(),
                    self.remote_errors(),
                    self.service.config.reply_timeout,
                )
                .await;
            }
        };
        reply(
            &mut wire,
            Ok(Response::Ok),
            self.engine_errors(),
            self.remote_errors(),
            self.service.config.reply_timeout,
        )
        .await?;
        timeout(
            self.service.config.reply_timeout,
            crate::images::send(&mut wire, batch, plan.known, delivery),
        )
        .await
        .map_err(|_| Error::Busy)?
    }

    #[cfg(feature = "blobs")]
    async fn blobs(&self, mut wire: network::Wire, transfer: crate::blobs::Transfer) -> Result<()> {
        // Freeze attachment identity, not the command stream or writer lease.
        // A concurrent Attach resumes when this bounded transfer ends.
        let _attachment = self.attachment.read().await;
        let prepare = || -> Result<_> {
            transfer.validate()?;
            self.grant.authorize(&Request::Artifact {
                id: transfer.id,
                offset: 0,
            })?;
            if !self.grant.access.history
                || self
                    .service
                    .active
                    .lock()
                    .unwrap()
                    .get(&self.id)
                    .and_then(|live| live.info.session)
                    != Some(transfer.session)
            {
                return Err(Error::Denied);
            }
            let permit = self.service.blobs.try_acquire().map_err(|_| Error::Busy)?;
            crate::blobs::reserve(&self.blob_bytes, transfer.bytes())?;
            Ok(permit)
        };
        let _permit = match prepare() {
            Ok(permit) => permit,
            Err(error) => {
                return reply(
                    &mut wire,
                    Err(error),
                    self.engine_errors(),
                    self.remote_errors(),
                    self.service.config.reply_timeout,
                )
                .await;
            }
        };
        reply(
            &mut wire,
            Ok(Response::Ok),
            self.engine_errors(),
            self.remote_errors(),
            self.service.config.reply_timeout,
        )
        .await?;
        crate::blobs::send(
            &mut wire,
            &transfer,
            |offset| async move {
                match self
                    .host_call(Request::Artifact {
                        id: transfer.id,
                        offset,
                    })
                    .await?
                {
                    Response::Artifact(range) => Ok(range),
                    _ => Err(Error::Invalid("expected artifact range".into())),
                }
            },
            || self.grant.valid(),
            self.service.config.handshake_timeout,
        )
        .await
    }

    fn engine_errors(&self) -> bool {
        self.engine_errors
            .load(std::sync::atomic::Ordering::Acquire)
    }

    fn remote_errors(&self) -> bool {
        self.remote_errors
            .load(std::sync::atomic::Ordering::Acquire)
    }
}

pub(crate) async fn reply(
    wire: &mut network::Wire,
    result: Result<Response>,
    engine_errors: bool,
    remote_errors: bool,
    reply_timeout: Duration,
) -> Result<()> {
    let value = match result {
        Ok(Response::EngineFailure(failure)) if !engine_errors => {
            Response::Failure(failure.message())
        }
        Ok(Response::RemoteFailure(failure)) if failure.is_uncertain() => {
            Response::Uncertain(failure.message())
        }
        Ok(Response::RemoteFailure(failure)) if !remote_errors => {
            Response::Failure(failure.into_error().to_string())
        }
        Ok(response) => response,
        Err(Error::Uncertain(message)) => Response::Uncertain(message),
        Err(Error::Engine(error)) if engine_errors => Response::EngineFailure(error.into()),
        Err(Error::Engine(error)) => Response::Failure(error.to_string()),
        Err(other) if remote_errors => Response::RemoteFailure(other.into()),
        Err(other) => Response::Failure(other.to_string()),
    };
    timeout(reply_timeout, network::send(wire, &value))
        .await
        .map_err(|_| Error::Busy)?
}
