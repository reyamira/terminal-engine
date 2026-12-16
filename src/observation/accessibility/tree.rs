use super::*;
use accesskit::{
    Action, ActionData, ActionRequest, Node, NodeId, Role, TextPosition, TextSelection, TreeId,
    TreeInfo, TreeUpdate,
};

/// Revision-bound selection decoded from an AccessKit action request. Queue this
/// value, not the raw request, when the host dispatches actions asynchronously.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AccessKitSelection {
    pub anchor: AccessibilityPosition,
    pub focus: AccessibilityPosition,
}

struct Run {
    id: NodeId,
    range: Range<usize>,
    boundaries: Vec<usize>,
    row: u32,
}

/// A window-independent AccessKit tree producer. Pass updates to the host's
/// maintained AccessKit platform adapter (`update_if_active`, or equivalent).
/// Call [`Self::full_update`] for each adapter activation request.
///
/// Node IDs are never reused after a revision change. Old assistive-technology
/// requests cannot accidentally select new content at an old screen position.
/// The host must stop emitting updates while its adapter is inactive.
/// This producer describes one complete tree; use a separate adapter or graft
/// its root through AccessKit's subtree API when integrating a larger GUI.
pub struct AccessKitTree {
    root: NodeId,
    next_id: u64,
    current: Option<(SessionId, u64, u32, u32)>,
    runs: Vec<Run>,
}

impl Default for AccessKitTree {
    fn default() -> Self {
        Self::new()
    }
}

impl AccessKitTree {
    pub fn new() -> Self {
        Self {
            root: NodeId(1),
            next_id: 2,
            current: None,
            runs: Vec::new(),
        }
    }

    /// No unchanged nodes are emitted for an unchanged observer revision.
    /// Content revisions replace runs atomically, removing all old descendants.
    pub fn update(&mut self, snapshot: &AccessibilitySnapshot) -> Result<TreeUpdate> {
        if self.current
            == Some((
                snapshot.source,
                snapshot.revision,
                snapshot.first_row,
                snapshot.row_count,
            ))
        {
            return Ok(TreeUpdate {
                nodes: Vec::new(),
                tree: None,
                tree_id: TreeId::ROOT,
                focus: self.root,
            });
        }
        self.build(snapshot)
    }

    pub fn full_update(&mut self, snapshot: &AccessibilitySnapshot) -> Result<TreeUpdate> {
        self.build(snapshot)
    }

