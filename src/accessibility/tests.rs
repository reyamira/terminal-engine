use super::*;
use crate::SessionOptions;
use accesskit::{Action, ActionData, ActionRequest, Role, TextPosition, TextSelection, TreeId};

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

#[test]
fn native_unicode_wrap_semantics_and_navigation() {
    let mut owner = session(8, 4);
    owner.feed("\x1b]133;A\x07$ \x1b]133;B\x07echo 界e\u{301}XYZ\x1b]133;C\x07\r\nout\r\n\x1b]133;D;0\x07\x1b]133;A\x07$ \x1b]133;B\x07".as_bytes()).unwrap();
    let snapshot = AccessibilitySnapshot::from_session(&owner).unwrap();
    assert_eq!(snapshot.text, "$ echo 界e\u{301}XYZ\nout\n$ ");
    assert_eq!(snapshot.lines.len(), 3);
    assert_eq!(
        &snapshot.text[snapshot.lines[0].range.clone()],
        "$ echo 界e\u{301}XYZ\n"
    );
    assert_eq!(
        snapshot
            .regions
            .iter()
            .filter(|region| region.kind == RegionKind::Prompt)
            .count(),
        2
    );
    let command = snapshot
        .navigate(
            snapshot.position(0).unwrap(),
            NavigationUnit::Region(RegionKind::Command),
            Direction::Next,
        )
        .unwrap()
        .unwrap();
    assert_eq!(command.byte_offset(), 2);
    let wide = snapshot
        .cells
        .iter()
        .find(|cell| &snapshot.text[cell.range.clone()] == "界")
        .unwrap();
    assert_eq!(wide.width, 2);
    assert_eq!(
        snapshot.cell_position(CellPoint {
            row: wide.point.row,
            column: wide.point.column + 1
        }),
        snapshot.cell_position(wide.point)
    );
    let combining = snapshot.text.find("e\u{301}").unwrap();
    assert!(snapshot.position(combining + 1).is_err());
    assert_eq!(
        snapshot
            .navigate(
                snapshot.position(combining).unwrap(),
                NavigationUnit::Grapheme,
                Direction::Next
            )
            .unwrap()
            .unwrap()
            .byte_offset(),
        combining + "e\u{301}".len()
    );
}

#[test]
fn selection_is_native_independent_and_revision_bound() {
    let mut owner = session(6, 2);
    owner
        .feed("abc界e\u{301}XYZ\r\nend\r\nprompt".as_bytes())
        .unwrap();
    let mut view = owner.view().unwrap();
    let snapshot = AccessibilitySnapshot::view_rows(&view, 0, 2).unwrap();
    assert!(!snapshot.lines[0].continues_after);
    let start = snapshot
        .position(snapshot.text.find('界').unwrap())
        .unwrap();
    let end = snapshot.position(snapshot.text.len()).unwrap();
    snapshot.select_view(&mut view, start, end).unwrap();
    assert_eq!(view.selection_text().unwrap(), "界e\u{301}XYZ");
    assert_eq!(owner.selection_text().unwrap(), "");
    assert_eq!(
        snapshot
            .select_view(&mut view, start, end)
            .unwrap_err()
            .kind(),
        ErrorKind::Rejected
    );
    let selected = AccessibilitySnapshot::from_view(&view).unwrap();
    assert_eq!(selected.selection.unwrap().text, "界e\u{301}XYZ");
    let fresh = AccessibilitySnapshot::from_view(&view).unwrap();
    let caret = fresh.position(0).unwrap();
    owner.feed(b"!").unwrap();
    assert_eq!(
        fresh
            .select_view(&mut view, caret, caret)
            .unwrap_err()
            .kind(),
        ErrorKind::Rejected
    );
    let foreign = AccessibilitySnapshot::from_session(&owner).unwrap();
    assert_eq!(
        foreign.text_between(caret, caret).unwrap_err().kind(),
        ErrorKind::Rejected
    );
}

#[test]
fn pages_preserve_partial_lines_and_alternate_screen_identity() {
    let mut owner = session(5, 2);
    owner.feed(b"abcdefghijk\r\nend").unwrap();
    let page = AccessibilitySnapshot::session_rows(&owner, 1, 1).unwrap();
    assert_eq!(page.text, "fghij");
    assert!(page.lines[0].continues_before);
    assert!(page.lines[0].continues_after);
    assert_eq!(
        AccessibilitySnapshot::session_rows(&owner, 0, 0)
            .unwrap_err()
            .kind(),
        ErrorKind::InvalidInput
    );
    let old = AccessibilitySnapshot::from_session(&owner).unwrap();
    let old_position = old.position(0).unwrap();
    owner.feed(b"\x1b[?1049halternate").unwrap();
    assert!(
        AccessibilitySnapshot::from_session(&owner)
            .unwrap()
            .alternate_screen
    );
    assert_eq!(
        old.select_session(&mut owner, old_position, old_position)
            .unwrap_err()
            .kind(),
        ErrorKind::Rejected
    );
}

