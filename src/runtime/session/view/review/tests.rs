use super::*;
use crate::{ErrorKind, Session, SessionOptions};

fn session(columns: u32, rows: u32) -> Session {
    Session::replay(SessionOptions {
        columns,
        rows,
        cell_width: 1,
        cell_height: 1,
        ..SessionOptions::default()
    })
    .unwrap()
}

fn selection(start: (u16, u32), end: (u16, u32), rectangle: bool) -> ReviewSelection {
    ReviewSelection {
        start: ReviewPoint {
            column: start.0,
            row: start.1,
        },
        end: ReviewPoint {
            column: end.0,
            row: end.1,
        },
        rectangle,
    }
}

fn finish_search(view: &mut View) -> ReviewSnapshot {
    for _ in 0..256 {
        let snapshot = view.review().unwrap();
        if snapshot.search.progress == ReviewSearchProgress::Complete {
            return snapshot;
        }
    }
    panic!("small search did not complete");
}

#[test]
fn stale_coordinates_and_invalid_endpoints_preserve_selection() {
    let mut owner = session(8, 2);
    owner.feed(b"first\r\nsecond").unwrap();
    let mut view = owner.view().unwrap();
    let revision = view.review().unwrap().revision;
    view.review_set_selection(revision, Some(selection((0, 0), (4, 0), false)))
        .unwrap();
    assert!(
        view.review_set_selection(revision, Some(selection((0, 0), (99, 0), false)))
            .is_err()
    );
    assert_eq!(
        view.review_copy_selection().unwrap().as_deref(),
        Some("first")
    );
    owner.feed(b"\r\nthird").unwrap();
    assert_eq!(
        view.review_set_selection(revision, None)
            .unwrap_err()
            .kind(),
        ErrorKind::Rejected
    );
    assert_eq!(
        view.review_seek(revision, 0).unwrap_err().kind(),
        ErrorKind::Rejected
    );
    assert_eq!(
        view.review_copy_selection().unwrap().as_deref(),
        Some("first")
    );
}

#[test]
fn native_copy_preserves_rectangles_wide_tails_and_hard_breaks() {
    let mut owner = session(8, 2);
    owner.feed("A界BC\r\nD界EF".as_bytes()).unwrap();
    let mut view = owner.view().unwrap();
    let revision = view.review().unwrap().revision;
    for (range, expected) in [
        (selection((2, 0), (2, 0), false), "界"),
        (selection((1, 0), (2, 1), true), "界\n界"),
        (selection((4, 1), (0, 0), false), "A界BC\nD界EF"),
    ] {
        view.review_set_selection(revision, Some(range)).unwrap();
        assert_eq!(
            view.review_copy_selection().unwrap().as_deref(),
            Some(expected)
        );
    }
    assert_eq!(owner.selection_text().unwrap(), "");
    assert_eq!(view.selection_text().unwrap(), "");
}

#[test]
fn review_tracks_reflow_and_discards_switched_or_evicted_anchors() {
    let mut owner = session(8, 2);
    owner.feed(b"abcdefghijk\r\nnext\r\nprompt").unwrap();
    let mut view = owner.view().unwrap();
    let revision = view.review().unwrap().revision;
    view.review_seek(revision, 0).unwrap();
    view.review_set_selection(revision, Some(selection((2, 0), (2, 1), false)))
        .unwrap();
    owner.resize(5, 2, 1, 1).unwrap();
    assert_eq!(
        view.review_copy_selection().unwrap().as_deref(),
        Some("cdefghijk")
    );
    assert!(!view.review().unwrap().history_lost);
    owner.feed(b"\x1b[?1049halternate").unwrap();
    assert_eq!(view.review_copy_selection().unwrap(), None);
    assert!(view.review().unwrap().history_lost);
    owner.feed(b"\x1b[?1049l").unwrap();
    view.review_seek(view.revision(), 0).unwrap();
    owner.feed(b"\x1b[3J").unwrap();
    assert!(view.review().unwrap().history_lost);
    view.review_follow_live().unwrap();
    assert!(!view.review().unwrap().history_lost);

    let mut limited = Session::replay(SessionOptions {
        columns: 160,
        rows: 2,
        scrollback_max_lines: Some(3),
        ..SessionOptions::default()
    })
    .unwrap();
    limited.feed(b"old\r\none\r\ntwo").unwrap();
    let mut view = limited.view().unwrap();
    view.review_seek(view.revision(), 0).unwrap();
    view.review_set_selection(view.revision(), Some(selection((0, 0), (2, 0), false)))
        .unwrap();
    limited.feed(&b"\r\nnew".repeat(1_024)).unwrap();
    assert_eq!(view.review_copy_selection().unwrap(), None);
    assert!(view.review().unwrap().history_lost);
}