    fn build(&mut self, snapshot: &AccessibilitySnapshot) -> Result<TreeUpdate> {
        let mut nodes = Vec::new();
        let mut runs = Vec::new();
        let mut index = 0;
        while index < snapshot.cells.len() {
            let start = index;
            let first = &snapshot.cells[start];
            index += 1;
            while index < snapshot.cells.len()
                && snapshot.cells[index].point.row == first.point.row
                && snapshot.cells[index].kind == first.kind
                && snapshot.cells[index - 1].width != 0
            {
                index += 1;
            }
            let cells = &snapshot.cells[start..index];
            let range = first.range.start..cells.last().unwrap().range.end;
            let id = NodeId(self.next_id);
            self.next_id = self.next_id.checked_add(1).ok_or_else(|| {
                Error::new(ErrorKind::LimitExceeded, "AccessKit node IDs exhausted")
            })?;
            let mut lengths = Vec::with_capacity(cells.len());
            let mut boundaries = Vec::with_capacity(cells.len() + 1);
            for cell in cells {
                if let Ok(length) = u8::try_from(cell.range.len()) {
                    boundaries.push(cell.range.start);
                    lengths.push(length);
                } else {
                    // AccessKit uses u8 byte lengths. Preserve long clusters in
                    // speech, but snap their internal action positions to the
                    // terminal's indivisible grapheme boundary.
                    for scalar in snapshot.text[cell.range.clone()].chars() {
                        boundaries.push(cell.range.start);
                        lengths.push(scalar.len_utf8() as u8);
                    }
                }
            }
            boundaries.push(range.end);
            let mut node = Node::new(Role::TextRun);
            node.set_value(snapshot.text[range.clone()].to_owned());
            node.set_character_lengths(lengths);
            node.set_description(first.kind.label());
            nodes.push((id, node));
            runs.push(Run {
                id,
                range,
                boundaries,
                row: first.point.row,
            });
        }
        // A final empty physical row still needs its own caret text run.
        let final_row = snapshot.first_row + snapshot.row_count - 1;
        if runs.last().is_none_or(|run| run.row != final_row) {
            let id = NodeId(self.next_id);
            self.next_id = self.next_id.checked_add(1).ok_or_else(|| {
                Error::new(ErrorKind::LimitExceeded, "AccessKit node IDs exhausted")
            })?;
            let mut node = Node::new(Role::TextRun);
            node.set_value("");
            node.set_character_lengths(Vec::<u8>::new());
            nodes.push((id, node));
            let end = snapshot.text.len();
            runs.push(Run {
                id,
                range: end..end,
                boundaries: vec![end],
                row: final_row,
            });
        }
        for index in 0..runs.len().saturating_sub(1) {
            if runs[index].row == runs[index + 1].row {
                nodes[index].1.set_next_on_line(runs[index + 1].id);
                nodes[index + 1].1.set_previous_on_line(runs[index].id);
            }
        }
        let mut root = Node::new(Role::Terminal);
        root.set_label("Terminal");
        root.set_read_only();
        root.set_children(runs.iter().map(|run| run.id).collect::<Vec<_>>());
        root.add_action(Action::SetTextSelection);
        if let Some(selection) = snapshot
            .selection
            .as_ref()
            .filter(|selection| !selection.rectangle)
        {
            if let (Some(anchor), Some(focus)) = (
                snapshot.cell_position(selection.anchor),
                snapshot.cell_position(selection.focus),
            ) {
                let forward = selection.anchor <= selection.focus;
                let anchor_offset = if forward {
                    anchor.offset
                } else {
                    cell_end(snapshot, anchor.offset)
                };
                let focus_offset = if forward {
                    cell_end(snapshot, focus.offset)
                } else {
                    focus.offset
                };
                if let (Some(anchor), Some(focus)) = (
                    text_position(&runs, anchor_offset),
                    text_position(&runs, focus_offset),
                ) {
                    root.set_text_selection(TextSelection { anchor, focus });
                }
            }
        } else if let Some(cursor) = snapshot.cursor.position {
            if let Some(position) = text_position(&runs, cursor.offset) {
                root.set_text_selection(TextSelection {
                    anchor: position,
                    focus: position,
                });
            }
        }
        nodes.push((self.root, root));
        let mut tree = TreeInfo::new(self.root);
        tree.toolkit_name = Some("terminal-engine".to_owned());
        tree.toolkit_version = Some(env!("CARGO_PKG_VERSION").to_owned());
        self.runs = runs;
        self.current = Some((
            snapshot.source,
            snapshot.revision,
            snapshot.first_row,
            snapshot.row_count,
        ));
        Ok(TreeUpdate {
            nodes,
            tree: Some(tree),
            tree_id: TreeId::ROOT,
            focus: self.root,
        })
    }

    /// Decode at action receipt, then apply through the snapshot selection API.
    /// Returns `None` for unrelated actions. Removed node IDs are rejected.
    /// A collapsed selection clears native selection, not the application caret.
    pub fn selection_action(&self, request: &ActionRequest) -> Result<Option<AccessKitSelection>> {
        if request.action != Action::SetTextSelection {
            return Ok(None);
        }
        if request.target_tree != TreeId::ROOT || request.target_node != self.root {
            return Err(Error::new(
                ErrorKind::Rejected,
                "AccessKit action targets another tree",
            ));
        }
        let Some(ActionData::SetTextSelection(selection)) = &request.data else {
            return Err(Error::invalid(
                "AccessKit selection action requires text positions",
            ));
        };
        let (source, revision, first_row, _) = self
            .current
            .ok_or_else(|| Error::new(ErrorKind::State, "AccessKit tree is not active"))?;
        let position = |position: TextPosition| -> Result<AccessibilityPosition> {
            let run = self
                .runs
                .iter()
                .find(|run| run.id == position.node)
                .ok_or_else(|| Error::new(ErrorKind::Rejected, "AccessKit text node is stale"))?;
            let offset = *run
                .boundaries
                .get(position.character_index)
                .ok_or_else(|| Error::invalid("AccessKit character index is outside text run"))?;
            Ok(AccessibilityPosition {
                source,
                revision,
                first_row,
                offset,
            })
        };
        Ok(Some(AccessKitSelection {
            anchor: position(selection.anchor)?,
            focus: position(selection.focus)?,
        }))
    }
}

fn cell_end(snapshot: &AccessibilitySnapshot, start: usize) -> usize {
    snapshot
        .cells
        .iter()
        .find(|cell| cell.range.start == start)
        .map_or(start, |cell| cell.range.end)
}

fn text_position(runs: &[Run], offset: usize) -> Option<TextPosition> {
    // Prefer the next run at shared boundaries, except the final document end.
    let run = runs
        .iter()
        .find(|run| run.range.start <= offset && offset < run.range.end)
        .or_else(|| runs.last().filter(|run| run.range.end == offset))?;
    Some(TextPosition {
        node: run.id,
        character_index: run
            .boundaries
            .iter()
            .position(|boundary| *boundary == offset)?,
    })
}
