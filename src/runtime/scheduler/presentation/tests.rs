use super::*;
use crate::SessionOptions;

fn scheduled() -> (Scheduler, PresentationSchedule) {
    let mut session = Session::replay(SessionOptions::default()).unwrap();
    session.feed(b"\x1b[?25lengine output").unwrap();
    let mut scheduler = Scheduler::default();
    let id = scheduler.insert(session).unwrap();
    scheduler.service();
    assert!(!scheduler.wait(Some(Duration::ZERO)));
    (scheduler, PresentationSchedule::new(id))
}

#[test]
fn standalone_frame_presentation_sleeps_until_output_or_renderer_deadline() {
    let (mut scheduler, mut schedule) = scheduled();
    assert!(
        scheduler
            .presentation_ready(&schedule, Instant::now())
            .unwrap()
    );
    let deadline = Instant::now() + Duration::from_secs(60);
    let text = scheduler
        .present(&mut schedule, |session| {
            session.frame()?;
            let text = session.read("screen", "plain")?;
            Ok((text, Some(deadline)))
        })
        .unwrap();
    assert!(text.contains("engine output"));
    assert!(
        !scheduler
            .presentation_ready(&schedule, deadline - Duration::from_nanos(1))
            .unwrap()
    );
    assert!(scheduler.presentation_ready(&schedule, deadline).unwrap());
    assert_eq!(
        scheduler.presentation_deadline(&schedule).unwrap(),
        Some(deadline)
    );
    for _ in 0..3 {
        scheduler
            .with_presentation(schedule.session_id(), |session| session.frame().map(|_| ()))
            .unwrap()
            .1
            .unwrap();
        assert!(
            !scheduler
                .wait_for_presentation(&schedule, Some(Duration::ZERO))
                .unwrap()
        );
        assert!(scheduler.service().is_empty());
    }
    scheduler
        .with_session(schedule.session_id(), |session| session.feed(b" updated"))
        .unwrap()
        .1
        .unwrap();
    assert!(
        scheduler
            .wait_for_presentation(&schedule, Some(Duration::ZERO))
            .unwrap()
    );
    assert!(scheduler.service().iter().any(|update| update.changed));
    scheduler
        .present(&mut schedule, |session| {
            session.frame()?;
            assert!(session.read("screen", "plain")?.contains("updated"));
            Ok(((), None))
        })
        .unwrap();
    assert!(
        !scheduler
            .wait_for_presentation(&schedule, Some(Duration::ZERO))
            .unwrap()
    );
}

#[test]
fn failed_attempts_keep_timing_and_native_events_available() {
    let (mut scheduler, mut schedule) = scheduled();
    let id = schedule.session_id();
    let cursor = scheduler.session(id).unwrap().event_cursor();
    scheduler
        .with_session(id, |session| session.feed(b"\x1b]2;engine-title\x07\x07"))
        .unwrap()
        .1
        .unwrap();
    let event_cursor = scheduler.session(id).unwrap().event_cursor();
    assert!(event_cursor > cursor);
    let due = Instant::now();
    scheduler
        .present(&mut schedule, |session| {
            session.frame()?;
            Ok(((), Some(due)))
        })
        .unwrap();
    let failure: Result<()> =
        scheduler.present(&mut schedule, |_| Err("consumer rejected frame".into()));
    assert!(failure.is_err());
    assert_eq!(schedule.next_deadline(), Some(due));
    assert!(scheduler.presentation_ready(&schedule, due).unwrap());
    assert!(
        scheduler
            .wait_for_presentation(&schedule, Some(Duration::ZERO))
            .unwrap()
    );
    assert_eq!(scheduler.session(id).unwrap().event_cursor(), event_cursor);
    assert!(
        !scheduler
            .session(id)
            .unwrap()
            .events(cursor)
            .unwrap()
            .events
            .is_empty()
    );
}

#[test]
fn replacement_and_unwind_keep_scheduler_identity_and_readiness() {
    let (mut scheduler, mut schedule) = scheduled();
    let old = schedule.session_id();
    let replacement = Session::replay(SessionOptions::default()).unwrap();
    let new = replacement.id();
    let failure: Result<()> = scheduler.present(&mut schedule, |session| {
        *session = replacement;
        Ok(((), None))
    });
    assert!(failure.is_err());
    assert!(scheduler.session(old).is_none());
    assert_eq!(scheduler.service()[0].id, new);
    assert!(
        scheduler
            .presentation_ready(&schedule, Instant::now())
            .is_err()
    );
    assert!(
        scheduler
            .wait_for_presentation(&schedule, Some(Duration::ZERO))
            .is_err()
    );
    let unwind = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        scheduler.with_presentation(new, |session| {
            session.feed(b"\x1b[?25lafter-unwind").unwrap();
            panic!("consumer panicked");
        });
    }));
    assert!(unwind.is_err());
    assert!(scheduler.wait(Some(Duration::ZERO)));
    let updates = scheduler.service();
    assert!(
        updates
            .iter()
            .any(|update| update.id == new && update.changed)
    );
    assert!(
        scheduler
            .session(new)
            .unwrap()
            .read("screen", "plain")
            .unwrap()
            .contains("after-unwind")
    );
}

#[cfg(feature = "native-offscreen")]
#[test]
fn standalone_native_gpu_presentation_retains_idle_and_sync_deadlines() -> Result<()> {
    let (mut scheduler, mut schedule) = scheduled();
    let mut gpu = libghostty_vt::offscreen::GpuRenderer::new("monospace", 12.0)?;
    scheduler
        .with_session(schedule.session_id(), |session| {
            session.resize_to_gpu(&gpu, 80, 24)
        })
        .unwrap()
        .1?;
    scheduler.service();
    let presented = scheduler.present_gpu(&mut schedule, &mut gpu, |frame| {
        let info = frame.as_ref().map(|frame| frame.info());
        if let Some(frame) = frame {
            frame.release()?;
        }
        Ok(info)
    })?;
    assert!(presented.is_some());
    assert!(!scheduler.wait_for_presentation(&schedule, Some(Duration::ZERO))?);
    scheduler
        .with_session(schedule.session_id(), |session| {
            session.feed(b"\x1b[?2026hheld")
        })
        .unwrap()
        .1?;
    scheduler.service();
    scheduler.present_gpu(&mut schedule, &mut gpu, |frame| {
        assert!(frame.is_none());
        Ok(())
    })?;
    assert!(schedule.next_deadline().is_some());
    assert!(!scheduler.wait_for_presentation(&schedule, Some(Duration::ZERO))?);
    scheduler
        .with_session(schedule.session_id(), |session| {
            session.feed(b"\x1b[?2026l")
        })
        .unwrap()
        .1?;
    scheduler.service();
    scheduler.present_gpu(&mut schedule, &mut gpu, |frame| {
        assert!(frame.is_some());
        if let Some(frame) = frame {
            frame.release()?;
        }
        Ok(())
    })?;
    assert!(schedule.next_deadline().is_none());
    Ok(())
}
