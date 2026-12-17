use super::*;
use crate::{Scheduler, SessionOptions};

#[test]
fn histograms_merge_and_bound_overflow_without_wrapping() {
    let mut left = LatencySummary::default();
    left.record(Duration::from_micros(1));
    left.record(Duration::from_micros(2));
    let mut right = LatencySummary::default();
    right.record(Duration::from_secs(12));
    left.merge(&right);
    assert_eq!(left.samples, 3);
    assert_eq!(
        left.percentile_upper_bound(50),
        Some(Duration::from_micros(10))
    );
    assert_eq!(
        left.percentile_upper_bound(100),
        Some(Duration::from_secs(12))
    );
    assert_eq!(left.percentile_upper_bound(0), None);
    left.record(Duration::MAX);
    assert_eq!(left.total_nanos, u64::MAX);
    assert_eq!(left.maximum_nanos, u64::MAX);
    assert_eq!(left.buckets.iter().sum::<u64>(), 4);
}

#[test]
fn trace_eviction_preserves_counters_and_sequence_gaps() {
    let mut telemetry = Telemetry::new(2).unwrap();
    telemetry.record_delivery(DeliveryOutcome::Uncertain);
    telemetry.record_recovery(RecoveryOutcome::Gap, Duration::from_millis(5));
    telemetry.record_render(RenderOutcome::Failed, Duration::from_millis(2));
    let trace = telemetry.trace();
    assert_eq!(trace.dropped_events, 1);
    assert_eq!(
        trace
            .events
            .iter()
            .map(|event| event.sequence)
            .collect::<Vec<_>>(),
        [2, 3]
    );
    assert_eq!(telemetry.metrics().events.uncertain_inputs, 1);
    assert_eq!(telemetry.metrics().events.recovery_gaps, 1);
    assert_eq!(telemetry.metrics().events.render_failures, 1);
    assert!(Telemetry::new(4097).is_err());
    let mut disabled = Telemetry::default();
    disabled.record_lifecycle(LifecycleEvent::Closed);
    assert!(disabled.trace().events.is_empty());
    assert_eq!(disabled.trace().dropped_events, 1);
    assert_eq!(disabled.metrics().events.lifecycle_events, 1);
}

#[test]
fn observer_discards_private_data_and_preserves_primary_sink() {
    let mut session = Session::replay(SessionOptions::default()).unwrap();
    let primary_bytes = Rc::new(RefCell::new(0usize));
    let primary = primary_bytes.clone();
    session
        .start_stream(
            stream::Options::default(),
            move |event: stream::Event<'_>| {
                if let stream::Data::Output(bytes) = event.data {
                    *primary.borrow_mut() += bytes.len();
                }
                Ok(())
            },
        )
        .unwrap();
    let telemetry = SessionTelemetry::attach(&mut session, 8).unwrap();
    let private = b"private-output\x1b]2;private-title\x07\x1b]7;file:///private-path\x07";
    session.feed(private).unwrap();
    assert_eq!(
        telemetry.metrics().events.output_bytes,
        private.len() as u64
    );
    assert_eq!(telemetry.metrics().latency.output_service.samples, 1);
    assert_eq!(*primary_bytes.borrow(), private.len());
    let report = session.metrics().unwrap();
    assert_eq!(report.io.ingested_bytes, private.len() as u64);
    let json = serde_json::to_string(&(report, telemetry.metrics(), telemetry.trace())).unwrap();
    assert!(!json.contains("private-"));
    assert!(!json.contains(&session.id().to_string()));
    let retained = telemetry.recorder.clone();
    drop(telemetry);
    session.feed(b"not observed").unwrap();
    assert_eq!(
        retained.borrow().metrics().events.output_bytes,
        private.len() as u64
    );
    assert!(session.is_streaming());
}

#[test]
fn scheduler_aggregates_current_sessions_and_retains_lifetime_service() {
    let mut scheduler = Scheduler::default();
    let mut first = Session::replay(SessionOptions::default()).unwrap();
    first.feed(b"secret-first").unwrap();
    let first_id = scheduler.insert(first).unwrap();
    let mut second = Session::replay(SessionOptions::default()).unwrap();
    second.feed(b"other").unwrap();
    scheduler.insert(second).unwrap();
    scheduler.service();
    let before = scheduler.metrics().unwrap();
    assert_eq!(before.sessions, 2);
    assert_eq!(before.io.ingested_bytes, 17);
    assert_eq!(before.scheduling.turns, 2);
    assert!(before.resources.accounted_bytes >= before.resources.native_page_resident_bytes);
    scheduler.remove(first_id).unwrap();
    let after = scheduler.metrics().unwrap();
    assert_eq!(after.sessions, 1);
    assert_eq!(after.io.ingested_bytes, 5);
    assert_eq!(after.scheduling.turns, before.scheduling.turns);
    let json = serde_json::to_string(&after).unwrap();
    assert!(!json.contains("secret-first"));
    assert!(!json.contains(&first_id.to_string()));
}

#[cfg(feature = "pty")]
#[test]
fn input_probe_records_delivery_once_after_notification() {
    use std::{
        process::Command,
        sync::{Arc, mpsc},
    };
    let mut command = Command::new("/bin/sh");
    command.args(["-c", "read -r line"]);
    let mut session = Session::spawn_command(SessionOptions::default(), command).unwrap();
    let (sender, receiver) = mpsc::channel();
    session.set_waker(Arc::new(move || {
        let _ = sender.send(());
    }));
    let started = Instant::now();
    let receipt = session.send_with_receipt(b"private-input\n").unwrap();
    let mut probe = InputLatency::new(&session, receipt, started).unwrap();
    let mut telemetry = Telemetry::new(2).unwrap();
    let deadline = Instant::now() + Duration::from_secs(2);
    while probe.observe(&session, &mut telemetry).unwrap() == InputDeliveryState::Pending {
        receiver
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .unwrap();
    }
    probe.observe(&session, &mut telemetry).unwrap();
    assert_eq!(telemetry.metrics().events.delivered_inputs, 1);
    assert_eq!(telemetry.metrics().latency.input_delivery.samples, 1);
    let json = serde_json::to_string(&(telemetry.metrics(), telemetry.trace())).unwrap();
    assert!(!json.contains("private-input"));
    assert!(!json.contains(&receipt.session_id.to_string()));
}
