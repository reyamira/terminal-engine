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
    screen::Screen,
    search::{MatchBuffer, Search},
    snapshot::Decoder,
    terminal::ScrollViewport,
};
use std::{
    cell::RefCell,
    rc::{Rc, Weak},
    time::{Duration, Instant},
};

/// An independent, process-free observer of one session.
///
/// A native snapshot supplies the initial state. Later output and resizes feed
/// the replica directly, preserving native scroll anchors, selection and search.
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
    renderer: vt::Renderer,
    captured_revision: Option<u64>,
    overscan: (u16, u16),
    alternate_screen: bool,
    clock: Instant,
    animation_due: Option<u64>,
}

struct Replica {
    terminal: Terminal<'static, 'static>,
    search: Search<'static>,
    matches: MatchBuffer,
    columns: u32,
    rows: u32,
    revision: u64,
    force_frame: bool,
    error: Option<String>,
}

impl Replica {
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
    replicas: RefCell<Vec<Weak<RefCell<Replica>>>>,
}

impl ViewFeed {
    fn attach(&self, replica: &Rc<RefCell<Replica>>) {
        let mut replicas = self.replicas.borrow_mut();
        replicas.retain(|replica| replica.strong_count() != 0);
        replicas.push(Rc::downgrade(replica));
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
                .resize(native_columns, native_rows, cell_width, cell_height)
                .map_err(|e| e.to_string())?;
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
            Ok(())
        });
    }
}

impl Session {
    pub fn view(&self) -> Result<View> {
        View::new(self)
    }
}

impl View {
    pub fn new(session: &Session) -> Result<Self> {
        // The native allocation is borrowed directly by the decoder, without a
        // second Rust snapshot buffer. No host callbacks are installed on decode.
        let snapshot = session
            .terminal
            .encode_snapshot_alloc(None)
            .map_err(|e| e.to_string())?
            .ok_or("native terminal returned an empty snapshot")?;
        let mut decoder = Decoder::new_buf(&snapshot).map_err(|e| e.to_string())?;
        decoder
            .set_retain_continuation(true)
            .map_err(|e| e.to_string())?;
        decoder
            .set_max_continuation_bytes(
                session
                    .terminal
                    .continuation_max_bytes()
                    .map_err(|e| e.to_string())?,
            )
            .map_err(|e| e.to_string())?;
        decoder
            .set_compress_history_enabled(true)
            .map_err(|e| e.to_string())?;
        decoder
            .set_kitty_image_storage_limit(
                session
                    .terminal
                    .kitty_image_storage_limit()
                    .map_err(|e| e.to_string())?,
            )
            .map_err(|e| e.to_string())?;
        let mut terminal: Terminal<'static, 'static> =
            decoder.decode().map_err(|e| e.to_string())?;
        terminal
            .set_scrollback_max_bytes(
                session
                    .terminal
                    .scrollback_max_bytes()
                    .map_err(|e| e.to_string())?,
            )
            .map_err(|e| e.to_string())?;
        terminal
            .set_scrollback_max_lines(
                session
                    .terminal
                    .scrollback_max_lines()
                    .map_err(|e| e.to_string())?,
            )
            .map_err(|e| e.to_string())?;
        terminal
            .set_kitty_image_from_file_allowed(false)
            .map_err(|e| e.to_string())?;
        terminal
            .set_kitty_image_temp_file_dir(None)
            .map_err(|e| e.to_string())?;
        terminal
            .set_kitty_image_from_shared_mem_allowed(false)
            .map_err(|e| e.to_string())?;
        vt::apply_theme(
            &mut terminal,
            &vt::theme_report(&session.terminal)?.defaults,
        )?;
        apply_cursor_defaults(&mut terminal, session.cursor_defaults)?;
        terminal.set_selection(None).map_err(|e| e.to_string())?;
        terminal
            .scroll_viewport(ScrollViewport::Bottom)
            .map_err(|e| e.to_string())?;
        let search = Search::new(&terminal).map_err(|e| e.to_string())?;
        let alternate_screen =
            terminal.active_screen().map_err(|e| e.to_string())? == Screen::Alternate;
        let replica = Rc::new(RefCell::new(Replica {
            terminal,
            search,
            matches: MatchBuffer::new(),
            columns: session.columns,
            rows: session.rows,
            revision: 1,
            force_frame: true,
            error: None,
        }));
        let renderer = vt::Renderer::new()?;
        session.views.attach(&replica);
        Ok(Self {
            id: SessionId(uuid::Uuid::new_v4()),
            source: session.id(),
            replica,
            renderer,
            captured_revision: None,
            overscan: (0, 0),
            alternate_screen,
            clock: session.clock,
            animation_due: None,
        })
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
        replacement.replica.borrow_mut().revision = self.replica.borrow().revision.wrapping_add(1);
        replacement.renderer.frame.image_screen = self.renderer.frame.image_screen.wrapping_add(1);
        *self = replacement;
        Ok(())
    }

