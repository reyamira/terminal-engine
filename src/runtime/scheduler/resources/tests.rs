use super::*;
use crate::{SchedulerConfig, SessionOptions};

fn assert_allowances_survive_mutation(session: Session) {
    let output_supported = session.output_buffer_stats().is_some();
    let mut scheduler = Scheduler::new(SchedulerConfig {
        resources: ResourcePolicy {
            scrollback_bytes: Some(1000),
            image_bytes: Some(100),
            inactive_scrollback_bytes: Some(400),
            inactive_image_bytes_per_screen: Some(10),
            output_buffer_bytes: NonZeroUsize::new(64),
            idle_compression_after: None,
        },
        ..Default::default()
    });
    let id = scheduler.insert(session).unwrap();
    let mut requested = SessionResourceLimits {
        scrollback_bytes: Some(4000),
        scrollback_lines: Some(100),
        image_bytes_per_screen: 1000,
        output_buffer_bytes: NonZeroUsize::new(512),
    };
    scheduler
        .set_session_resource_limits(id, requested)
        .unwrap();
    scheduler.set_session_active(id, false).unwrap();
    scheduler.with_session(id, |session| {
        if output_supported {
            session.set_preedit("composing").unwrap();
        } else {
            session.feed(b"host output").unwrap();
        }
    });
    assert_eq!(
        scheduler.diagnostics().unwrap().sessions[0].requested,
        requested
    );

    for field in 0..4 {
        scheduler.with_session(id, |session| {
            let mut limits = session.resource_limits().unwrap();
            match field {
                0 => limits.scrollback_lines = None,
                1 => limits.image_bytes_per_screen = 20,
                2 => limits.scrollback_bytes = Some(8000),
                _ => limits.output_buffer_bytes = NonZeroUsize::new(256),
            }
            session.set_resource_limits(limits).unwrap();
        });
        match field {
            0 => requested.scrollback_lines = None,
            1 => requested.image_bytes_per_screen = 20,
            2 => requested.scrollback_bytes = Some(8000),
            _ if output_supported => requested.output_buffer_bytes = NonZeroUsize::new(256),
            _ => {}
        }
        let report = scheduler.diagnostics().unwrap();
        assert_eq!(report.sessions[0].requested, requested);
        // A direct mutation must not bypass the inactive or shared restrictions.
        assert_eq!(report.sessions[0].applied.scrollback_bytes, Some(400));
        assert_eq!(report.sessions[0].applied.image_bytes_per_screen, 10);
        assert_eq!(
            report.sessions[0].applied.output_buffer_bytes,
            output_supported.then(|| NonZeroUsize::new(64).unwrap())
        );
    }

    scheduler.set_session_active(id, true).unwrap();
    let limits = scheduler.session(id).unwrap().resource_limits().unwrap();
    assert_eq!(limits.scrollback_bytes, Some(1000));
    assert_eq!(limits.image_bytes_per_screen, 20);
    scheduler
        .set_resource_policy(ResourcePolicy::default())
        .unwrap();
    let mut expected = requested;
    if !output_supported {
        expected.output_buffer_bytes = None;
    }
    assert_eq!(
        scheduler.session(id).unwrap().resource_limits().unwrap(),
        expected
    );
    assert_eq!(
        scheduler.diagnostics().unwrap().sessions[0].requested,
        requested
    );
}

