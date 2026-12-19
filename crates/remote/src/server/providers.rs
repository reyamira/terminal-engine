//! Reverse streams on the authenticated local registration. A remote connection
//! has at most one writer and one attachment, even when switching providers.
use super::*;
use crate::device::{self, provider::Open};
use tokio::{sync::Mutex as AsyncMutex, time::timeout};

#[cfg(test)]
mod tests;

pub(crate) struct Provider {
    conn: Connection,
    grant: device::Grant,
    sessions: Vec<SessionId>,
    end: CancellationToken,
}

impl Provider {
    fn valid(&self) -> bool {
        !self.end.is_cancelled() && self.conn.close_reason().is_none() && self.grant.valid()
    }
}

impl Server {
    #[cfg(feature = "directory")]
    pub(crate) fn published(&self) -> watch::Receiver<()> {
        self.service.published.subscribe()
    }

    #[cfg(feature = "directory")]
    pub(crate) fn publication_expiry(&self, visible: &[SessionId]) -> Option<u64> {
        self.service
            .providers
            .lock()
            .unwrap()
            .values()
            .filter(|p| {
                p.sessions
                    .iter()
                    .any(|id| visible.binary_search(id).is_ok())
            })
            .filter_map(|p| p.grant.expires)
            .min()
    }

    pub(crate) fn publications(&self) -> HashMap<EndpointId, Vec<SessionId>> {
        self.service
            .providers
            .lock()
            .unwrap()
            .iter()
            .filter(|(_, p)| p.valid())
            .map(|(id, p)| (*id, p.sessions.clone()))
            .collect()
    }

    pub(crate) fn register_provider(
        &self,
        conn: Connection,
        mut sessions: Vec<SessionId>,
        grant: device::Grant,
    ) -> Result<Arc<Provider>> {
        let peer = conn.remote_id();
        sessions.sort_unstable();
        let mut providers = self.service.providers.lock().unwrap();
        // Reserve capacity for non-publishing applications on the control endpoint.
        if providers.len() >= self.service.config.providers
            || providers.contains_key(&peer)
            || sessions.windows(2).any(|pair| pair[0] == pair[1])
            || providers.values().any(|other| {
                sessions
                    .iter()
                    .any(|id| other.sessions.binary_search(id).is_ok())
            })
        {
            return Err(Error::Denied);
        }
        let provider = Arc::new(Provider {
            conn,
            sessions,
            grant,
            end: CancellationToken::new(),
        });
        providers.insert(peer, provider.clone());
        #[cfg(feature = "directory")]
        self.service.published.send_replace(());
        Ok(provider)
    }

    pub(crate) async fn serve_provider(
        &self,
        provider: &Provider,
        mut membership: watch::Receiver<()>,
        stop: &CancellationToken,
    ) {
        let collision = async {
            while membership.changed().await.is_ok() {
                // A session later shared by the built-in host must never be shadowed.
                let Ok(local) = self.service.host.sessions(self.endpoint.id()).await else {
                    break;
                };
                if local
                    .iter()
                    .any(|id| provider.sessions.binary_search(id).is_ok())
                {
                    break;
                }
            }
        };
        tokio::select! {
            _ = stop.cancelled() => {},
            _ = provider.end.cancelled() => {},
            _ = wait_expiry(provider.grant.expires) => {},
            _ = provider.conn.closed() => {},
            // Any further client-initiated stream withdraws this fixed registration.
            _ = provider.conn.accept_bi() => {},
            _ = collision => {},
        }
    }

    pub(crate) fn revoke_publisher(&self, peer: EndpointId) {
        let current = self.service.providers.lock().unwrap().get(&peer).cloned();
        if let Some(provider) = current {
            self.unregister(&provider);
        }
    }

    pub(crate) fn unregister(&self, provider: &Arc<Provider>) {
        let peer = provider.conn.remote_id();
        let mut providers = self.service.providers.lock().unwrap();
        // A late disconnect from a replaced registration must not evict its successor.
        if !providers
            .get(&peer)
            .is_some_and(|p| Arc::ptr_eq(p, provider))
        {
            return;
        }
        providers.remove(&peer);
        provider.end.cancel();
        for live in self.service.active.lock().unwrap().values() {
            if live
                .link
                .as_ref()
                .is_some_and(|link| Arc::ptr_eq(&link.provider, provider))
            {
                live.end.cancel();
            }
        }
        #[cfg(feature = "directory")]
        self.service.published.send_replace(());
        provider.conn.close(0u32.into(), b"unpublished");
    }
}

impl Service {
    pub(super) fn include_providers(&self, mut local: Vec<SessionId>) -> Vec<SessionId> {
        let providers = self.providers.lock().unwrap();
        let native = local.len();
        for provider in providers.values().filter(|p| p.valid()) {
            if provider
                .sessions
                .iter()
                .any(|id| local[..native].contains(id))
            {
                provider.end.cancel();
            } else {
                local.extend_from_slice(&provider.sessions);
            }
        }
        if local.len() != native {
            local.sort_unstable();
        }
        local
    }
}

