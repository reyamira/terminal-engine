use super::{
    Session, SessionId,
    inspection::{self, apply_cursor_defaults},
};
use crate::{
    Result,
    model::{
        CursorDefaults, Frame, FrameOptions, ScrollNavigation, SearchResult, SelectionInput, Theme,
    },
    vt,
};
use libghostty_vt::{
    Terminal,
    render::RenderState,
    screen::Screen,
    search::{MatchBuffer, Search},
    snapshot::Decoder,
    terminal::ScrollViewport,
};
use std::{
    cell::{Cell, RefCell},
    mem::size_of,
    rc::{Rc, Weak},
    time::{Duration, Instant},
};

/// An independent, process-free observer of one session.
///
/// Passive observers share one native replica. The first scroll, selection, or
/// search operation detaches through a native snapshot before changing it.
/// Output and resizes feed each distinct replica directly, without an input log.
/// No operation changes the source session or provides input, clipboard, file,
/// shared-memory, or callback access. New views start at the bottom without the
/// owner's selection, search, or composition overlay.
///
/// Frames borrow view-owned storage, not the replica. Holding a frame therefore
/// does not prevent the source from accepting output. The last state remains
/// readable after the source is dropped; use `bind` to observe another session.
pub struct View {
    id: SessionId,
    source: SessionId,
    replica: Rc<RefCell<Replica>>,
    subscriptions: Weak<RefCell<Vec<Weak<RefCell<Replica>>>>>,
    frame_capacity: Rc<Cell<usize>>,
    revision_offset: u64,
    renderer: vt::Renderer,
    captured_revision: Option<u64>,
    overscan: (u16, u16),
    alternate_screen: bool,
    clock: Instant,
    animation_due: Option<u64>,
}

struct Replica {
    terminal: Terminal<'static, 'static>,
    native_render: RenderState<'static>,
    search: Search<'static>,
    matches: MatchBuffer,
    columns: u32,
    rows: u32,
    revision: u64,
    force_frame: bool,
    shareable: bool,
    row_stamps: Vec<u64>,
    cursor_defaults: CursorDefaults,
    error: Option<crate::Error>,
}

impl Replica {
    fn snapshot(
        source: &Terminal<'static, 'static>,
        columns: u32,
        rows: u32,
        cursor_defaults: CursorDefaults,
    ) -> Result<Self> {
        // Decode the native allocation directly; no Rust snapshot copy or
        // deferred output queue is retained.
        let snapshot = source
            .encode_snapshot_alloc(None)?
            .ok_or("native terminal returned an empty snapshot")?;
        let mut decoder = Decoder::new_buf(&snapshot)?;
        decoder.set_retain_continuation(true)?;
        decoder.set_max_continuation_bytes(source.continuation_max_bytes()?)?;
        decoder.set_compress_history_enabled(true)?;
        decoder.set_kitty_image_storage_limit(source.kitty_image_storage_limit()?)?;
        let mut terminal: Terminal<'static, 'static> = decoder.decode()?;
        terminal.set_scrollback_max_bytes(source.scrollback_max_bytes()?)?;
        terminal.set_scrollback_max_lines(source.scrollback_max_lines()?)?;
        terminal.set_kitty_image_from_file_allowed(false)?;
        terminal.set_kitty_image_temp_file_dir(None)?;
        terminal.set_kitty_image_from_shared_mem_allowed(false)?;
        vt::apply_theme(&mut terminal, &vt::theme_report(source)?.defaults)?;
        apply_cursor_defaults(&mut terminal, cursor_defaults)?;
        terminal.set_selection(None)?;
        terminal.scroll_viewport(ScrollViewport::Bottom)?;
        let search = Search::new(&terminal)?;
        Ok(Self {
            terminal,
            native_render: RenderState::new()?,
            search,
            matches: MatchBuffer::new(),
            columns,
            rows,
            revision: 1,
            force_frame: true,
            shareable: true,
            row_stamps: Vec::new(),
            cursor_defaults,
            error: None,
        })
    }

