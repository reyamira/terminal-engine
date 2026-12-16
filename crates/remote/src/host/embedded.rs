use super::*;
use terminal_engine::automation::owner::OwnerConfig;

/// Owner-thread adapter for sharing selected sessions without taking their ownership.
/// This never services a scheduler or `SessionService`, or takes ownership of PTYs.
/// Call `pump` after session service and before waiting for the next owner wake.
pub struct EmbeddedHost {
    state: Option<HostOwner<()>>,
    receiver: Option<mpsc::Receiver<Call>>,
    wake: OwnerWake,
    cancellation: CancellationToken,
    config: OwnerConfig,
    journal_clock: Rc<std::cell::Cell<u64>>,
}

impl Host {
    /// Create a bounded remote mailbox using the application's existing scheduler wake.
    /// No sessions are shared until `EmbeddedHost::share` explicitly selects them.
    pub fn embedded(scheduler: &Scheduler) -> (Self, EmbeddedHost) {
        Self::embedded_inner(OwnerWake::Scheduler(scheduler.wake_handle()))
    }

    /// Connect a direct session owner, such as an application using `SessionService`.
    /// The callback must schedule owner-thread work, never access sessions on a producer thread.
    pub fn embedded_with_waker(wake: Arc<dyn Fn() + Send + Sync>) -> (Self, EmbeddedHost) {
        Self::embedded_inner(OwnerWake::External(wake))
    }

    fn embedded_inner(wake: OwnerWake) -> (Self, EmbeddedHost) {
        let config = OwnerConfig::default();
        let (sender, receiver) = mpsc::sync_channel(config.mailbox_capacity.get());
        let controls = Arc::new(Mutex::new(Vec::new()));
        let (changed, _) = watch::channel(());
        let (membership, _) = watch::channel(());
        let cancellation = CancellationToken::new();
        let state = HostOwner {
            scheduler: (),
            attachments: AttachmentRegistry::new(NonZeroUsize::new(1).unwrap()),
            connections: HashMap::new(),
            ledger: LruCache::new(NonZeroUsize::new(MAX_LEDGER).unwrap()),
            fingerprint_key: crate::SecretKey::generate().to_bytes(),
            artifacts: artifacts::Worker::default(),
            recordings: HashSet::new(),
            controls: controls.clone(),
            changed: changed.clone(),
            membership: membership.clone(),
            subscriptions: HashMap::new(),
            recording_exports: Some(HashMap::new()),
        };
        (
            Self {
                owner: Mailbox::Embedded {
                    sender,
                    wake: wake.clone(),
                    cancellation: cancellation.clone(),
                },
                controls,
                changed,
                membership,
            },
            EmbeddedHost {
                state: Some(state),
                receiver: Some(receiver),
                wake,
                cancellation,
                config,
                journal_clock: Rc::new(std::cell::Cell::new(0)),
            },
        )
    }
}

impl EmbeddedHost {
    fn check_sessions(&self, sessions: &impl HostedSessions) -> Result<()> {
        if self.cancellation.is_cancelled() {
            return Err(Error::Disconnected("embedded host stopped".into()));
        }
        if let OwnerWake::Scheduler(wake) = &self.wake
            && !sessions
                .scheduler_wake()
                .is_some_and(|other| wake.same_owner(&other))
        {
            return Err(invalid("embedded host belongs to a different scheduler"));
        }
        Ok(())
    }

    /// Share one existing session. Repeating this does not revoke its attachments.
    /// Raw output can include echoed secrets. This does not enable history or recording.
    pub fn share(&mut self, sessions: &mut impl HostedSessions, id: SessionId) -> Result<()> {
        self.check_sessions(sessions)?;
        let state = self.state.as_mut().unwrap();
        let source = sessions
            .session(id)
            .ok_or_else(|| invalid("unknown session"))?;
        if source.id() != id {
            return Err(invalid("session lookup returned a different identity"));
        }
        if state.attachments.state(id).is_some() {
            return Ok(());
        }
        let termination = source.termination();
        let mut initial = Journal::with_clock(self.journal_clock.clone());
        initial.exit_code = termination.map(terminal_engine::ProcessTermination::exit_code);
        initial.exited = termination.is_some();
        initial.drained = source.output_drained();
        let journal = Rc::new(RefCell::new(initial));
        let sink = journal.clone();
        let (_, subscription) = sessions
            .with_session(id, |source| {
                if source.id() != id {
                    return Err(invalid("session mutation returned a different identity"));
                }
                Ok(source.observe_output(move |event| sink.borrow_mut().event(event)))
            })
            .expect("selected session exists");
        let subscription = subscription?;
        state.attachments.insert(id, journal);
        state.subscriptions.insert(id, subscription);
        state.membership.send_replace(());
        state.changed.send_replace(());
        Ok(())
    }