impl ConnectionState<'_> {
    pub(super) async fn image_batch(
        &self,
        plan: crate::images::Plan,
    ) -> Result<crate::images::Batch> {
        let link = self
            .service
            .active
            .lock()
            .unwrap()
            .get(&self.id)
            .and_then(|live| live.link.clone());
        match link {
            Some(link) => link.images(plan).await,
            None => {
                self.service
                    .host
                    .images(self.id, self.peer, self.grant.access, plan)
                    .await
            }
        }
    }

    pub(super) async fn detach_provider(&self) {
        let link = self
            .service
            .active
            .lock()
            .unwrap()
            .get_mut(&self.id)
            .and_then(|live| live.link.take());
        if let Some(link) = link {
            link.finish().await;
        }
    }

    pub(super) async fn route(&self, request: Request) -> Result<Response> {
        let (current, previous) = {
            let active = self.service.active.lock().unwrap();
            let live = &active[&self.id];
            (live.link.clone(), live.info.session)
        };
        let session = match &request {
            Request::Attach { session } | Request::AttachControlled { session, .. } => *session,
            _ => {
                let detaching = matches!(request, Request::DetachIdle);
                let response = match &current {
                    Some(link) => link.call(request).await?,
                    None => {
                        self.service
                            .host
                            .call(self.id, self.peer, self.grant.access, request)
                            .await?
                    }
                };
                if detaching && matches!(response, Response::Ok) {
                    self.detach_provider().await;
                }
                return Ok(response);
            }
        };
        if previous == Some(session)
            && let Some(link) = current.as_ref().filter(|link| link.provider.valid())
        {
            return match request {
                Request::Attach { .. } => Ok(Response::Attached(session)),
                _ => link.call(request).await,
            };
        }
        let target = self
            .service
            .providers
            .lock()
            .unwrap()
            .values()
            .find(|p| p.sessions.binary_search(&session).is_ok())
            .cloned();
        let next = if let Some(provider) = target {
            let link = Link::attach(
                provider,
                self.peer,
                self.grant.access,
                request,
                self.service.config,
            )
            .await?;
            if previous.is_some() && current.is_none() {
                self.service.host.disconnect(self.id).await;
            }
            Some(Arc::new(link))
        } else {
            self.service
                .host
                .call(self.id, self.peer, self.grant.access, request)
                .await?;
            None
        };
        {
            let mut active = self.service.active.lock().unwrap();
            let live = active.get_mut(&self.id).unwrap();
            // Synchronize with unregister: a removed route can never be installed later.
            if next.as_ref().is_some_and(|link| !link.provider.valid()) {
                live.end.cancel();
                return Err(Error::Denied);
            }
            live.link = next;
        }
        if let Some(old) = current {
            old.finish().await;
        }
        Ok(Response::Attached(session))
    }
}

pub(super) struct Link {
    provider: Arc<Provider>,
    session: SessionId,
    attachment: Uuid,
    access: Access,
    ordered: AsyncMutex<Option<network::Wire>>,
    image_cache: AsyncMutex<crate::images::Cache>,
    config: ServerConfig,
}

impl Link {
    async fn images(&self, mut plan: crate::images::Plan) -> Result<crate::images::Batch> {
        plan.validate()?;
        if !self.provider.valid() || !self.provider.grant.access.history {
            return Err(Error::Denied);
        }
        if plan.since.session != self.session || plan.next.session != self.session {
            return Err(Error::Invalid(
                "image cursor belongs to another session".into(),
            ));
        }
        if !device::provider_images(&self.provider.conn) {
            return Ok(crate::images::Batch::default());
        }
        let mut cache = self.image_cache.lock().await;
        let downstream_known = std::mem::replace(&mut plan.known, cache.ids());
        let mut batch = timeout(self.config.reply_timeout, async {
            let mut wire = network::open(&self.provider.conn).await?;
            network::send(
                &mut wire,
                &Open::Images {
                    attachment: self.attachment,
                    plan,
                },
            )
            .await?;
            match network::receive(&mut wire).await? {
                Response::Ok => {}
                Response::EngineFailure(failure) => return Err(failure.into_error()),
                Response::RemoteFailure(failure) => return Err(failure.into_error()),
                Response::Failure(message) => return Err(Error::Remote(message)),
                _ => return Err(Error::Invalid("unexpected provider image response".into())),
            }
            crate::images::receive_batch(&mut wire, &cache).await
        })
        .await
        .map_err(|_| Error::Busy)??;
        if !self.provider.valid() {
            return Err(Error::Denied);
        }
        cache.complete(&mut batch, &downstream_known)?;
        cache.insert_batch(&batch)?;
        Ok(batch)
    }

