use super::*;
use crate::{
    collaboration,
    target::{TargetKind, TargetReader},
};
use tokio_util::sync::CancellationToken;

pub(super) struct Worker {
    pub config: DriverConfig,
    pub commands: mpsc::Receiver<Command>,
    pub updates: mpsc::Sender<Transfer>,
    pub stop: watch::Receiver<bool>,
    pub stopped: watch::Sender<bool>,
    pub wake: Arc<Wake>,
    pub status: Arc<Mutex<DriverStatus>>,
}

enum ReaderEvent {
    Update(Update),
    Collaboration(collaboration::Snapshot),
    CollaborationUnsupported,
    Failed(DriverError),
}

/// Reader futures survive command dispatch. Their bounded event queue applies
/// backpressure rather than discarding deltas or restarting idle subscriptions.
struct Subscriptions {
    cancel: CancellationToken,
    output: tokio::task::JoinHandle<()>,
    collaboration: Option<tokio::task::JoinHandle<()>>,
}

impl Subscriptions {
    fn start(
        reader: TargetReader,
        cursor: Cursor,
        generation: u64,
        outgoing: mpsc::Sender<(u64, ReaderEvent)>,
        monitor_lease: bool,
    ) -> Self {
        let cancel = CancellationToken::new();
        let output_reader = reader.clone();
        let output_cancel = cancel.clone();
        let output_sender = outgoing.clone();
        let output = tokio::spawn(async move {
            let mut cursor = cursor;
            loop {
                let result = tokio::select! {
                    biased;
                    _ = output_cancel.cancelled() => return,
                    result = output_reader.watch(cursor) => result,
                };
                let (event, finished) = match result {
                    Ok(update) => {
                        cursor = update.cursor;
                        let complete = update.exited && update.drained;
                        (ReaderEvent::Update(update), complete)
                    }
                    Err(error) => (ReaderEvent::Failed(error.into()), true),
                };
                if !Self::send(&output_sender, &output_cancel, generation, event).await || finished
                {
                    return;
                }
            }
        });
        let collaboration = monitor_lease.then(|| {
            let cancel = cancel.clone();
            tokio::spawn(async move {
                let mut cursor = None;
                loop {
                    let result = tokio::select! {
                        biased;
                        _ = cancel.cancelled() => return,
                        result = reader.watch_collaboration(cursor) => result,
                    };
                    let (event, failed) = match result {
                        Ok(snapshot) => {
                            cursor = Some(snapshot.cursor);
                            (ReaderEvent::Collaboration(snapshot), false)
                        }
                        Err(Error::Engine(error))
                            if error.kind() == terminal_engine::ErrorKind::Unsupported =>
                        {
                            (ReaderEvent::CollaborationUnsupported, true)
                        }
                        Err(error) => (ReaderEvent::Failed(error.into()), true),
                    };
                    if !Self::send(&outgoing, &cancel, generation, event).await || failed {
                        return;
                    }
                }
            })
        });
        Self {
            cancel,
            output,
            collaboration,
        }
    }

    async fn send(
        outgoing: &mpsc::Sender<(u64, ReaderEvent)>,
        cancel: &CancellationToken,
        generation: u64,
        event: ReaderEvent,
    ) -> bool {
        tokio::select! {
            biased;
            _ = cancel.cancelled() => false,
            result = outgoing.send((generation, event)) => result.is_ok(),
        }
    }
}

impl Drop for Subscriptions {
    fn drop(&mut self) {
        self.cancel.cancel();
        self.output.abort();
        if let Some(task) = &self.collaboration {
            task.abort();
        }
    }
}