    fn check(&self) -> Result<()> {
        match &self.error {
            Some(error) => Err(error.clone()),
            None => Ok(()),
        }
    }

    fn changed(&mut self) {
        self.revision = self.revision.wrapping_add(1);
    }
}

/// Session-owned weak subscriptions. No view keeps its source session alive.
#[derive(Default)]
pub(crate) struct ViewFeed {
    replicas: Rc<RefCell<Vec<Weak<RefCell<Replica>>>>>,
    frames: RefCell<Vec<Weak<Cell<usize>>>>,
}

impl ViewFeed {
    fn shared(&self) -> Option<Rc<RefCell<Replica>>> {
        self.replicas.borrow().iter().find_map(|replica| {
            let replica = replica.upgrade()?;
            let reusable = {
                let state = replica.borrow();
                state.shareable && state.error.is_none()
            };
            reusable.then_some(replica)
        })
    }

    fn attach(&self, replica: &Rc<RefCell<Replica>>) {
        let mut replicas = self.replicas.borrow_mut();
        replicas.retain(|replica| replica.strong_count() != 0);
        replicas.push(Rc::downgrade(replica));
    }

    pub(crate) fn memory_usage(&self) -> Result<super::resources::ViewMemoryAccounting> {
        let mut replicas = self.replicas.borrow_mut();
        replicas.retain(|replica| replica.strong_count() != 0);
        let mut frames = self.frames.borrow_mut();
        frames.retain(|frame| frame.strong_count() != 0);
        let mut usage = super::resources::ViewMemoryAccounting {
            accounted_rust_capacity_bytes: size_of::<RefCell<Vec<Weak<RefCell<Replica>>>>>()
                + 2 * size_of::<usize>()
                + replicas.capacity() * size_of::<Weak<RefCell<Replica>>>()
                + frames.capacity() * size_of::<Weak<Cell<usize>>>(),
            ..Default::default()
        };
        for replica in replicas.iter().filter_map(Weak::upgrade) {
            let replica = replica.borrow();
            let native = replica.terminal.memory_usage()?;
            usage.native_page_resident_bytes = usage
                .native_page_resident_bytes
                .saturating_add(native.primary.resident_bytes)
                .saturating_add(native.alternate.resident_bytes);
            usage.native_image_bytes = usage
                .native_image_bytes
                .saturating_add(native.primary.image_bytes)
                .saturating_add(native.alternate.image_bytes);
            usage.accounted_rust_capacity_bytes = usage
                .accounted_rust_capacity_bytes
                .saturating_add(size_of::<RefCell<Replica>>() + 2 * size_of::<usize>())
                .saturating_add(replica.row_stamps.capacity() * size_of::<u64>())
                .saturating_add(
                    replica
                        .error
                        .as_ref()
                        .map_or(0, crate::Error::heap_capacity_bytes),
                );
        }
        for frame in frames.iter().filter_map(Weak::upgrade) {
            usage.count += 1;
            usage.accounted_rust_capacity_bytes = usage
                .accounted_rust_capacity_bytes
                .saturating_add(size_of::<Cell<usize>>() + 2 * size_of::<usize>())
                .saturating_add(frame.get());
        }
        Ok(usage)
    }

    fn update(&self, mut update: impl FnMut(&mut Replica) -> Result<()>) {
        self.replicas.borrow_mut().retain(|replica| {
            let Some(replica) = replica.upgrade() else {
                return false;
            };
            let mut replica = replica.borrow_mut();
            if replica.error.is_none() {
                match update(&mut replica) {
                    Ok(()) => replica.changed(),
                    Err(error) => replica.error = Some(error),
                }
            }
            true
        });
    }

    pub(crate) fn write(&self, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        self.update(|replica| {
            replica.terminal.vt_write(bytes);
            Ok(())
        });
    }

    pub(crate) fn resize(&self, columns: u32, rows: u32, cell_width: u32, cell_height: u32) {
        self.update(|replica| {
            let (native_columns, native_rows) = super::dimensions(columns, rows)?;
            replica
                .terminal
                .resize(native_columns, native_rows, cell_width, cell_height)?;
            replica.columns = columns;
            replica.rows = rows;
            Ok(())
        });
    }

