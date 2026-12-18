use super::*;
use crate::{
    Session, SessionOptions,
    automation::{Condition, Error, Wait},
};
use std::sync::atomic::AtomicUsize;

struct TestHandler {
    scheduler: Scheduler,
    entered: mpsc::Sender<()>,
    gate: mpsc::Receiver<()>,
    wait: Wait,
    cancelled: Option<mpsc::Sender<()>>,
    polls: Arc<AtomicUsize>,
}

impl Handler for TestHandler {
    type Request = usize;

    fn scheduler(&mut self) -> &mut Scheduler {
        &mut self.scheduler
    }

    fn request(&mut self, request: usize) {
        if request == 0 {
            self.entered.send(()).unwrap();
            self.gate.recv().unwrap();
        }
    }

    fn poll(&mut self, updates: &[SessionUpdate]) -> Option<Instant> {
        self.polls.fetch_add(1, Ordering::Relaxed);
        if matches!(
            self.wait.poll_updates(&self.scheduler, updates),
            Err(Error::Cancelled)
        ) {
            if let Some(reply) = self.cancelled.take() {
                reply.send(()).unwrap();
            }
            None
        } else {
            Some(self.wait.deadline())
        }
    }
}

struct Fixture {
    owner: Arc<Owner<usize>>,
    entered: mpsc::Receiver<()>,
    release: mpsc::Sender<()>,
    cancel: crate::automation::Cancel,
    cancelled: mpsc::Receiver<()>,
    polls: Arc<AtomicUsize>,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        // Release a blocked dispatch before the owner field joins during unwinding.
        let _ = self.release.send(());
    }
}

#[test]
fn unrepresentable_mailbox_is_rejected_before_initialization() {
    let config = OwnerConfig {
        mailbox_capacity: NonZeroUsize::MAX,
        ..Default::default()
    };
    let result = Owner::spawn_with_config("invalid", config, || -> Result<TestHandler, ()> {
        panic!("invalid configuration reached the initializer")
    });
    assert!(
        matches!(result, Err(StartError::Thread(error)) if error.kind() == io::ErrorKind::InvalidInput)
    );
}

fn fixture() -> Fixture {
    let (entered, entering) = mpsc::channel();
    let (release, gate) = mpsc::channel();
    let (cancellation, cancel) = mpsc::channel();
    let (cancelled, cancellation_seen) = mpsc::channel();
    let polls = Arc::new(AtomicUsize::new(0));
    let observed_polls = polls.clone();
    let owner = Owner::spawn_with_config(
        "mailbox-test",
        OwnerConfig {
            mailbox_capacity: NonZeroUsize::new(4).unwrap(),
            requests_per_turn: NonZeroUsize::new(1).unwrap(),
            ..OwnerConfig::default()
        },
        move || {
            let mut scheduler = Scheduler::default();
            let id = scheduler
                .insert(Session::replay(SessionOptions::default()).unwrap())
                .unwrap();
            let wait = Wait::new(
                &scheduler,
                id,
                Condition::VisibleText("never-matches".into()),
                Duration::from_secs(60),
            )
            .unwrap();
            cancellation.send(wait.cancellation_handle()).unwrap();
            Ok::<_, std::convert::Infallible>(TestHandler {
                scheduler,
                entered,
                gate,
                wait,
                cancelled: Some(cancelled),
                polls: observed_polls,
            })
        },
    )
    .unwrap();
    Fixture {
        owner: Arc::new(owner),
        entered: entering,
        release,
        cancel: cancel.recv().unwrap(),
        cancelled: cancellation_seen,
        polls,
    }
}

#[test]
fn saturated_admission_distinguishes_full_from_stop_and_drops_backlog() {
    let fixture = fixture();
    fixture.owner.send(0).unwrap();
    fixture
        .entered
        .recv_timeout(Duration::from_secs(2))
        .unwrap();
    for request in 1..=4 {
        fixture.owner.send(request).unwrap();
    }
    assert!(matches!(
        fixture.owner.send(99),
        Err(mpsc::TrySendError::Full(99))
    ));
    // Exercise shutdown's out-of-band publication while dispatch is blocked.
    fixture.owner.stop();
    assert!(matches!(
        fixture.owner.send(100),
        Err(mpsc::TrySendError::Disconnected(100))
    ));
    fixture.release.send(()).unwrap();
    fixture.owner.shutdown().unwrap();
    let statistics = fixture.owner.statistics();
    assert_eq!(statistics.admitted, 5);
    assert_eq!(statistics.dispatched, 1);
    assert_eq!(statistics.rejected_full, 1);
    assert_eq!(statistics.rejected_stopped, 1);
    assert!(!statistics.running);
}

#[test]
fn cancellation_and_polling_progress_under_sustained_admission() {
    let fixture = fixture();
    fixture.owner.send(0).unwrap();
    fixture
        .entered
        .recv_timeout(Duration::from_secs(2))
        .unwrap();
    for request in 1..=4 {
        fixture.owner.send(request).unwrap();
    }
    let producer_owner = fixture.owner.clone();
    let finished = Arc::new(AtomicBool::new(false));
    let producer_finished = finished.clone();
    let (producer_started, started) = mpsc::channel();
    let producer = thread::spawn(move || {
        let limit = Instant::now() + Duration::from_secs(2);
        assert!(matches!(
            producer_owner.send(1),
            Err(mpsc::TrySendError::Full(1))
        ));
        producer_started.send(()).unwrap();
        while !producer_finished.load(Ordering::Acquire) && Instant::now() < limit {
            match producer_owner.send(1) {
                Ok(()) => {}
                Err(mpsc::TrySendError::Full(_)) => thread::yield_now(),
                Err(mpsc::TrySendError::Disconnected(_)) => break,
            }
        }
    });
    started.recv_timeout(Duration::from_secs(2)).unwrap();
    fixture.cancel.cancel();
    fixture.release.send(()).unwrap();
    let cancelled = fixture.cancelled.recv_timeout(Duration::from_secs(2));
    finished.store(true, Ordering::Release);
    producer.join().unwrap();
    fixture.owner.shutdown().unwrap();
    cancelled.unwrap();
    assert!(fixture.polls.load(Ordering::Relaxed) > 0);
    assert!(fixture.owner.statistics().dispatched > 0);
    assert!(fixture.owner.statistics().rejected_full > 0);
}