impl Worker {
    pub async fn run(mut self) {
        let mut cancellation = self.stop.clone();
        let mut control = None;
        let mut cursor = None;
        let mut selected = None;
        let mut subscriptions = None;
        let mut generation = 0u64;
        let (reader_tx, mut reader_rx) = mpsc::channel(UPDATE_CAPACITY);
        let mut initial = true;
        loop {
            if *self.stop.borrow() {
                break;
            }
            if initial {
                initial = false;
                let result = tokio::select! {
                    biased;
                    _ = cancellation.changed() => break,
                    result = Self::connect(&self.config, selected) => result,
                };
                match result {
                    Ok(mut connected) => {
                        selected = Some(connected.session_id());
                        let result = tokio::select! {
                            biased;
                            _ = cancellation.changed() => { control = Some(connected); break; },
                            result = self.synchronize(&mut connected) => result,
                        };
                        match result {
                            Ok(next) => {
                                cursor = Some(next);
                                if self.config.claim_writer {
                                    let result = tokio::select! {
                                        biased;
                                        _ = cancellation.changed() => { control = Some(connected); break; },
                                        result = connected.claim() => result,
                                    };
                                    self.reflect(
                                        &connected,
                                        result.err().map(DriverError::from),
                                        true,
                                    );
                                }
                                subscriptions = Some(Self::subscribe(
                                    &connected,
                                    next,
                                    &mut generation,
                                    &reader_tx,
                                ));
                            }
                            Err(error) => self.failed(error),
                        }
                        control = Some(connected);
                    }
                    Err(error) => self.failed(error),
                }
                continue;
            }

            enum Next {
                Command(Option<Command>),
                Reader(u64, ReaderEvent),
            }
            // Unbiased selection keeps output and revocation events responsive
            // even when a producer continuously fills the command queue.
            let next = tokio::select! {
                _ = cancellation.changed() => break,
                command = self.commands.recv() => Next::Command(command),
                Some((generation, event)) = reader_rx.recv(), if subscriptions.is_some() => Next::Reader(generation, event),
            };
            match next {
                Next::Command(None) => break,
                Next::Reader(event_generation, _) if event_generation != generation => continue,
                Next::Reader(_, ReaderEvent::Update(update)) => {
                    let complete = update.exited && update.drained;
                    let next = update.cursor;
                    if !self.publish(update).await {
                        break;
                    }
                    cursor = Some(next);
                    self.reflect(control.as_ref().unwrap(), None, false);
                    if complete {
                        subscriptions = None;
                    }
                }
                Next::Reader(_, ReaderEvent::Collaboration(snapshot)) => {
                    let target = control.as_mut().unwrap();
                    match target.observe_collaboration(&snapshot) {
                        Ok(()) => self.reflect(target, None, false),
                        Err(error) => {
                            let error = DriverError::from(error);
                            self.reflect(target, Some(error), false);
                            self.failed(error);
                            subscriptions = None;
                        }
                    }
                }
                Next::Reader(_, ReaderEvent::CollaborationUnsupported) => {
                    let target = control.as_mut().unwrap();
                    // Optional room support must not stop read-only terminal updates.
                    target.collaboration_unsupported();
                    self.reflect(target, None, false);
                }
                Next::Reader(_, ReaderEvent::Failed(error)) => {
                    subscriptions = None;
                    self.reflect(control.as_ref().unwrap(), Some(error), true);
                    self.failed(error);
                }
                Next::Command(Some(Command::Reconnect)) => {
                    subscriptions = None;
                    self.invalidate();
                    let reconnect = async {
                        match control.as_mut() {
                            Some(target) => target.reconnect().await.map_err(DriverError::from)?,
                            None => {
                                let target = Self::connect(&self.config, selected).await?;
                                selected = Some(target.session_id());
                                control = Some(target);
                            }
                        }
                        self.synchronize(control.as_mut().unwrap()).await
                    };
                    let result = tokio::select! {
                        biased;
                        _ = cancellation.changed() => break,
                        result = reconnect => result,
                    };
                    match result {
                        Ok(next) => {
                            cursor = Some(next);
                            subscriptions = Some(Self::subscribe(
                                control.as_ref().unwrap(),
                                next,
                                &mut generation,
                                &reader_tx,
                            ));
                        }
                        Err(error) => self.failed(error),
                    }
                }
                Next::Command(Some(command)) => {
                    let Some(target) = control.as_mut() else {
                        self.reject(command, DriverError::NotReady);
                        continue;
                    };
                    if cursor.is_none() && !matches!(command, Command::Receipt(_)) {
                        self.reject(command, DriverError::NotReady);
                        continue;
                    }
                    self.reflect(target, None, false);
                    if let Command::Input(_, authority, _) | Command::Resize(authority, _, _) =
                        &command
                        && !self.authorized(*authority)
                    {
                        self.reject(command, DriverError::AuthorityChanged);
                        continue;
                    }
                    let input_id = match &command {
                        Command::Input(id, _, _) => Some(*id),
                        _ => None,
                    };
                    let changes_authority = matches!(command, Command::Claim | Command::Release);
                    if changes_authority {
                        self.invalidate();
                    }
                    if let Some(id) = input_id {
                        self.change(|status| {
                            if let Some(pending) =
                                status.pending.iter_mut().find(|item| item.id == id)
                            {
                                pending.state = InputState::InFlight;
                            }
                        });
                    }
                    let work = async {
                        match command {
                            Command::Input(id, _, input) => {
                                let status = match input {
                                    DriverInput::Bytes(bytes) => target.input(id, bytes).await,
                                    DriverInput::Key(event) => target.key(id, event).await,
                                    DriverInput::Paste { bytes, bracketed } => {
                                        target.paste(id, bytes, bracketed).await
                                    }
                                    DriverInput::Mouse(event) => target.mouse(id, event).await,
                                    DriverInput::Focus(focused) => target.focus(id, focused).await,
                                }?;
                                self.record_receipt(id, status);
                                Ok(())
                            }
                            Command::Resize(_, columns, rows) => target.resize(columns, rows).await,
                            Command::Claim => target.claim().await,
                            Command::Release => target.release().await,
                            Command::Receipt(id) => {
                                let status = target.receipt(id).await?;
                                self.record_receipt(id, status);
                                Ok(())
                            }
                            Command::Reconnect => unreachable!(),
                        }
                    };
                    let result: crate::Result<()> = tokio::select! {
                        biased;
                        _ = cancellation.changed() => {
                            if let Some(id) = input_id { self.uncertain(id); }
                            break;
                        },
                        result = work => result,
                    };
                    if result.is_err()
                        && let Some(id) = input_id
                    {
                        if target.uncertainty_id() == Some(id) {
                            self.uncertain(id);
                        } else {
                            self.change(|status| status.pending.retain(|item| item.id != id));
                        }
                    }
                    let error = result.err().map(DriverError::from);
                    if error.is_none() {
                        self.change(|status| status.error = None);
                    }
                    self.reflect(target, error, false);
                    if matches!(
                        error,
                        Some(DriverError::Disconnected | DriverError::Uncertain)
                    ) {
                        subscriptions = None;
                        self.failed(error.unwrap());
                    } else if changes_authority {
                        // Drop collaboration responses started under the old grant.
                        subscriptions = Some(Self::subscribe(
                            target,
                            cursor.unwrap(),
                            &mut generation,
                            &reader_tx,
                        ));
                    }
                }
            }
        }
        drop(subscriptions);
        // Release is asynchronous and bounded. Dropping the UI never joins this work.
        if let Some(target) = control.as_mut() {
            let result = tokio::time::timeout(SHUTDOWN_DEADLINE, target.close()).await;
            let error = match result {
                Ok(Ok(())) => None,
                Ok(Err(error)) => Some(error.into()),
                Err(_) => Some(DriverError::Uncertain),
            };
            self.reflect(target, error, true);
        }
        self.change(|status| {
            status.connection = ConnectionState::Stopped;
            status
                .pending
                .retain(|input| input.state != InputState::Queued);
            for input in &mut status.pending {
                input.state = InputState::Uncertain;
            }
        });
        self.stopped.send_replace(true);
    }