    pub(crate) fn set_theme(&self, theme: &Theme) {
        self.update(|replica| {
            vt::apply_theme(&mut replica.terminal, theme)?;
            replica.force_frame = true;
            Ok(())
        });
    }

    pub(crate) fn set_cursor_defaults(&self, defaults: CursorDefaults) {
        self.update(|replica| {
            apply_cursor_defaults(&mut replica.terminal, defaults)?;
            replica.force_frame = true;
            replica.cursor_defaults = defaults;
            Ok(())
        });
    }

    pub(crate) fn set_resource_limits(&self, limits: &super::resources::SessionResourceLimits) {
        self.update(|replica| {
            replica
                .terminal
                .set_scrollback_max_bytes(Some(limits.scrollback_bytes.unwrap_or(usize::MAX)))?;
            replica
                .terminal
                .set_scrollback_max_lines(limits.scrollback_lines)?;
            replica
                .terminal
                .set_kitty_image_storage_limit(Some(limits.image_bytes_per_screen))?;
            replica.force_frame = true;
            Ok(())
        });
    }

    pub(crate) fn compress_scrollback(&self) -> Result<super::resources::ScrollbackCompression> {
        use super::resources::ScrollbackCompression;
        use libghostty_vt::terminal::{CompressionMode, CompressionResult};

        let mut result = ScrollbackCompression::Complete;
        for replica in self.replicas.borrow().iter().filter_map(Weak::upgrade) {
            let mut replica = replica.borrow_mut();
            replica.check()?;
            match replica.terminal.compress(CompressionMode::Incremental)? {
                CompressionResult::Pending => result = ScrollbackCompression::Pending,
                CompressionResult::Unsupported if result != ScrollbackCompression::Pending => {
                    result = ScrollbackCompression::Unsupported;
                }
                _ => {}
            }
        }
        Ok(result)
    }
}

impl Session {
    pub fn view(&self) -> Result<View> {
        View::new(self)
    }
}

impl View {
    pub fn new(session: &Session) -> Result<Self> {
        let replica = match session.views.shared() {
            Some(replica) => replica,
            None => {
                let replica = Rc::new(RefCell::new(Replica::snapshot(
                    &session.terminal,
                    session.columns,
                    session.rows,
                    session.cursor_defaults,
                )?));
                session.views.attach(&replica);
                replica
            }
        };
        let alternate_screen = replica.borrow().terminal.active_screen()? == Screen::Alternate;
        let renderer = vt::Renderer::new()?;
        let frame_capacity = Rc::new(Cell::new(super::resources::frame_capacity_bytes(
            &renderer.frame,
        )));
        {
            let mut frames = session.views.frames.borrow_mut();
            frames.retain(|frame| frame.strong_count() != 0);
            frames.push(Rc::downgrade(&frame_capacity));
        }
        Ok(Self {
            id: SessionId(uuid::Uuid::new_v4()),
            source: session.id(),
            replica,
            subscriptions: Rc::downgrade(&session.views.replicas),
            frame_capacity,
            revision_offset: 0,
            renderer,
            captured_revision: None,
            overscan: (0, 0),
            alternate_screen,
            clock: session.clock,
            animation_due: None,
        })
    }

    fn detach(&mut self) -> Result<()> {
        let replica = self.replica.borrow();
        replica.check()?;
        if !replica.shareable {
            return Ok(());
        }
        if Rc::strong_count(&self.replica) == 1 {
            drop(replica);
            let mut replica = self.replica.borrow_mut();
            // Only shareable replicas need future snapshots. The native parser
            // already owns the restored continuation; tracking it again is wasted.
            replica.terminal.set_continuation_max_bytes(0)?;
            replica.shareable = false;
            return Ok(());
        }
        let mut replacement = Replica::snapshot(
            &replica.terminal,
            replica.columns,
            replica.rows,
            replica.cursor_defaults,
        )?;
        replacement.revision = replica.revision;
        replacement.terminal.set_continuation_max_bytes(0)?;
        replacement.shareable = false;
        drop(replica);
        let replacement = Rc::new(RefCell::new(replacement));
        if let Some(subscriptions) = self.subscriptions.upgrade() {
            let mut subscriptions = subscriptions.borrow_mut();
            subscriptions.retain(|replica| replica.strong_count() != 0);
            subscriptions.push(Rc::downgrade(&replacement));
        }
        self.replica = replacement;
        self.captured_revision = None;
        Ok(())
    }

