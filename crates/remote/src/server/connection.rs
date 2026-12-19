use super::*;
use tokio::task::JoinSet;

pub(super) async fn serve(
    endpoint: iroh::Endpoint,
    service: Arc<Service>,
    peers: watch::Receiver<Peers>,
    stop: CancellationToken,
    close_endpoint: bool,
) {
    let mut clients = JoinSet::new();
    loop {
        tokio::select! {
            biased;
            _=stop.cancelled()=>break,
            Some(_)=clients.join_next(), if !clients.is_empty()=>{},
            incoming=endpoint.accept()=>{
                let Some(incoming)=incoming else {break};
                if clients.len()>=service.config.connections {incoming.refuse();continue;}
                let (service,peers,stop)=(service.clone(),peers.clone(),stop.clone());
                clients.spawn(async move {
                    let accept = async {
                        #[cfg(feature = "device")]
                        if service.pair.is_some() {
                            return network::accept_device_with_timeout(incoming, service.config.handshake_timeout).await;
                        }
                        network::accept_with_timeout(incoming, service.config.handshake_timeout).await
                    };
                    let conn=tokio::select!{
                        _=stop.cancelled()=>return,
                        ready=accept=>match ready {Ok(c)=>c,_=>return},
                    };
                    #[cfg(feature = "device")]
                    if conn.alpn() == crate::device::PAIR_ALPN {
                        if let Some(pair) = &service.pair {
                            if let Err(error) = pair.try_send(conn) {
                                error.into_inner().close(1u32.into(), b"pairing busy");
                            }
                        } else {
                            conn.close(1u32.into(), b"pairing disabled");
                        }
                        return;
                    }
                    let peer=conn.remote_id();
                    let Some(grant)=peers.borrow().get(&peer).filter(|grant| grant.valid()).cloned() else {
                        conn.close(network::DENIED_CLOSE.into(),b"unpaired or expired");return;
                    };
                    let id = Uuid::new_v4();
                    let end = grant.end.child_token();
                    let Ok(binding) = network::binding(&conn) else {return};
                    let finished = CancellationToken::new();
                    let _finished = finished.clone().drop_guard();
                    service.active.lock().unwrap().insert(id, Live {
                        info: Active { id, peer, access: grant.access, session: None, scope: grant.session, expires: grant.expires },
                        binding, finished,
                        end: end.clone(),
                        #[cfg(feature = "device")]
                        link: None,
                    });
                    let _active = ActiveGuard { service: &service, id };
                    let session = ConnectionState {
                        id, peer, grant: &grant, service: &service,
                        engine_errors: std::sync::atomic::AtomicBool::new(false),
                        remote_errors: std::sync::atomic::AtomicBool::new(false),
                        image_requests: tokio::sync::Semaphore::new(2),
                        auxiliary_requests: tokio::sync::Semaphore::new(service.config.auxiliary_streams),
                        image_enabled: std::sync::atomic::AtomicBool::new(false),
                        attachment: tokio::sync::RwLock::new(()),
                        #[cfg(feature = "blobs")]
                        blob_bytes: std::sync::atomic::AtomicU64::new(0),
                    };
                    // Drop all dispatch futures before releasing leases and staged files.
                    let failure = tokio::select! {
                        biased;
                        _=stop.cancelled()=>None,
                        _=end.cancelled()=>None,
                        _=grant.expired()=>Some(Error::Denied),
                        _=conn.closed()=>None,
                        result=session.run(&conn)=>result.err(),
                    };
                    end.cancel();
                    if !grant.valid() || matches!(failure, Some(Error::Denied)) {
                        conn.close(network::DENIED_CLOSE.into(), b"access denied");
                    } else if matches!(failure, Some(Error::Invalid(_))) {
                        conn.close(network::INVALID_CLOSE.into(), b"incompatible protocol");
                    } else {
                        conn.close(0u32.into(), b"closed");
                    }
                    #[cfg(feature = "device")]
                    session.detach_provider().await;
                    service.host.disconnect(id).await;
                    if let Some(files)=&service.files {files.disconnect(id).await;}
                });
            }
        }
    }
    stop.cancel();
    while clients.join_next().await.is_some() {}
    if close_endpoint {
        endpoint.close().await;
    }
}

struct ActiveGuard<'a> {
    service: &'a Service,
    id: Uuid,
}