#[test]
fn replay_and_attached_allowances_survive_individual_mutations() {
    struct Host;
    impl std::io::Write for Host {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            Ok(bytes.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    impl crate::HostTransport for Host {
        fn resize(&mut self, _: crate::PtySize) -> std::io::Result<()> {
            Ok(())
        }
    }
    assert_allowances_survive_mutation(Session::replay(SessionOptions::default()).unwrap());
    assert_allowances_survive_mutation(Session::attach(SessionOptions::default(), Host).unwrap());
}

#[cfg(feature = "pty")]
#[test]
fn owned_allowances_survive_individual_mutations() {
    let mut command = std::process::Command::new("/bin/sh");
    command.args(["-c", "exit 0"]);
    assert_allowances_survive_mutation(
        Session::spawn_command(SessionOptions::default(), command).unwrap(),
    );
}

#[test]
fn shared_native_caps_redistribute_and_restore_host_allowances() {
    let mut scheduler = Scheduler::new(SchedulerConfig {
        resources: ResourcePolicy {
            scrollback_bytes: Some(1000),
            image_bytes: Some(100),
            ..Default::default()
        },
        ..Default::default()
    });
    let small = scheduler
        .insert(
            Session::replay(SessionOptions {
                scrollback_max_bytes: Some(100),
                image_storage_limit: 10,
                ..Default::default()
            })
            .unwrap(),
        )
        .unwrap();
    let large = scheduler
        .insert(Session::replay(SessionOptions::default()).unwrap())
        .unwrap();
    let a = scheduler.session(small).unwrap().resource_limits().unwrap();
    let b = scheduler.session(large).unwrap().resource_limits().unwrap();
    assert_eq!(
        (a.scrollback_bytes, b.scrollback_bytes),
        (Some(100), Some(900))
    );
    assert_eq!(
        (a.image_bytes_per_screen, b.image_bytes_per_screen),
        (10, 40)
    );
    scheduler.remove(small).unwrap();
    let limits = scheduler.session(large).unwrap().resource_limits().unwrap();
    assert_eq!(limits.scrollback_bytes, Some(1000));
    assert_eq!(limits.image_bytes_per_screen, 50);
    scheduler
        .set_resource_policy(ResourcePolicy::default())
        .unwrap();
    assert_eq!(
        scheduler
            .session(large)
            .unwrap()
            .resource_limits()
            .unwrap()
            .scrollback_bytes,
        None
    );
}

#[test]
fn inactive_caps_prune_history_without_stopping_output_service() {
    let mut scheduler = Scheduler::new(SchedulerConfig {
        resources: ResourcePolicy {
            inactive_scrollback_bytes: Some(0),
            inactive_image_bytes_per_screen: Some(0),
            idle_compression_after: Some(Duration::ZERO),
            ..Default::default()
        },
        ..Default::default()
    });
    let mut session = Session::replay(SessionOptions {
        columns: 8,
        rows: 2,
        ..Default::default()
    })
    .unwrap();
    session.feed(b"\x1b[?25lold\r\nhistory\r\ncurrent").unwrap();
    let id = scheduler.insert(session).unwrap();
    scheduler.set_session_active(id, false).unwrap();
    assert_eq!(scheduler.session(id).unwrap().info().scrollback_rows, 0);
    scheduler.with_session(id, |session| session.feed(b"\r\nnew").unwrap());
    let updates = scheduler.service();
    assert!(updates.iter().all(|update| update.error.is_none()));
    assert!(
        scheduler
            .session(id)
            .unwrap()
            .read("screen", "plain")
            .unwrap()
            .contains("new")
    );
    let report = scheduler.diagnostics().unwrap();
    assert_eq!(report.inactive_sessions, 1);
    assert_eq!(
        report.sessions[0].throughput.ingested_bytes,
        b"\x1b[?25lold\r\nhistory\r\ncurrent\r\nnew".len() as u64
    );
    assert!(!scheduler.wait(Some(Duration::ZERO)));
    scheduler.set_session_active(id, true).unwrap();
    assert_eq!(
        scheduler
            .session(id)
            .unwrap()
            .resource_limits()
            .unwrap()
            .scrollback_bytes,
        None
    );
}
#[test]
fn fair_shares_never_exceed_budget_or_host_caps() {
    fn shares(caps: &[u64], budget: u64) -> Vec<u64> {
        let mut limits: Vec<_> = caps
            .iter()
            .enumerate()
            .map(|(index, &cap)| {
                (
                    SessionId(uuid::Uuid::from_u128(index as u128)),
                    SessionResourceLimits {
                        image_bytes_per_screen: cap,
                        ..Default::default()
                    },
                )
            })
            .collect();
        distribute_budget(
            &mut limits,
            budget,
            |limits| limits.image_bytes_per_screen,
            |limits, share| limits.image_bytes_per_screen = share,
        );
        limits.sort_unstable_by_key(|(id, _)| *id);
        limits
            .iter()
            .map(|(_, limits)| limits.image_bytes_per_screen)
            .collect()
    }
    assert_eq!(shares(&[0, 2, u64::MAX], 10), [0, 2, 8]);
    assert_eq!(shares(&[u64::MAX, u64::MAX], 1), [1, 0]);
    assert_eq!(
        shares(&[u64::MAX, u64::MAX], u64::MAX),
        [u64::MAX / 2 + 1, u64::MAX / 2]
    );
    assert!(shares(&[], 1).is_empty());
}

#[test]
fn pressure_events_rebalance_and_restore_requested_allowances() -> Result<()> {
    let mut scheduler = Scheduler::new(SchedulerConfig {
        resources: ResourcePolicy {
            scrollback_bytes: Some(4096),
            image_bytes: Some(1024),
            ..Default::default()
        },
        ..Default::default()
    });
    let first = scheduler.insert(Session::replay(SessionOptions::default())?)?;
    let second = scheduler.insert(Session::replay(SessionOptions::default())?)?;
    for id in [first, second] {
        scheduler.set_session_resource_limits(
            id,
            SessionResourceLimits {
                scrollback_bytes: Some(4096),
                image_bytes_per_screen: 1024,
                ..scheduler.session(id).unwrap().resource_limits()?
            },
        )?;
    }
    for event in 0..128 {
        let (pressure, scrollback, image) = if event % 2 == 0 {
            (HostMemoryPressure::Critical, 512, 64)
        } else {
            (HostMemoryPressure::Normal, 2048, 256)
        };
        scheduler.set_memory_pressure(pressure)?;
        for id in [first, second] {
            let applied = scheduler.session(id).unwrap().resource_limits()?;
            assert_eq!(applied.scrollback_bytes, Some(scrollback));
            assert_eq!(applied.image_bytes_per_screen, image);
        }
        assert!(scheduler.diagnostics()?.sessions.iter().all(|session| {
            session.requested.scrollback_bytes == Some(4096)
                && session.requested.image_bytes_per_screen == 1024
        }));
    }
    scheduler.set_resource_policy(ResourcePolicy::default())?;
    assert_eq!(
        scheduler
            .session(first)
            .unwrap()
            .resource_limits()?
            .scrollback_bytes,
        Some(4096)
    );
    Ok(())
}