    async fn attach(
        provider: Arc<Provider>,
        peer: EndpointId,
        access: Access,
        request: Request,
        config: ServerConfig,
    ) -> Result<Self> {
        let session = match &request {
            Request::Attach { session } | Request::AttachControlled { session, .. } => *session,
            _ => unreachable!("provider attachment requires an attach request"),
        };
        if !provider.valid() {
            return Err(Error::Denied);
        }
        let access = Access {
            write: access.write && provider.grant.access.write,
            history: access.history && provider.grant.access.history,
            files: false,
        };
        let opening = match request {
            Request::AttachControlled { write, expires, .. } => Open::AttachControlled {
                session,
                peer,
                access: Access {
                    write: access.write && write,
                    ..access
                },
                expires,
            },
            _ => Open::Attach {
                session,
                peer,
                access,
            },
        };
        let (wire, attachment) = timeout(config.handshake_timeout, async {
            let mut wire = network::open(&provider.conn).await?;
            network::send(&mut wire, &opening).await?;
            let attachment = network::receive::<Option<Uuid>>(&mut wire)
                .await?
                .ok_or(Error::Denied)?;
            Ok::<_, Error>((wire, attachment))
        })
        .await
        .map_err(|_| Error::Busy)??;
        Ok(Self {
            provider,
            config,
            session,
            attachment,
            access,
            ordered: AsyncMutex::new(Some(wire)),
            image_cache: AsyncMutex::new(crate::images::Cache::default()),
        })
    }

    async fn finish(&self) {
        if !self.provider.valid() {
            return;
        }
        let Some(mut wire) = self.ordered.lock().await.take() else {
            return;
        };
        let _ = timeout(self.config.handshake_timeout, async {
            network::send(&mut wire, &None::<Request>).await?;
            network::receive::<()>(&mut wire).await
        })
        .await;
    }

    async fn call(&self, request: Request) -> Result<Response> {
        if !self.provider.valid() {
            return Err(Error::Denied);
        }
        request.authorize(self.access, Some(self.session))?;
        if matches!(request, Request::Attach { .. } | Request::List) {
            return Err(Error::Denied);
        }
        device::preflight_input(&self.provider.conn, &request)?;
        let attached_reply = matches!(
            request,
            Request::AttachControlled { .. } | Request::DetachIdle
        );
        let request = request.project_live(!self.provider.grant.access.history);
        let response: Response = match request {
            Request::CollaborationWatch { since } => {
                let mut wire = timeout(self.config.handshake_timeout, async {
                    let mut wire = network::open(&self.provider.conn).await?;
                    network::send(
                        &mut wire,
                        &Open::CollaborationWatch {
                            attachment: self.attachment,
                            since,
                        },
                    )
                    .await?;
                    Ok::<_, Error>(wire)
                })
                .await
                .map_err(|_| Error::Busy)??;
                network::receive(&mut wire).await?
            }
            Request::SemanticWatch { since } => {
                let mut wire = timeout(self.config.handshake_timeout, async {
                    let mut wire = network::open(&self.provider.conn).await?;
                    network::send(
                        &mut wire,
                        &Open::SemanticWatch {
                            attachment: self.attachment,
                            since,
                        },
                    )
                    .await?;
                    Ok::<_, Error>(wire)
                })
                .await
                .map_err(|_| Error::Busy)??;
                network::receive(&mut wire).await?
            }
            Request::Watch { since } | Request::ViewWatch { since } => {
                let visible = matches!(request, Request::ViewWatch { .. });
                let mut wire = timeout(self.config.handshake_timeout, async {
                    let mut wire = network::open(&self.provider.conn).await?;
                    network::send(
                        &mut wire,
                        &Open::Watch {
                            attachment: self.attachment,
                            since,
                            visible,
                        },
                    )
                    .await?;
                    Ok::<_, Error>(wire)
                })
                .await
                .map_err(|_| Error::Busy)??;
                network::receive(&mut wire).await?
            }
            _ => {
                // A cancelled/failed exchange discards the stream. A late reply must
                // never be consumed by another request, especially a second write.
                let mut ordered = self.ordered.lock().await;
                let mut wire = ordered
                    .take()
                    .ok_or_else(|| Error::Disconnected("provider stream closed".into()))?;
                let response = timeout(self.config.reply_timeout, async {
                    network::send(&mut wire, &Some(request)).await?;
                    network::receive(&mut wire).await
                })
                .await
                .map_err(|e| Error::Uncertain(e.to_string()))?
                .map_err(|e| Error::Uncertain(e.to_string()))?;
                *ordered = Some(wire);
                response
            }
        };
        let response = response.with_image_support(device::provider_images(&self.provider.conn));
        if !self.provider.valid() {
            return Err(Error::Denied);
        }
        match &response {
            Response::Attached(session) if attached_reply && *session == self.session => {
                Ok(response)
            }
            Response::Attached(_) | Response::Sessions(_) => Err(Error::Denied),
            Response::Update(update) if update.cursor.session != self.session => Err(Error::Denied),
            Response::Semantic { session, .. } if *session != self.session => Err(Error::Denied),
            Response::SemanticUpdate(update) if update.cursor.session != self.session => {
                Err(Error::Denied)
            }
            Response::Collaboration(snapshot) if snapshot.cursor.session != self.session => {
                Err(Error::Denied)
            }
            _ => Ok(response),
        }
    }
}
