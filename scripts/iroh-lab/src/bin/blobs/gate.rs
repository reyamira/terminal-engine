use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
};

use futures_util::{StreamExt, stream::FuturesUnordered};
use iroh::EndpointId;
use iroh_blobs::{
    Hash,
    provider::events::{
        AbortReason, ConnectMode, EventMask, EventSender, ObserveMode, ProviderMessage,
        RequestMode, ThrottleMode,
    },
};
use terminal_engine_remote::{SessionId, device::Grant};
use tokio::sync::{Notify, Semaphore};

#[derive(Clone)]
pub struct Gate(Arc<Inner>);

struct Inner {
    state: Mutex<State>,
    sent: AtomicU64,
    barrier: Mutex<Option<Arc<Barrier>>>,
}

struct State {
    peer: EndpointId,
    generation: u64,
    grant: Option<Grant>,
    exports: HashMap<Hash, SessionId>,
}

pub struct Barrier {
    pub reached: Notify,
    pub release: Semaphore,
}

#[derive(Clone, Copy)]
struct Admission {
    peer: EndpointId,
    generation: u64,
    hash: Hash,
}

impl Gate {
    pub fn new(peer: EndpointId, grant: Grant, hash: Hash, session: SessionId) -> Self {
        Self(Arc::new(Inner {
            state: Mutex::new(State {
                peer,
                generation: 0,
                grant: Some(grant),
                exports: [(hash, session)].into(),
            }),
            sent: AtomicU64::new(0),
            barrier: Mutex::new(None),
        }))
    }

    pub fn replace(&self, grant: Option<Grant>) {
        let mut state = self.0.state.lock().unwrap();
        state.generation += 1;
        state.grant = grant;
    }

    pub fn sent(&self) -> u64 {
        self.0.sent.load(Ordering::SeqCst)
    }

    pub fn barrier(&self) -> Arc<Barrier> {
        let barrier = Arc::new(Barrier {
            reached: Notify::new(),
            release: Semaphore::new(0),
        });
        *self.0.barrier.lock().unwrap() = Some(barrier.clone());
        barrier
    }

    fn admits(&self, admission: Admission) -> bool {
        let state = self.0.state.lock().unwrap();
        admission.peer == state.peer
            && admission.generation == state.generation
            && state.exports.get(&admission.hash).is_some_and(|session| {
                state
                    .grant
                    .as_ref()
                    .is_some_and(|grant| grant.access.history && grant.allows(*session))
            })
    }

    pub fn events(&self) -> (EventSender, tokio::task::JoinHandle<()>) {
        let (events, mut rx) = EventSender::channel(
            64,
            EventMask {
                connected: ConnectMode::Intercept,
                get: RequestMode::Intercept,
                get_many: RequestMode::Disabled,
                push: RequestMode::Disabled,
                observe: ObserveMode::Intercept,
                throttle: ThrottleMode::Intercept,
            },
        );
        let gate = self.clone();
        let task = tokio::spawn(async move {
            let mut peers = HashMap::new();
            let mut requests = HashMap::<(u64, u64), (Admission, u64)>::new();
            let mut completed = FuturesUnordered::new();
            loop {
                let event = tokio::select! {
                    Some(key) = completed.next(), if !completed.is_empty() => {
                        requests.remove(&key);
                        continue;
                    }
                    event = rx.recv() => match event {
                        Some(event) => event,
                        None => break,
                    }
                };
                match event {
                    ProviderMessage::ClientConnected(msg) => {
                        let allowed = msg
                            .endpoint_id
                            .is_some_and(|peer| peer == gate.0.state.lock().unwrap().peer);
                        if allowed {
                            peers.insert(msg.connection_id, msg.endpoint_id.unwrap());
                        }
                        let _ = msg
                            .tx
                            .send(if allowed {
                                Ok(())
                            } else {
                                Err(AbortReason::Permission)
                            })
                            .await;
                    }
                    ProviderMessage::ConnectionClosed(msg) => {
                        peers.remove(&msg.connection_id);
                        requests.retain(|(connection, _), _| *connection != msg.connection_id);
                    }
                    ProviderMessage::GetRequestReceived(msg) => {
                        let admission = peers.get(&msg.connection_id).map(|peer| Admission {
                            peer: *peer,
                            generation: gate.0.state.lock().unwrap().generation,
                            hash: msg.request.hash,
                        });
                        // Raw-only prevents a registered root from authorizing unrelated collection children.
                        let allowed = admission.is_some_and(|a| gate.admits(a))
                            && msg.request.ranges.is_blob();
                        if allowed {
                            let key = (msg.connection_id, msg.request_id);
                            requests.insert(key, (admission.unwrap(), 0));
                            // Intercept holds the update sender until completion or abort.
                            let mut updates = msg.rx;
                            completed.push(async move {
                                let _ = updates.recv().await;
                                key
                            });
                        }
                        let _ = msg
                            .tx
                            .send(if allowed {
                                Ok(())
                            } else {
                                Err(AbortReason::Permission)
                            })
                            .await;
                    }
                    ProviderMessage::Throttle(msg) => {
                        // The hook runs after a payload write, not before it.
                        gate.0.sent.fetch_add(msg.size, Ordering::SeqCst);
                        let key = (msg.connection_id, msg.request_id);
                        let current = requests.get_mut(&key).map(|(admission, bytes)| {
                            *bytes += msg.size;
                            (*admission, *bytes)
                        });
                        if current.is_some_and(|(_, bytes)| bytes >= 128 * 1024) {
                            let barrier = gate.0.barrier.lock().unwrap().take();
                            if let Some(barrier) = barrier {
                                // Provider has emitted a prefix, but cannot emit the next leaf until released.
                                barrier.reached.notify_one();
                                let permit = barrier.release.acquire().await.unwrap();
                                permit.forget();
                            }
                        }
                        let allowed = current.is_some_and(|(admission, _)| gate.admits(admission));
                        let _ = msg
                            .tx
                            .send(if allowed {
                                Ok(())
                            } else {
                                Err(AbortReason::Permission)
                            })
                            .await;
                    }
                    ProviderMessage::ObserveRequestReceived(msg) => {
                        let _ = msg.tx.send(Err(AbortReason::Permission)).await;
                    }
                    _ => {}
                }
            }
        });
        (events, task)
    }
}