    /// Identity of this observer binding, distinct from its source. Changes on rebind.
    pub fn id(&self) -> SessionId {
        self.id
    }

    pub fn source_id(&self) -> SessionId {
        self.source
    }

    /// Rebind atomically, clearing all old content and observer state on success.
    /// Failure leaves the old source and its identity unchanged.
    pub fn bind(&mut self, session: &Session) -> Result<()> {
        let mut replacement = Self::new(session)?;
        replacement.revision_offset = self
            .revision()
            .wrapping_add(1)
            .wrapping_sub(replacement.replica.borrow().revision);
        replacement.renderer.frame.image_screen = self.renderer.frame.image_screen.wrapping_add(1);
        *self = replacement;
        Ok(())
    }

    /// View-local revision, independent of the owner's revision and input state.
    pub fn revision(&self) -> u64 {
        self.replica
            .borrow()
            .revision
            .wrapping_add(self.revision_offset)
    }

    pub fn scrollback_rows(&self) -> Result<usize> {
        let replica = self.replica.borrow();
        replica.check()?;
        replica
            .terminal
            .scrollback_rows()
            .map_err(crate::Error::from)
    }

    pub fn viewport_offset(&self) -> Result<u64> {
        let replica = self.replica.borrow();
        replica.check()?;
        let scrollbar = replica.terminal.scrollbar()?;
        Ok(scrollbar
            .total
            .saturating_sub(scrollbar.len)
            .saturating_sub(scrollbar.offset))
    }

    pub fn scroll(&mut self, navigation: ScrollNavigation) -> Result<()> {
        let native = inspection::scroll_navigation(navigation)?;
        if matches!(native, ScrollViewport::Bottom) && self.replica.borrow().shareable {
            self.replica.borrow().check()?;
            self.revision_offset = self.revision_offset.wrapping_add(1);
            return Ok(());
        }
        self.detach()?;
        let mut replica = self.replica.borrow_mut();
        replica.check()?;
        replica.terminal.scroll_viewport(native)?;
        replica.changed();
        Ok(())
    }

    pub fn select(&mut self, request: SelectionInput) -> Result<String> {
        self.detach()?;
        let mut replica = self.replica.borrow_mut();
        replica.check()?;
        inspection::select(&replica.terminal, replica.columns, replica.rows, request)?;
        replica.force_frame = true;
        replica.changed();
        inspection::selection_text(&replica.terminal)
    }

    pub fn clear_selection(&mut self) -> Result<()> {
        if self.replica.borrow().shareable {
            self.replica.borrow().check()?;
            self.revision_offset = self.revision_offset.wrapping_add(1);
            return Ok(());
        }
        self.detach()?;
        let mut replica = self.replica.borrow_mut();
        replica.check()?;
        inspection::clear_selection(&replica.terminal)?;
        replica.force_frame = true;
        replica.changed();
        Ok(())
    }

    pub fn selection_text(&self) -> Result<String> {
        let replica = self.replica.borrow();
        replica.check()?;
        inspection::selection_text(&replica.terminal)
    }

    /// Native OSC 8 URI at a zero-based cell in this observer's viewport.
    pub fn hyperlink(&self, column: u32, row: u32) -> Result<Option<String>> {
        let replica = self.replica.borrow();
        replica.check()?;
        let point = inspection::point(replica.columns, replica.rows, column, row)?;
        let grid = replica.terminal.grid_ref(point)?;
        let size = match grid.hyperlink_uri(&mut []) {
            Ok(0) => return Ok(None),
            Ok(size) => size,
            Err(libghostty_vt::Error::OutOfSpace { required }) => required,
            Err(error) => return Err(error.into()),
        };
        let mut bytes = Vec::new();
        bytes.try_reserve_exact(size)?;
        bytes.resize(size, 0);
        let size = grid.hyperlink_uri(&mut bytes)?;
        bytes.truncate(size);
        String::from_utf8(bytes)
            .map(Some)
            .map_err(crate::Error::from)
    }