#[test]
fn accesskit_emits_native_text_and_rejects_removed_nodes_and_queued_actions() {
    let mut owner = session(12, 2);
    owner.feed("A界e\u{301}".as_bytes()).unwrap();
    let snapshot = AccessibilitySnapshot::from_session(&owner).unwrap();
    let mut tree = AccessKitTree::new();
    let update = tree.full_update(&snapshot).unwrap();
    let (id, run) = update
        .nodes
        .iter()
        .find(|(_, node)| node.role() == Role::TextRun)
        .unwrap();
    assert_eq!(run.value(), Some("A界e\u{301}\n"));
    assert_eq!(run.character_lengths(), &[1, 3, 3, 1]);
    let request = ActionRequest {
        action: Action::SetTextSelection,
        target_tree: TreeId::ROOT,
        target_node: update.focus,
        data: Some(ActionData::SetTextSelection(TextSelection {
            anchor: TextPosition {
                node: *id,
                character_index: 1,
            },
            focus: TextPosition {
                node: *id,
                character_index: 3,
            },
        })),
    };
    let selection = tree.selection_action(&request).unwrap().unwrap();
    snapshot
        .select_session(&mut owner, selection.anchor, selection.focus)
        .unwrap();
    assert_eq!(owner.selection_text().unwrap(), "界e\u{301}");
    let fresh = AccessibilitySnapshot::from_session(&owner).unwrap();
    tree.update(&fresh).unwrap();
    assert_eq!(
        tree.selection_action(&request).unwrap_err().kind(),
        ErrorKind::Rejected
    );
    assert_eq!(
        snapshot
            .select_session(&mut owner, selection.anchor, selection.focus)
            .unwrap_err()
            .kind(),
        ErrorKind::Rejected
    );
    assert!(tree.update(&fresh).unwrap().nodes.is_empty());
    assert!(!tree.full_update(&fresh).unwrap().nodes.is_empty());
}

#[test]
fn page_positions_and_accesskit_carets_stay_bound_to_their_content() {
    let mut owner = session(8, 2);
    owner.feed(b"first\r\nsecond\r\n").unwrap();
    let first = AccessibilitySnapshot::session_rows(&owner, 0, 1).unwrap();
    let second = AccessibilitySnapshot::session_rows(&owner, 1, 1).unwrap();
    let position = first.position(0).unwrap();
    assert_eq!(
        second.text_between(position, position).unwrap_err().kind(),
        ErrorKind::Rejected
    );
    let mut tree = AccessKitTree::new();
    tree.update(&first).unwrap();
    let update = tree.update(&second).unwrap();
    assert!(!update.nodes.is_empty());
    let live = AccessibilitySnapshot::from_session(&owner).unwrap();
    let update = tree.update(&live).unwrap();
    let root = update
        .nodes
        .iter()
        .find(|(id, _)| *id == update.focus)
        .unwrap();
    let caret = root.1.text_selection().unwrap().focus;
    let run = update
        .nodes
        .iter()
        .find(|(id, _)| *id == caret.node)
        .unwrap();
    assert_eq!(run.1.value(), Some(""));
    assert_eq!(caret.character_index, 0);
}

#[test]
fn accesskit_keeps_long_native_graphemes_readable() {
    let mut owner = session(8, 1);
    let text = format!("\u{1f600}{}", "\u{1d185}".repeat(63));
    owner.feed(text.as_bytes()).unwrap();
    let snapshot = AccessibilitySnapshot::from_session(&owner).unwrap();
    assert_eq!(snapshot.text, text);
    assert_eq!(snapshot.cells.len(), 1);
    let mut tree = AccessKitTree::new();
    let update = tree.update(&snapshot).unwrap();
    let run = update
        .nodes
        .iter()
        .find(|(_, node)| node.role() == Role::TextRun)
        .unwrap();
    assert_eq!(run.1.value(), Some(text.as_str()));
    assert_eq!(
        run.1
            .character_lengths()
            .iter()
            .map(|length| usize::from(*length))
            .sum::<usize>(),
        text.len()
    );
}