    /// Revoke remote attachments without changing or removing the application's session.
    pub fn unshare(&mut self, id: SessionId) -> bool {
        self.state.as_mut().is_some_and(|state| state.unshare(id))
    }

    /// Permit recording export for one shared session. Export seals and stops its recording.
    /// Permission is off by default and is cleared when the session is unshared.
    /// Export includes the application's retained capture, including any opted-in input.
    pub fn allow_recording_export(&mut self, id: SessionId, allow: bool) -> Result<()> {
        let state = self
            .state
            .as_mut()
            .ok_or_else(|| Error::Disconnected("embedded host stopped".into()))?;
        if state.attachments.state(id).is_none() {
            return Err(invalid("unknown shared session"));
        }
        let allowed = state.recording_exports.as_mut().unwrap();
        if allow {
            allowed.entry(id).or_insert_with(Uuid::new_v4);
        } else {
            allowed.remove(&id);
        }
        Ok(())
    }

    /// Process a bounded request turn on the application's session-owning thread.
    /// Canceled calls have no effects. Remaining requests schedule another owner wake.
    /// Removed sessions revoke their attachments before requests are dispatched.
    pub fn pump(&mut self, sessions: &mut impl HostedSessions) -> Result<()> {
        self.check_sessions(sessions)?;
        let mut state = self
            .state
            .take()
            .unwrap()
            .with_scheduler(sessions::TurnSessions {
                sessions,
                mutated: false,
            });
        state.publish_changes();
        let started = Instant::now();
        let receiver = self.receiver.as_ref().unwrap();
        let mut stopped = false;
        let mut budget_exhausted = true;
        for _ in 0..self.config.requests_per_turn.get() {
            match receiver.try_recv() {
                Ok(mut call) => {
                    state.drain_controls();
                    if !call.reply.is_closed() {
                        let result = state.dispatch(&mut call);
                        let _ = call.reply.send(result);
                    }
                }
                Err(mpsc::TryRecvError::Empty) => {
                    budget_exhausted = false;
                    break;
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    stopped = true;
                    break;
                }
            }
            if started.elapsed() >= self.config.request_time {
                break;
            }
        }
        state.publish_changes();
        let mutating_external =
            state.scheduler.mutated && matches!(&self.wake, OwnerWake::External(_));
        self.state = Some(state.with_scheduler(()));
        if stopped {
            self.shutdown();
            return Err(Error::Disconnected("remote host dropped".into()));
        }
        if budget_exhausted || mutating_external {
            self.wake.wake();
        }
        Ok(())
    }

    /// Stop remote hosting and release its observers and leases, never application sessions.
    /// Pending requests and watches finish with disconnection instead of remaining parked.
    pub fn shutdown(&mut self) {
        if let Some(mut state) = self.state.take() {
            // Synchronize with Host::disconnect admission so cleanup cannot be stranded.
            let mut controls = state.controls.lock().unwrap();
            self.cancellation.cancel();
            self.receiver.take();
            for control in controls.drain(..) {
                let _ = control.reply.send(());
            }
            drop(controls);
            let sessions: Vec<_> = state.attachments.sessions().collect();
            for id in sessions {
                state.unshare(id);
            }
            state.changed.send_replace(());
        }
    }
}

impl Drop for EmbeddedHost {
    fn drop(&mut self) {
        self.shutdown();
    }
}

impl<S> HostOwner<S> {
    // Rebind only the scheduler reference; all host state keeps its identity.
    fn with_scheduler<T>(self, scheduler: T) -> HostOwner<T> {
        HostOwner {
            scheduler,
            attachments: self.attachments,
            connections: self.connections,
            ledger: self.ledger,
            fingerprint_key: self.fingerprint_key,
            artifacts: self.artifacts,
            recordings: self.recordings,
            controls: self.controls,
            changed: self.changed,
            membership: self.membership,
            subscriptions: self.subscriptions,
            recording_exports: self.recording_exports,
        }
    }

    pub(super) fn unshare(&mut self, id: SessionId) -> bool {
        if self.attachments.remove(id).is_none() {
            return false;
        }
        self.subscriptions.remove(&id);
        self.connections
            .retain(|_, attached| attached.handle.session_id() != id);
        if let Some(allowed) = &mut self.recording_exports {
            allowed.remove(&id);
        }
        // Keep bounded receipt evidence across unshare/re-share: a retry must not resend.
        self.membership.send_replace(());
        self.changed.send_replace(());
        true
    }
}

#[cfg(test)]
mod tests;
