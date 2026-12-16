use super::{Session, SessionId, inspection};
use crate::{
    Result,
    model::{Frame, FrameOptions, ScrollNavigation, SearchResult, SelectionInput},
    vt,
};
use libghostty_vt::{screen::Screen, terminal::ScrollViewport};
use std::{
    cell::{Cell, RefCell},
    rc::{Rc, Weak},
    time::{Duration, Instant},
};

#[cfg(feature = "native-offscreen")]
mod gpu;
mod replica;
mod review;

pub use review::{
    ReviewCell, ReviewPoint, ReviewRow, ReviewSearch, ReviewSearchProgress, ReviewSelection,
    ReviewSnapshot,
};

use replica::Replica;
pub(crate) use replica::ViewFeed;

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
///
/// Under `native-offscreen`, use one GPU renderer per view. Its font and appearance
/// stay independent; the source remains responsible for the terminal grid size.
pub struct View {
    id: SessionId,
    source: SessionId,
    // Tracked references and the review search must drop before their replica.
    review: Option<review::ReviewState>,
    replica: Rc<RefCell<Replica>>,
    subscriptions: Weak<RefCell<Vec<Weak<RefCell<Replica>>>>>,
    frame_capacity: Rc<Cell<usize>>,
    revision_offset: u64,
    renderer: vt::Renderer,
    captured_revision: Option<u64>,
    animation_revision: Option<u64>,
    overscan: (u16, u16),
    alternate_screen: bool,
    clock: Instant,
    animation_due: Option<u64>,
}

impl Session {
    pub fn view(&self) -> Result<View> {
        View::new(self)
    }
}

impl View {
    pub fn new(session: &Session) -> Result<Self> {
        let replica = session.views.replica(session)?;
        let alternate_screen = replica.borrow().terminal.active_screen()? == Screen::Alternate;
        let renderer = vt::Renderer::new()?;
        let frame_capacity = Rc::new(Cell::new(super::resources::frame_capacity_bytes(
            &renderer.frame,
        )));
        let subscriptions = session.views.subscribe(&frame_capacity);
        Ok(Self {
            id: SessionId(uuid::Uuid::new_v4()),
            source: session.id(),
            review: None,
            replica,
            subscriptions,
            frame_capacity,
            revision_offset: 0,
            renderer,
            captured_revision: None,
            animation_revision: None,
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

    #[cfg(any(feature = "render-cpu", feature = "render-gpu"))]
    pub(crate) fn cursor_activity(&self) -> u64 {
        self.replica.borrow().gpu_activity
    }

    #[cfg(any(feature = "render-cpu", feature = "render-gpu"))]
    pub(crate) fn render_sync_metadata(
        &mut self,
    ) -> Result<crate::render_core::sync::SyncMetadata> {
        let replica = self.replica.borrow();
        replica.check()?;
        crate::render_core::sync::SyncMetadata::native(&replica.terminal)
    }

    #[cfg(any(feature = "render-cpu", feature = "render-gpu"))]
    pub(crate) fn release_render_sync(&mut self) -> Result<()> {
        let mut replica = self.replica.borrow_mut();
        replica.check()?;
        replica
            .terminal
            .set_mode(libghostty_vt::mode::Mode::SYNC_OUTPUT, false)?;
        replica.force_frame = true;
        replica.changed();
        self.captured_revision = None;
        Ok(())
    }

    #[cfg(feature = "accessibility")]
    pub(crate) fn with_terminal<R>(
        &self,
        visitor: impl FnOnce(&libghostty_vt::Terminal<'_, '_>) -> Result<R>,
    ) -> Result<R> {
        let replica = self.replica.borrow();
        replica.check()?;
        visitor(&replica.terminal)
    }

    #[cfg(feature = "accessibility")]
    pub(crate) fn accessibility_select_native(
        &mut self,
        revision: u64,
        selection: Option<crate::accessibility::NativeSelection>,
    ) -> Result<()> {
        if self.revision() != revision {
            return Err(crate::Error::new(
                crate::ErrorKind::Rejected,
                "stale accessibility revision",
            ));
        }
        self.detach()?;
        let mut replica = self.replica.borrow_mut();
        replica.check()?;
        crate::accessibility::set_native_selection(&replica.terminal, selection)?;
        replica.force_frame = true;
        replica.changed();
        Ok(())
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

    /// Borrow native Kitty pixels from this observer's active screen.
    /// Call `frame` first to advance animation and obtain current placement generations.
    /// The visitor cannot retain pixels beyond the native graphics borrow.
    pub fn with_image<R>(
        &self,
        id: u32,
        visitor: impl FnOnce(crate::ImageResource<'_>) -> R,
    ) -> Result<R> {
        let replica = self.replica.borrow();
        replica.check()?;
        crate::images::with_resource(&replica.terminal, id, visitor)
    }

    pub fn frame(&mut self) -> Result<&Frame> {
        self.frame_with_options(FrameOptions::default())
    }

    pub fn frame_with_options(&mut self, options: FrameOptions) -> Result<&Frame> {
        self.advance_animation()?;
        let mut replica = self.replica.borrow_mut();
        replica.check()?;
        let overscan = (options.overscan_above, options.overscan_below);
        let capture_changed = self.overscan != overscan;
        if self.captured_revision != Some(replica.revision) || capture_changed {
            let replica = &mut *replica;
            let alternate = replica.terminal.active_screen()? == Screen::Alternate;
            let screen_changed = alternate != self.alternate_screen;
            // A last surviving observer may still have missed earlier captures.
            let track_rows = Rc::strong_count(&self.replica) > 1 || !replica.row_stamps.is_empty();
            let shared = track_rows.then_some(vt::SharedRows {
                stamps: &mut replica.row_stamps,
                current: replica.revision,
                previous: if capture_changed {
                    None
                } else {
                    self.captured_revision
                },
            });
            let result = self.renderer.update(
                &replica.terminal,
                &mut replica.native_render,
                vt::RenderUpdate {
                    revision: replica.revision.wrapping_add(self.revision_offset),
                    force: replica.force_frame || capture_changed,
                    screen_changed,
                    capture: Some(options),
                    shared,
                },
            );
            self.frame_capacity.set(
                super::resources::frame_capacity_bytes(&self.renderer.frame)
                    .saturating_add(self.renderer.scratch_capacity_bytes()),
            );
            result?;
            replica.force_frame = false;
            self.alternate_screen = alternate;
            self.overscan = overscan;
            self.captured_revision = Some(replica.revision);
        }
        Ok(&self.renderer.frame)
    }

    fn advance_animation(&mut self) -> Result<()> {
        let mut replica = self.replica.borrow_mut();
        replica.check()?;
        let now = self.clock.elapsed().as_millis().min(u128::from(u64::MAX)) as u64;
        let animation = self.animation_due.is_some_and(|due| now >= due);
        if animation || self.animation_revision != Some(replica.revision) {
            self.animation_due = replica.terminal.kitty_graphics()?.tick_animation(now)?;
            if animation {
                // Animation is not user activity and must not restart cursor blink.
                replica.revision = replica.revision.wrapping_add(1);
            }
            self.animation_revision = Some(replica.revision);
        }
        Ok(())
    }

    pub fn next_deadline(&self) -> Option<Instant> {
        self.animation_due
            .and_then(|ms| self.clock.checked_add(Duration::from_millis(ms)))
    }
}

#[cfg(test)]
mod tests;
