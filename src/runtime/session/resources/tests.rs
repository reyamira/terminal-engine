use super::frame_capacity_bytes;
use crate::{Session, SessionOptions};
#[cfg(feature = "recording")]
use std::{mem::size_of, time::Duration};

#[test]
fn memory_accounts_both_screens_and_does_not_double_count_compression() {
    let mut session = Session::replay(SessionOptions {
        columns: 8,
        rows: 2,
        ..Default::default()
    })
    .unwrap();
    session
        .feed(b"primary\r\nhistory\r\nthird\x1b[?1049halternate")
        .unwrap();
    let usage = session.memory_usage().unwrap();
    assert!(usage.primary.pages > 0);
    assert!(usage.alternate.pages > 0);
    assert_eq!(
        usage.native_page_resident_bytes(),
        usage.primary.page_resident_bytes + usage.alternate.page_resident_bytes
    );
    assert_eq!(
        usage.accounted_bytes(),
        usage.native_page_resident_bytes()
            + usage.native_image_bytes()
            + usage.accounted_rust_capacity_bytes as u64
    );
    assert!(usage.output.is_none());
    assert_eq!(
        session.throughput().ingested_bytes,
        b"primary\r\nhistory\r\nthird\x1b[?1049halternate".len() as u64
    );
}

#[test]
fn views_count_shared_frames_once_and_release_independent_frames_on_drop() {
    let mut session = Session::replay(SessionOptions {
        columns: 80,
        rows: 2,
        ..Default::default()
    })
    .unwrap();
    session.feed(b"first\r\nsecond\r\nthird").unwrap();
    let mut first = session.view().unwrap();
    let mut second = session.view().unwrap();
    let before = session.memory_usage().unwrap().views;
    let shared_bytes = frame_capacity_bytes(first.frame().unwrap());
    second.frame().unwrap();
    let both = session.memory_usage().unwrap();
    assert_eq!(both.views.count, 2);
    assert!(both.views.native_page_resident_bytes > 0);
    // Allow for capture metadata, but not a second copy of the frame.
    let added = both.views.accounted_rust_capacity_bytes - before.accounted_rust_capacity_bytes;
    assert!((shared_bytes..2 * shared_bytes).contains(&added));
    assert_eq!(
        both.native_page_resident_bytes(),
        both.primary.page_resident_bytes
            + both.alternate.page_resident_bytes
            + both.views.native_page_resident_bytes
    );

    second.scroll(crate::ScrollNavigation::Top).unwrap();
    let independent_bytes = frame_capacity_bytes(second.frame().unwrap());
    let detached = session.memory_usage().unwrap();
    let added =
        detached.views.accounted_rust_capacity_bytes - both.views.accounted_rust_capacity_bytes;
    assert!((independent_bytes..2 * independent_bytes).contains(&added));
    assert!(detached.views.native_page_resident_bytes > both.views.native_page_resident_bytes);
    drop(second);
    let one = session.memory_usage().unwrap();
    assert_eq!(one.views.count, 1);
    assert_eq!(
        one.views.native_page_resident_bytes,
        both.views.native_page_resident_bytes
    );
    assert!(
        detached.views.accounted_rust_capacity_bytes
            >= one.views.accounted_rust_capacity_bytes + independent_bytes
    );
    drop(first);
    let none = session.memory_usage().unwrap();
    assert_eq!(none.views.count, 0);
    assert_eq!(none.views.native_page_resident_bytes, 0);
    assert_eq!(none.views.native_image_bytes, 0);
    assert!(
        one.views.accounted_rust_capacity_bytes
            >= none.views.accounted_rust_capacity_bytes + shared_bytes
    );
}