#[test]
fn review_search_navigates_wrapped_graphemes_without_moving_viewport() {
    let mut owner = session(6, 2);
    owner
        .feed("abc界e\u{301}XYZ\r\nend\r\nprompt".as_bytes())
        .unwrap();
    let mut view = owner.view().unwrap();
    let owner_revision = owner.revision();
    let viewport = view
        .read(crate::ReadScope::Viewport, crate::ReadFormat::Plain)
        .unwrap();
    view.review_set_needle("界e\u{301}XYZ").unwrap();
    assert_eq!(finish_search(&mut view).search.total_matches, 1);
    view.review_navigate_match(true).unwrap();
    let review = view.review().unwrap();
    assert_eq!(review.rows[0].text(), "abc界e\u{301}");
    assert!(review.rows[0].wrapped);
    assert_eq!(
        review.rows[0]
            .cells
            .iter()
            .find(|cell| cell.column == 3)
            .unwrap()
            .width,
        2
    );
    assert_eq!(
        view.review_copy_selection().unwrap().as_deref(),
        Some("界e\u{301}XYZ")
    );
    assert_eq!(review.search.selected_index, Some(0));
    assert_eq!(
        view.review_matches().unwrap(),
        vec![review.search.selected_match.unwrap()]
    );
    assert_eq!(
        view.read(crate::ReadScope::Viewport, crate::ReadFormat::Plain)
            .unwrap(),
        viewport
    );
    assert_eq!(owner.revision(), owner_revision);

    view.review_set_needle("MATCH").unwrap();
    owner.feed(b"\r\nold Match\r\nnew match").unwrap();
    assert_eq!(finish_search(&mut view).search.total_matches, 2);
    for index in [0, 1, 0] {
        view.review_navigate_match(true).unwrap();
        assert_eq!(view.review().unwrap().search.selected_index, Some(index));
    }
    view.review_navigate_match(false).unwrap();
    assert_eq!(view.review().unwrap().search.selected_index, Some(1));
    view.review_set_needle("").unwrap();
    assert_eq!(view.review().unwrap().search.total_matches, 0);
}

#[test]
fn bounded_search_continues_and_review_handles_survive_owner_drop_and_rebind() {
    let mut owner = session(80, 2);
    owner.feed(&b"hit\r\n".repeat(5_000)).unwrap();
    assert_eq!(owner.info().scrollback_rows, 4_999, "source history");
    let mut view = owner.view().unwrap();
    assert_eq!(view.scrollback_rows().unwrap(), 4_999, "replica history");
    let mut other = owner.view().unwrap();
    view.review_set_needle("hit").unwrap();
    let first = view.review().unwrap();
    assert_ne!(first.search.progress, ReviewSearchProgress::Complete);
    let complete = finish_search(&mut view);
    assert_eq!(view.scrollback_rows().unwrap(), 4_999, "detached history");
    assert_eq!(complete.search.total_matches, 5_000);
    view.review_seek(complete.revision, 0).unwrap();
    view.review_set_selection(complete.revision, Some(selection((0, 0), (2, 0), false)))
        .unwrap();
    drop(owner);
    other.review_scroll(i64::MIN).unwrap();
    assert_eq!(
        view.review_copy_selection().unwrap().as_deref(),
        Some("hit")
    );
    let mut replacement = session(8, 2);
    replacement.feed(b"new").unwrap();
    view.bind(&replacement).unwrap();
    assert_eq!(view.review_copy_selection().unwrap(), None);
    assert!(view.review().unwrap().following_live);
    assert_eq!(view.review().unwrap().search.total_matches, 0);
    assert!(view.review_set_selection(complete.revision, None).is_err());
    assert_eq!(other.review().unwrap().rows[0].text(), "hit");
}