    fn subscribe(
        target: &TargetControl,
        cursor: Cursor,
        generation: &mut u64,
        outgoing: &mpsc::Sender<(u64, ReaderEvent)>,
    ) -> Subscriptions {
        *generation = generation.wrapping_add(1);
        Subscriptions::start(
            target.reader(),
            cursor,
            *generation,
            outgoing.clone(),
            target.kind() == TargetKind::Device,
        )
    }

    async fn connect(
        config: &DriverConfig,
        selected: Option<SessionId>,
    ) -> Result<TargetControl, DriverError> {
        let target = config.target.connect().await.map_err(DriverError::from)?;
        let sessions = target.sessions().await.map_err(DriverError::from)?;
        let session = if let Some(session) = selected {
            if !sessions.contains(&session) {
                return Err(DriverError::SessionUnavailable);
            }
            session
        } else if let Some(wanted) = config.session {
            let wanted = wanted.to_string();
            sessions
                .into_iter()
                .find(|session| session.to_string() == wanted)
                .ok_or(DriverError::SessionUnavailable)?
        } else if sessions.len() == 1 {
            sessions[0]
        } else {
            return Err(DriverError::SessionSelection);
        };
        target
            .attach_control(session)
            .await
            .map_err(DriverError::from)
    }

    async fn synchronize(&self, target: &mut TargetControl) -> Result<Cursor, DriverError> {
        let update = target.sync(None).await.map_err(DriverError::from)?;
        let cursor = update.cursor;
        let (applied, confirmation) = tokio::sync::oneshot::channel();
        if !self
            .publish_transfer(Transfer {
                update,
                applied: Some(applied),
            })
            .await
        {
            return Err(DriverError::Stopped);
        }
        if !confirmation.await.map_err(|_| DriverError::Stopped)? {
            return Err(DriverError::Engine);
        }
        self.change(|status| {
            status.connection = ConnectionState::Connected;
            status.error = None;
        });
        self.reflect(target, None, true);
        Ok(cursor)
    }