#[test]
fn memory_counts_retained_frame_string_capacity_not_only_text_length() {
    let mut session = Session::replay(SessionOptions {
        columns: 2,
        rows: 1,
        ..Default::default()
    })
    .unwrap();
    session.frame().unwrap();
    let before = session.memory_usage().unwrap();
    let frame = &mut session.renderer.frame;
    let preedit_before = frame.preedit.capacity();
    frame.preedit.reserve(128);
    let preedit_added = frame.preedit.capacity() - preedit_before;
    let cell = &mut frame.lines[0].cells[0];
    let text_before = cell.text.capacity();
    cell.text.reserve(64);
    let text_added = cell.text.capacity() - text_before;
    let after = session.memory_usage().unwrap();
    assert_eq!(
        after.accounted_rust_capacity_bytes - before.accounted_rust_capacity_bytes,
        preedit_added + text_added
    );
}

#[cfg(feature = "recording")]
#[test]
fn active_recording_accounts_checkpoints_and_releases_capacity_when_taken() {
    let mut session = Session::replay(SessionOptions {
        columns: 8,
        rows: 2,
        ..Default::default()
    })
    .unwrap();
    let before = session.memory_usage().unwrap();
    session
        .start_recording(crate::recording::Options {
            checkpoint_interval: Duration::ZERO,
            ..Default::default()
        })
        .unwrap();
    let started = session.memory_usage().unwrap();
    assert!(started.accounted_rust_capacity_bytes > before.accounted_rust_capacity_bytes);
    session.feed(b"retained output").unwrap();
    let recording = session.memory_usage().unwrap();
    let retained = session
        .effects
        .borrow()
        .recording
        .as_ref()
        .unwrap()
        .heap_capacity_bytes()
        + size_of::<crate::recording::SessionRecorder>();
    assert!(recording.accounted_rust_capacity_bytes > started.accounted_rust_capacity_bytes);
    let timeline = session.stop_recording().unwrap();
    assert!(timeline.checkpoints().len() >= 2);
    let stopped = session.memory_usage().unwrap();
    assert_eq!(
        recording.accounted_rust_capacity_bytes - stopped.accounted_rust_capacity_bytes,
        retained
    );
}

#[test]
fn disabling_history_uses_native_pruning_and_preserves_screen() {
    let mut session = Session::replay(SessionOptions {
        columns: 8,
        rows: 2,
        ..Default::default()
    })
    .unwrap();
    session.feed(b"old\r\nolder\r\ncurrent").unwrap();
    assert!(session.info().scrollback_rows > 0);
    let mut limits = session.resource_limits().unwrap();
    limits.scrollback_bytes = Some(0);
    limits.image_bytes_per_screen = 0;
    session.set_resource_limits(limits).unwrap();
    assert_eq!(session.info().scrollback_rows, 0);
    assert!(session.read("screen", "plain").unwrap().contains("current"));
    assert_eq!(session.resource_limits().unwrap().scrollback_bytes, Some(0));
    assert_eq!(session.resource_limits().unwrap().image_bytes_per_screen, 0);
}

#[test]
fn image_accounting_and_disable_cover_both_native_screens() {
    let mut session = Session::replay(SessionOptions::default()).unwrap();
    session
        .feed(b"\x1b_Ga=t,f=24,s=1,v=1,i=1,q=2;AQID\x1b\\")
        .unwrap();
    session
        .feed(b"\x1b[?1049h\x1b_Ga=t,f=24,s=1,v=1,i=2,q=2;BAUG\x1b\\")
        .unwrap();
    let _view = session.view().unwrap();
    let memory = session.memory_usage().unwrap();
    assert_eq!(memory.primary.image_bytes, 3);
    assert_eq!(memory.alternate.image_bytes, 3);
    assert_eq!(memory.views.native_image_bytes, 6);
    assert_eq!(memory.native_image_bytes(), 12);
    let mut limits = session.resource_limits().unwrap();
    limits.image_bytes_per_screen = 0;
    session.set_resource_limits(limits).unwrap();
    assert_eq!(session.memory_usage().unwrap().native_image_bytes(), 0);
    session.feed(b"\x1b[?1049l").unwrap();
    assert_eq!(session.resource_limits().unwrap().image_bytes_per_screen, 0);
}