    /// View-local revision, independent of the owner's revision and input state.
    pub fn revision(&self) -> u64 {
        self.replica.borrow().revision
    }

    pub fn scrollback_rows(&self) -> Result<usize> {
        let replica = self.replica.borrow();
        replica.check()?;
        replica
            .terminal
            .scrollback_rows()
            .map_err(|e| e.to_string())
    }

    pub fn viewport_offset(&self) -> Result<u64> {
        let replica = self.replica.borrow();
        replica.check()?;
        let scrollbar = replica.terminal.scrollbar().map_err(|e| e.to_string())?;
        Ok(scrollbar
            .total
            .saturating_sub(scrollbar.len)
            .saturating_sub(scrollbar.offset))
    }

    pub fn scroll(&mut self, navigation: ScrollNavigation) -> Result<()> {
        let native = inspection::scroll_navigation(navigation)?;
        let mut replica = self.replica.borrow_mut();
        replica.check()?;
        replica
            .terminal
            .scroll_viewport(native)
            .map_err(|e| e.to_string())?;
        replica.changed();
        Ok(())
    }

    pub fn select(&mut self, request: SelectionInput) -> Result<String> {
        let mut replica = self.replica.borrow_mut();
        replica.check()?;
        inspection::select(&replica.terminal, replica.columns, replica.rows, request)?;
        replica.force_frame = true;
        replica.changed();
        inspection::selection_text(&replica.terminal)
    }

    pub fn clear_selection(&mut self) -> Result<()> {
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
        let grid = replica
            .terminal
            .grid_ref(point)
            .map_err(|e| e.to_string())?;
        let size = match grid.hyperlink_uri(&mut []) {
            Ok(0) => return Ok(None),
            Ok(size) => size,
            Err(libghostty_vt::Error::OutOfSpace { required }) => required,
            Err(error) => return Err(error.to_string()),
        };
        let mut bytes = Vec::new();
        bytes.try_reserve_exact(size).map_err(|e| e.to_string())?;
        bytes.resize(size, 0);
        let size = grid.hyperlink_uri(&mut bytes).map_err(|e| e.to_string())?;
        bytes.truncate(size);
        String::from_utf8(bytes)
            .map(Some)
            .map_err(|e| e.to_string())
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
                    .map_err(|e| e.to_string())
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
        let animation = self.animation_due.is_some_and(|due| now >= due);
        if animation || self.captured_revision != Some(replica.revision) {
            self.animation_due = replica
                .terminal
                .kitty_graphics()
                .map_err(|e| e.to_string())?
                .tick_animation(now)
                .map_err(|e| e.to_string())?;
            if animation {
                replica.changed();
            }
        }
        let overscan = (options.overscan_above, options.overscan_below);
        let capture_changed = self.overscan != overscan;
        if capture_changed {
            self.renderer.set_overscan(options)?;
        }
        if self.captured_revision != Some(replica.revision) || capture_changed {
            let alternate = replica
                .terminal
                .active_screen()
                .map_err(|e| e.to_string())?
                == Screen::Alternate;
            let screen_changed = alternate != self.alternate_screen;
            self.renderer.update(
                &replica.terminal,
                replica.force_frame,
                screen_changed,
                replica.revision,
                true,
            )?;
            replica.force_frame = false;
            self.alternate_screen = alternate;
            self.overscan = overscan;
            self.renderer.frame.revision = replica.revision;
            self.captured_revision = Some(replica.revision);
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
        let frame = view.frame().unwrap();
        owner.feed(b"\r\nafter").unwrap();
        assert_eq!(frame.lines[0].cells[0].text, "b");
        assert!(view.read("screen", "plain").unwrap().contains("after"));
        assert_eq!(view.frame().unwrap().lines[1].cells[0].text, "a");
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
