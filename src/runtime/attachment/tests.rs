use super::*;

fn registry() -> (AttachmentRegistry<&'static str, &'static str>, SessionId) {
    let id = SessionId(Uuid::new_v4());
    let mut registry = AttachmentRegistry::new(NonZeroUsize::new(2).unwrap());
    registry.insert(id, "initial");
    (registry, id)
}

#[test]
fn readers_cannot_displace_writer_and_disconnected_handles_stay_invalid() {
    let (mut host, id) = registry();
    let first = host.attach(id).unwrap();
    let observer = host.attach(id).unwrap();
    let lease = host.claim_writer(&first).unwrap();
    assert_eq!(
        host.claim_writer(&observer),
        Err(AttachmentError::WriterOwned)
    );
    host.disconnect(&observer).unwrap();
    assert_eq!(host.validate_writer(&lease), Ok(id));
    assert_eq!(
        host.claim_writer(&observer),
        Err(AttachmentError::StaleAttachment)
    );
    host.disconnect(&first).unwrap();
    assert!(host.validate_writer(&lease).is_err());
    assert_eq!(host.state(id), Some(&"initial"));
    let reconnected = host.attach(id).unwrap();
    assert_eq!(host.validate(&first), Err(AttachmentError::StaleAttachment));
    let replacement = host.claim_writer(&reconnected).unwrap();
    assert_ne!(lease, replacement);
    assert!(host.release_writer(&lease).is_err());
    assert_eq!(host.validate_writer(&replacement), Ok(id));
}

#[test]
fn revocation_and_release_do_not_resurrect_old_capabilities() {
    let (mut host, id) = registry();
    let reader = host.attach(id).unwrap();
    let old = host.claim_writer(&reader).unwrap();
    assert_eq!(host.revoke_writer(id).unwrap(), Some(old));
    assert_eq!(
        host.validate_writer(&old),
        Err(AttachmentError::StaleWriter)
    );
    let new = host.claim_writer(&reader).unwrap();
    assert_ne!(old, new);
    assert_eq!(host.release_writer(&old), Err(AttachmentError::StaleWriter));
    host.release_writer(&new).unwrap();
    assert_eq!(
        host.validate_writer(&new),
        Err(AttachmentError::StaleWriter)
    );
    assert_eq!(host.validate(&reader), Ok(id));
}

#[test]
fn reconnect_replays_retained_updates_and_resyncs_gaps_or_new_hosts() {
    let (mut host, id) = registry();
    let reader = host.attach(id).unwrap();
    let cursor = host.cursor(&reader).unwrap();
    host.disconnect(&reader).unwrap();
    host.publish(id, "one", "one").unwrap();
    host.publish(id, "two", "two").unwrap();
    let reconnected = host.attach(id).unwrap();
    match host.sync(&reconnected, Some(cursor)).unwrap() {
        StateSync::Updates {
            updates,
            cursor: current,
        } => {
            assert_eq!(
                updates
                    .iter()
                    .map(|update| update.delta)
                    .collect::<Vec<_>>(),
                ["one", "two"]
            );
            match host.sync(&reconnected, Some(current)).unwrap() {
                StateSync::Updates { updates, .. } => assert!(updates.is_empty()),
                _ => panic!("current cursor needs no full state"),
            }
        }
        _ => panic!("retained updates must replay"),
    }
    host.publish(id, "three", "three").unwrap();
    assert!(matches!(
        host.sync(&reconnected, Some(cursor)).unwrap(),
        StateSync::Full {
            state: &"three",
            ..
        }
    ));
    let mut restarted = AttachmentRegistry::<_, &str>::new(NonZeroUsize::new(2).unwrap());
    restarted.insert(id, "restarted");
    let replacement = restarted.attach(id).unwrap();
    assert!(restarted.validate(&reconnected).is_err());
    assert!(matches!(
        restarted.sync(&replacement, Some(cursor)).unwrap(),
        StateSync::Full {
            state: &"restarted",
            ..
        }
    ));
    restarted.insert(id, "replaced");
    assert!(restarted.validate(&replacement).is_err());
    let replacement = restarted.attach(id).unwrap();
    assert!(matches!(
        restarted.sync(&replacement, Some(cursor)).unwrap(),
        StateSync::Full {
            state: &"replaced",
            ..
        }
    ));
}

#[test]
fn weighted_history_pruning_and_foreign_cursors_require_full_current_state() {
    let (mut host, id) = registry();
    let reader = host.attach(id).unwrap();
    let cursor = host.cursor(&reader).unwrap();
    host.publish(id, "large", "too large").unwrap();
    host.limit_history(id, 2, |delta| delta.len()).unwrap();
    assert!(matches!(
        host.sync(&reader, Some(cursor)).unwrap(),
        StateSync::Full {
            state: &"large",
            ..
        }
    ));
    let current = host.cursor(&reader).unwrap();
    assert!(
        matches!(host.sync(&reader, Some(current)).unwrap(), StateSync::Updates { updates, .. } if updates.is_empty())
    );
    let other = SessionId(Uuid::new_v4());
    host.insert(other, "private");
    let other_reader = host.attach(other).unwrap();
    let foreign_cursor = host.cursor(&other_reader).unwrap();
    assert!(matches!(
        host.sync(&reader, Some(foreign_cursor)).unwrap(),
        StateSync::Full {
            state: &"large",
            ..
        }
    ));
    host.publish(id, "next", "ok").unwrap();
    host.limit_history(id, 2, |delta| delta.len()).unwrap();
    assert!(
        matches!(host.sync(&reader, Some(current)).unwrap(), StateSync::Updates { updates, .. } if updates[0].delta == "ok")
    );
}