    async fn publish(&self, update: Update) -> bool {
        self.publish_transfer(Transfer {
            update,
            applied: None,
        })
        .await
    }

    async fn publish_transfer(&self, transfer: Transfer) -> bool {
        let mut stop = self.stop.clone();
        if *stop.borrow() {
            return false;
        }
        tokio::select! {
            biased;
            _ = stop.changed() => false,
            result = self.updates.send(transfer) => {
                if result.is_err() { return false; }
                self.wake.notify();
                true
            }
        }
    }

    fn change(&self, change: impl FnOnce(&mut DriverStatus)) {
        change(&mut self.status.lock().unwrap());
        self.wake.notify();
    }
    fn failed(&self, error: DriverError) {
        self.change(|status| {
            status.connection = ConnectionState::Disconnected;
            status.error = Some(error);
        });
    }
    fn invalidate(&self) {
        self.change(|status| {
            status.authority_generation = status.authority_generation.wrapping_add(1);
            status.lease = LeaseState::Uncertain;
        });
    }
    fn authorized(&self, generation: u64) -> bool {
        let status = self.status.lock().unwrap();
        status.connection == ConnectionState::Connected
            && status.lease == LeaseState::Held
            && status.authority_generation == generation
    }
    fn reflect(&self, target: &TargetControl, error: Option<DriverError>, invalidate: bool) {
        self.change(|status| {
            let lease = target.lease();
            if invalidate || lease != status.lease {
                status.authority_generation = status.authority_generation.wrapping_add(1);
            }
            status.lease = lease;
            if error.is_some() {
                status.error = error;
            }
        });
    }
    fn uncertain(&self, id: Uuid) {
        self.change(|status| {
            if let Some(input) = status.pending.iter_mut().find(|input| input.id == id) {
                input.state = InputState::Uncertain;
            }
        });
    }
    fn record_receipt(&self, id: Uuid, receipt: InputStatus) {
        self.change(|status| {
            if matches!(receipt, InputStatus::Accepted { .. }) {
                status.pending.retain(|item| item.id != id);
            } else if let Some(input) = status.pending.iter_mut().find(|item| item.id == id) {
                input.state = InputState::Uncertain;
            }
            status.last_receipt = Some((id, receipt));
        });
    }
    fn reject(&self, command: Command, error: DriverError) {
        self.change(|status| {
            if let Command::Input(id, _, _) = command {
                status.pending.retain(|input| input.id != id);
            }
            status.error = Some(error);
        });
    }
}

#[cfg(test)]
#[path = "tests.rs"]
mod tests;
