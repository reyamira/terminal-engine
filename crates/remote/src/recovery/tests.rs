use super::*;
use crate::{DeliveryState, InputStatus, Uuid};

#[test]
fn invalid_limits_cannot_disable_recovery_bounds() {
    for attempts in [0, 9, usize::MAX] {
        assert!(
            Config {
                attempts,
                ..Config::default()
            }
            .validate()
            .is_err()
        );
    }
    for max_inputs in [0, 4097, usize::MAX] {
        assert!(
            Config {
                max_inputs,
                ..Config::default()
            }
            .validate()
            .is_err()
        );
    }
    for timeout in [Duration::ZERO, Duration::from_secs(301), Duration::MAX] {
        assert!(
            Config {
                timeout,
                ..Config::default()
            }
            .validate()
            .is_err()
        );
    }
    assert!(
        Config {
            backoff: Duration::from_secs(31),
            ..Config::default()
        }
        .validate()
        .is_err()
    );
}

#[test]
fn unknown_receipt_does_not_erase_acknowledged_delivery() {
    let journal = Arc::new(Inputs::new(1));
    let id = Uuid::new_v4();
    drop(journal.begin(id).unwrap());
    let session = serde_json::from_value(serde_json::json!(Uuid::new_v4())).unwrap();
    let status = InputStatus::Accepted {
        receipt: terminal_engine::InputReceipt {
            session_id: session,
            start: 4,
            end: 8,
        },
        delivery: terminal_engine::InputDelivery {
            accepted_bytes: 8,
            delivered_bytes: 8,
            state: terminal_engine::InputDeliveryState::Delivered,
        },
    };
    journal.reconcile(id, status);
    journal.reconcile(id, InputStatus::Unknown);
    let evidence = journal.snapshot();
    assert_eq!(evidence[0].state, DeliveryState::Accepted);
    assert!(matches!(
        evidence[0].receipt,
        Some(InputStatus::Accepted { .. })
    ));
    assert!(journal.unresolved().is_empty());
}