    #[cfg(feature = "recognition")]
    pub(crate) fn recognition_context(&self, first: u32, last: u32) -> Result<(String, String)> {
        let replica = self.replica.borrow();
        replica.check()?;
        crate::recognition::line_context(
            &replica.terminal,
            replica.columns,
            replica.rows,
            first,
            last,
        )
    }

    /// Native literal search, including scrollback. Navigation wraps around.
    pub fn search(&mut self, query: &str, direction: Option<&str>) -> Result<SearchResult> {
        self.detach()?;
        let mut replica = self.replica.borrow_mut();
        replica.check()?;
        let Replica {
            terminal,
            search,
            matches,
            rows,
            ..
        } = &mut *replica;
        let result = inspection::search(terminal, search, matches, *rows, query, direction)?;
        replica.changed();
        Ok(result)
    }

    pub fn read(&self, scope: &str, format: &str) -> Result<String> {
        let format = inspection::parse_format(format)?;
        let replica = self.replica.borrow();
        replica.check()?;
        inspection::read(
            &replica.terminal,
            replica.columns,
            replica.rows,
            scope,
            format,
            || {
                replica
                    .terminal
                    .scrollback_rows()
                    .map_err(crate::Error::from)
            },
        )
    }

    pub fn frame(&mut self) -> Result<&Frame> {
        self.frame_with_options(FrameOptions::default())
    }

    pub fn frame_with_options(&mut self, options: FrameOptions) -> Result<&Frame> {
        let mut replica = self.replica.borrow_mut();
        replica.check()?;
        let now = self.clock.elapsed().as_millis().min(u128::from(u64::MAX)) as u64;
        let revision = replica.revision.wrapping_add(self.revision_offset);
        let animation = self.animation_due.is_some_and(|due| now >= due);
        if animation || self.captured_revision != Some(revision) {
            self.animation_due = replica.terminal.kitty_graphics()?.tick_animation(now)?;
            if animation {
                replica.changed();
            }
        }
        let revision = replica.revision.wrapping_add(self.revision_offset);
        let overscan = (options.overscan_above, options.overscan_below);
        let capture_changed = self.overscan != overscan;
        if self.captured_revision != Some(revision) || capture_changed {
            let alternate = replica.terminal.active_screen()? == Screen::Alternate;
            let screen_changed = alternate != self.alternate_screen;
            // Native update consumes terminal dirty flags. Keep one native
            // cache per replica; only the materialized frames are view-local.
            std::mem::swap(&mut self.renderer.native, &mut replica.native_render);
            let shared = Rc::strong_count(&self.replica) > 1 || !replica.row_stamps.is_empty();
            let result = (|| {
                self.renderer.set_overscan(options)?;
                let replica = &mut *replica;
                let history = shared.then(|| vt::SharedRows {
                    stamps: &mut replica.row_stamps,
                    current: replica.revision,
                    previous: if capture_changed {
                        None
                    } else {
                        self.captured_revision
                            .map(|last| last.wrapping_sub(self.revision_offset))
                    },
                });
                self.renderer.update(
                    &replica.terminal,
                    replica.force_frame || capture_changed,
                    screen_changed,
                    revision,
                    true,
                    history,
                )
            })();
            std::mem::swap(&mut self.renderer.native, &mut replica.native_render);
            self.frame_capacity.set(
                super::resources::frame_capacity_bytes(&self.renderer.frame)
                    .saturating_add(self.renderer.scratch_capacity_bytes()),
            );
            result?;
            replica.force_frame = false;
            self.alternate_screen = alternate;
            self.overscan = overscan;
            self.renderer.frame.revision = revision;
            self.captured_revision = Some(revision);
        }
        Ok(&self.renderer.frame)
    }