impl Drop for ActiveGuard<'_> {
    fn drop(&mut self) {
        self.service.active.lock().unwrap().remove(&self.id);
    }
}

impl ConnectionState<'_> {
    pub(super) async fn host_call(&self, request: Request) -> Result<Response> {
        let _attachment = if matches!(
            request,
            Request::Attach { .. } | Request::AttachControlled { .. } | Request::DetachIdle
        ) {
            Some(self.attachment.write().await)
        } else {
            None
        };
        self.grant.authorize(&request)?;
        let detaching = matches!(request, Request::DetachIdle);
        let request =
            request.project_live(self.grant.session.is_some() && !self.grant.access.history);
        let mut response = if matches!(request, Request::List) {
            Response::Sessions(self.service.sessions(self.peer).await?)
        } else {
            #[cfg(feature = "device")]
            let result = self.route(request).await;
            #[cfg(not(feature = "device"))]
            let result = self
                .service
                .host
                .call(self.id, self.peer, self.grant.access, request)
                .await;
            result?
        };
        // Do not disclose a response that completed after its grant was revoked.
        if !self.grant.valid() {
            return Err(Error::Denied);
        }
        match &mut response {
            Response::Update(update)
                if !self
                    .image_enabled
                    .load(std::sync::atomic::Ordering::Acquire) =>
            {
                if let crate::Change::Delta(events) = &mut update.change {
                    for event in events {
                        if let crate::Delta::OutputWithImages(bytes) = event {
                            *event = crate::Delta::Output(std::mem::take(bytes));
                        }
                    }
                }
            }
            Response::Sessions(sessions) => {
                if let Some(scope) = self.grant.session {
                    sessions.retain(|session| *session == scope);
                }
            }
            Response::Attached(session) => {
                if let Some(live) = self.service.active.lock().unwrap().get_mut(&self.id) {
                    live.info.session = Some(*session);
                }
            }
            Response::Ok if detaching => {
                if let Some(live) = self.service.active.lock().unwrap().get_mut(&self.id) {
                    live.info.session = None;
                }
            }
            _ => {}
        }
        Ok(response)
    }

    // Only the authenticated peer that knows the old TLS binding may retire it.
    // Wait for owner cleanup before answering; no lease transfers to the new link.
    pub(super) async fn opening(&self, wire: &mut network::Wire) -> Result<Request> {
        let opening = network::receive::<network::Opening>(wire).await?;
        let opening = match opening {
            network::Opening::Negotiate { negotiate } => {
                let capabilities = crate::Capabilities::native(self.service.files.is_some());
                let result = negotiate.select(capabilities);
                let reply = match &result {
                    Ok(protocol) => crate::protocol::NegotiationReply::Supported(protocol.clone()),
                    Err(_) => crate::protocol::NegotiationReply::Unsupported,
                };
                network::send(wire, &reply).await?;
                self.engine_errors.store(
                    result
                        .as_ref()
                        .is_ok_and(|protocol| protocol.capabilities.supports("engine_errors")),
                    std::sync::atomic::Ordering::Release,
                );
                self.remote_errors.store(
                    result
                        .as_ref()
                        .is_ok_and(|protocol| protocol.capabilities.supports("remote_errors")),
                    std::sync::atomic::Ordering::Release,
                );
                self.image_enabled.store(
                    result.as_ref().is_ok_and(|protocol| {
                        protocol.capabilities.supports(crate::images::OPERATION)
                    }),
                    std::sync::atomic::Ordering::Release,
                );
                result?;
                network::receive::<network::Opening>(wire).await?
            }
            opening => opening,
        };
        match opening {
            network::Opening::Command(request) => Ok(request),
            network::Opening::Negotiate { .. } => {
                Err(Error::Invalid("negotiation already completed".into()))
            }
            network::Opening::Replace { predecessor } => {
                let previous = self
                    .service
                    .active
                    .lock()
                    .unwrap()
                    .values()
                    .find(|live| {
                        live.info.peer == self.peer
                            && live.info.id != self.id
                            && live.binding == predecessor
                    })
                    .map(|live| (live.end.clone(), live.finished.clone()));
                if let Some((end, finished)) = previous {
                    end.cancel();
                    finished.cancelled().await;
                }
                Ok(Request::List)
            }
        }
    }
}