    pub fn next_deadline(&self) -> Option<Instant> {
        self.animation_due
            .and_then(|ms| self.clock.checked_add(Duration::from_millis(ms)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::SessionOptions;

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

    fn word(column: u32, row: u32) -> SelectionInput {
        SelectionInput {
            kind: "word".into(),
            column,
            row,
            end_column: None,
            end_row: None,
            rectangle: false,
        }
    }

    #[test]
    fn observer_operations_preserve_the_owner() {
        let mut owner = session(12, 2);
        owner.feed(b"first\r\nsecond\r\nthird\r\nfourth").unwrap();
        owner.scroll(ScrollNavigation::Top).unwrap();
        let owner_selection = owner.select(word(0, 0)).unwrap();
        owner.search("first", None).unwrap();
        owner.set_preedit("draft").unwrap();
        let revision = owner.revision();
        let viewport = owner.viewport_offset;
        let owner_frame = serde_json::to_value(owner.frame().unwrap()).unwrap();
        let mut view = owner.view().unwrap();
        assert_eq!(view.viewport_offset().unwrap(), 0);
        assert_eq!(view.selection_text().unwrap(), "");
        view.scroll(ScrollNavigation::Top).unwrap();
        view.select(word(0, 0)).unwrap();
        assert!(view.search("fourth", None).unwrap().selected.is_some());
        view.frame().unwrap();
        view.clear_selection().unwrap();
        assert_eq!(owner.revision(), revision);
        assert_eq!(owner.viewport_offset, viewport);
        assert_eq!(owner.selection_text().unwrap(), owner_selection);
        assert_eq!(owner.search.needle().unwrap().unwrap(), b"first");
        assert_eq!(
            serde_json::to_value(owner.frame().unwrap()).unwrap(),
            owner_frame
        );
    }

    #[test]
    fn frames_do_not_borrow_the_source_or_block_output() {
        let mut owner = session(12, 2);
        owner.feed(b"before").unwrap();
        let mut view = owner.view().unwrap();
        let mut other = owner.view().unwrap();
        assert_eq!(other.frame().unwrap().lines[0].cells[0].text, "b");
        let frame = view.frame().unwrap();
        owner.feed(b"\r\nafter").unwrap();
        assert_eq!(frame.lines[0].cells[0].text, "b");
        assert_eq!(other.frame().unwrap().lines[1].cells[0].text, "a");
        assert!(view.read("screen", "plain").unwrap().contains("after"));
        assert_eq!(view.frame().unwrap().lines[1].cells[0].text, "a");
        owner.feed(b"\rnext").unwrap();
        assert_eq!(view.frame().unwrap().lines[1].cells[0].text, "n");
        assert_eq!(other.frame().unwrap().lines[1].cells[0].text, "n");
    }

    #[test]
    fn shared_captures_preserve_sparse_row_revisions() {
        let mut owner = session(12, 3);
        owner.feed(b"first\r\nsecond\r\nthird").unwrap();
        let mut first = owner.view().unwrap();
        let mut second = owner.view().unwrap();
        let initial_first: Vec<_> = first
            .frame()
            .unwrap()
            .lines
            .iter()
            .map(|row| row.revision)
            .collect();
        let initial_second: Vec<_> = second
            .frame()
            .unwrap()
            .lines
            .iter()
            .map(|row| row.revision)
            .collect();
        owner.feed(b"\x1b[2;1Hchanged").unwrap();
        for (view, initial) in [(&mut first, initial_first), (&mut second, initial_second)] {
            let frame = view.frame().unwrap();
            assert_eq!(frame.lines[0].revision, initial[0]);
            assert_ne!(frame.lines[1].revision, initial[1]);
            assert_eq!(frame.lines[1].cells[0].text, "c");
            assert_eq!(frame.lines[2].revision, initial[2]);
            let revisions: Vec<_> = frame.lines.iter().map(|row| row.revision).collect();
            assert_eq!(
                view.frame()
                    .unwrap()
                    .lines
                    .iter()
                    .map(|row| row.revision)
                    .collect::<Vec<_>>(),
                revisions
            );
        }
        owner.feed(b"\x1b[1;1HA").unwrap();
        first.frame().unwrap();
        owner.feed(b"\x1b[3;1HB").unwrap();
        first.frame().unwrap();
        drop(first);
        let late = second.frame().unwrap();
        assert_eq!(late.lines[0].cells[0].text, "A");
        assert_eq!(late.lines[2].cells[0].text, "B");
    }

    #[test]
    fn shared_captures_keep_different_overscan_requests() {
        let mut owner = session(12, 2);
        owner.feed(b"first\r\nsecond\r\nthird").unwrap();
        let mut overscan = owner.view().unwrap();
        let mut viewport = owner.view().unwrap();
        let options = FrameOptions {
            overscan_above: 1,
            ..FrameOptions::default()
        };
        assert_eq!(
            overscan.frame_with_options(options).unwrap().overscan_above,
            1
        );
        assert_eq!(viewport.frame().unwrap().overscan_above, 0);
        owner.feed(b"\rchanged").unwrap();
        let frame = overscan.frame_with_options(options).unwrap();
        assert_eq!(frame.overscan_above, 1);
        assert_eq!(frame.lines[1].cells[0].text, "c");
        let frame = viewport.frame().unwrap();
        assert_eq!(frame.overscan_above, 0);
        assert_eq!(frame.lines[1].cells[0].text, "c");
    }

    #[test]
    fn observers_keep_independent_anchors_and_selection_after_output() {
        let mut owner = session(12, 2);
        owner.feed(b"first\r\nsecond\r\nthird").unwrap();
        let mut history = owner.view().unwrap();
        let mut tail = owner.view().unwrap();
        history.scroll(ScrollNavigation::Top).unwrap();
        assert_eq!(history.select(word(0, 0)).unwrap(), "first");
        owner.feed(b"\r\nfourth").unwrap();
        assert_eq!(history.selection_text().unwrap(), "first");
        assert!(
            history
                .read("viewport", "plain")
                .unwrap()
                .starts_with("first")
        );
        assert_eq!(tail.viewport_offset().unwrap(), 0);
        assert!(tail.read("viewport", "plain").unwrap().contains("fourth"));
        assert_eq!(history.search("first", None).unwrap().total_matches, 1);
        assert_eq!(tail.search("fourth", None).unwrap().total_matches, 1);
    }

    #[test]
    fn detaching_preserves_partial_input_reflow_and_owner_drop() {
        let mut owner = session(12, 2);
        owner.feed(b"first\r\nsecond\r\nthird").unwrap();
        let mut history = owner.view().unwrap();
        let mut first_tail = owner.view().unwrap();
        let mut second_tail = owner.view().unwrap();
        owner.feed(b"\xe2").unwrap();
        history.scroll(ScrollNavigation::Top).unwrap();
        assert_eq!(history.select(word(0, 0)).unwrap(), "first");
        owner.feed(b"\x82\xac\r\nfourth").unwrap();
        assert_eq!(history.selection_text().unwrap(), "first");
        let screen = owner.read("screen", "plain").unwrap();
        for view in [&history, &first_tail, &second_tail] {
            assert_eq!(view.read("screen", "plain").unwrap(), screen);
        }
        owner.resize(6, 3, 1, 1).unwrap();
        let screen = owner.read("screen", "plain").unwrap();
        for view in [&mut history, &mut first_tail, &mut second_tail] {
            assert_eq!(view.read("screen", "plain").unwrap(), screen);
            let frame = view.frame().unwrap();
            assert_eq!((frame.columns, frame.rows), (6, 3));
        }
        drop(owner);
        // Detach a still-shared replica after its feed registry has gone away.
        first_tail.scroll(ScrollNavigation::Top).unwrap();
        assert_eq!(first_tail.select(word(0, 0)).unwrap(), "first");
        assert_eq!(second_tail.selection_text().unwrap(), "");
        assert_eq!(second_tail.viewport_offset().unwrap(), 0);
        assert_eq!(first_tail.search("first", None).unwrap().total_matches, 1);
        assert_eq!(second_tail.search("fourth", None).unwrap().total_matches, 1);
        assert!(
            first_tail
                .search("first", Some("next"))
                .unwrap()
                .selected
                .is_some()
        );
        assert!(
            second_tail
                .search("fourth", Some("next"))
                .unwrap()
                .selected
                .is_some()
        );
    }

    #[test]
    fn rebinding_one_shared_view_does_not_change_another_revision() {
        let mut owner = session(12, 2);
        owner.feed(b"first\r\nsecond\r\nthird").unwrap();
        let mut first = owner.view().unwrap();
        let second = owner.view().unwrap();
        let revision = second.revision();
        first.bind(&owner).unwrap();
        assert_ne!(first.revision(), revision);
        assert_eq!(second.revision(), revision);
        first.scroll(ScrollNavigation::Top).unwrap();
        first.select(word(0, 0)).unwrap();
        assert_eq!(second.viewport_offset().unwrap(), 0);
        assert_eq!(second.selection_text().unwrap(), "");
    }

    #[test]
    fn continuation_and_reflow_follow_the_source() {
        let mut owner = session(12, 2);
        owner.feed(b"\xe2").unwrap();
        let mut view = owner.view().unwrap();
        owner.feed(b"\x82\xacabcdefgh").unwrap();
        assert_eq!(
            view.read("screen", "plain").unwrap(),
            owner.read("screen", "plain").unwrap()
        );
        owner.resize(4, 3, 1, 1).unwrap();
        let frame = view.frame().unwrap();
        assert_eq!((frame.columns, frame.rows), (4, 3));
        assert_eq!(
            view.read("screen", "plain").unwrap(),
            owner.read("screen", "plain").unwrap()
        );
    }

    #[test]
    fn replicas_keep_storage_limits_without_file_access() {
        let mut owner = Session::replay(SessionOptions {
            columns: 8,
            rows: 2,
            cell_width: 1,
            cell_height: 1,
            scrollback_max_bytes: Some(32 * 1024),
            scrollback_max_lines: Some(2),
            image_storage_limit: 0,
            image_file_access: true,
            image_temp_file_access: true,
            image_shared_memory_access: true,
            ..SessionOptions::default()
        })
        .unwrap();
        let view = owner.view().unwrap();
        for _ in 0..100 {
            owner.feed(b"row\r\n").unwrap();
        }
        assert_eq!(
            view.read("history", "plain").unwrap(),
            owner.read("history", "plain").unwrap()
        );
        let replica = view.replica.borrow();
        assert_eq!(replica.terminal.kitty_image_storage_limit().unwrap(), 0);
        assert!(!replica.terminal.is_kitty_image_from_file_allowed().unwrap());
        assert!(
            !replica
                .terminal
                .is_kitty_image_from_shared_mem_allowed()
                .unwrap()
        );
        assert!(
            replica
                .terminal
                .kitty_image_temp_file_dir()
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn rebinding_drops_old_content_and_subscriptions() {
        let mut first = session(12, 2);
        let mut second = session(12, 2);
        first.feed(b"private").unwrap();
        second.feed(b"other").unwrap();
        let mut view = first.view().unwrap();
        view.select(word(0, 0)).unwrap();
        view.search("private", None).unwrap();
        let old_id = view.source_id();
        let old_revision = view.revision();
        let old_image_screen = view.frame().unwrap().image_screen;
        view.bind(&second).unwrap();
        assert!(view.source_id() != old_id);
        assert!(view.source_id() == second.id());
        assert_ne!(view.revision(), old_revision);
        assert_eq!(view.selection_text().unwrap(), "");
        assert!(view.search("private", Some("next")).is_err());
        first.feed(b" secret").unwrap();
        let text = view.read("screen", "plain").unwrap();
        assert!(text.contains("other"));
        assert!(!text.contains("private"));
        assert!(!text.contains("secret"));
        assert_ne!(view.frame().unwrap().image_screen, old_image_screen);
    }
}
