use super::{View, replica::Replica};
use crate::{Frame, FrameOptions, FrameRow, Result, vt};
use libghostty_vt::screen::Screen;
use std::rc::{Rc, Weak};

pub(super) struct FrameMemory {
    pub(super) private_capacity: usize,
    pub(super) shared: Weak<Frame>,
}

pub(super) struct CapturedFrame {
    pub(super) frame: Weak<Frame>,
    id: u64,
    previous: Option<u64>,
    native_revision: u64,
    revision_offset: u64,
    overscan: (u16, u16),
}

pub(super) struct RecycledFrame {
    pub(super) frame: Frame,
    native_revision: Option<u64>,
}

fn recycle(replica: &mut Replica, frame: Option<Rc<Frame>>, native_revision: Option<u64>) {
    if let Some(frame) = frame
        && let Ok(frame) = Rc::try_unwrap(frame)
    {
        replica.recycled_frame = Some(RecycledFrame {
            frame,
            native_revision,
        });
    }
}

fn same_row(row: &FrameRow, previous: &FrameRow) -> bool {
    row.index == previous.index
        && row.viewport_y == previous.viewport_y
        && row.id == previous.id
        && row.wrapped == previous.wrapped
        && row.cells == previous.cells
}

// A recycled buffer can be older than this observer's last capture. Preserve
// revisions against that capture, not against whichever buffer became free.
fn preserve_row_revisions(frame: &mut Frame, previous: &Frame) {
    for (index, row) in frame.lines.iter_mut().enumerate() {
        row.revision = previous
            .lines
            .get(index)
            .filter(|previous| same_row(row, previous))
            .map_or(frame.revision, |previous| previous.revision);
    }
    for row in &mut frame.overscan_lines {
        row.revision = previous
            .overscan_lines
            .iter()
            .find(|previous| previous.viewport_y == row.viewport_y && same_row(row, previous))
            .map_or(frame.revision, |previous| previous.revision);
    }
}

impl View {
    pub(super) fn current_frame(&self) -> &Frame {
        self.shared_frame.as_deref().unwrap_or(&self.renderer.frame)
    }

    fn account_frame(&self) {
        let mut memory = self.frame_capacity.borrow_mut();
        memory.private_capacity =
            super::super::resources::frame_capacity_bytes(&self.renderer.frame)
                .saturating_add(self.renderer.scratch_capacity_bytes());
        memory.shared = self
            .shared_frame
            .as_ref()
            .map_or_else(Weak::new, Rc::downgrade);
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
        let revision = replica.revision.wrapping_add(self.revision_offset);
        if self.captured_revision != Some(replica.revision)
            || self.current_frame().revision != revision
            || capture_changed
        {
            let replica = &mut *replica;
            let alternate = replica.terminal.active_screen()? == Screen::Alternate;
            let screen_changed = alternate != self.alternate_screen;
            let image_screen = self
                .current_frame()
                .image_screen
                .wrapping_add(u64::from(screen_changed));
            if let Some((frame, id)) = replica.captures.iter().find_map(|capture| {
                (capture.native_revision == replica.revision
                    && capture.revision_offset == self.revision_offset
                    && capture.overscan == overscan
                    && capture.previous == self.capture_id)
                    .then(|| capture.frame.upgrade())
                    .flatten()
                    .filter(|frame| frame.image_screen == image_screen)
                    .map(|frame| (frame, capture.id))
            }) {
                let previous = self.shared_frame.replace(frame);
                recycle(replica, previous, self.captured_revision);
                self.capture_id = Some(id);
            } else {
                let mut previous = self.shared_frame.take();
                // Recycle a snapshot only after every observer releases it. One
                // spare lets synchronized observers alternate buffers without
                // reallocating their cell strings on each output revision.
                let exclusive = previous
                    .as_ref()
                    .is_some_and(|frame| Rc::strong_count(frame) == 1);
                let buffer_revision = if exclusive {
                    self.renderer.frame = Rc::try_unwrap(previous.take().expect("previous frame"))
                        .expect("unshared frame");
                    self.captured_revision
                } else if let Some(buffer) = replica.recycled_frame.take() {
                    self.renderer.frame = buffer.frame;
                    buffer.native_revision
                } else if let Some(previous) = &previous {
                    self.renderer.frame = previous.as_ref().clone();
                    self.captured_revision
                } else {
                    None
                };
                self.renderer.frame.image_screen =
                    image_screen.wrapping_sub(u64::from(screen_changed));
                // Placements belong to the selected buffer, not this renderer's
                // previous image iterator state.
                self.renderer.images.generation = None;
                let result = self.renderer.update(
                    &replica.terminal,
                    &mut replica.native_render,
                    vt::RenderUpdate {
                        revision,
                        force: replica.force_frame || capture_changed,
                        screen_changed,
                        capture: Some(options),
                        shared: Some(vt::SharedRows {
                            stamps: &mut replica.row_stamps,
                            current: replica.revision,
                            previous: buffer_revision,
                        }),
                    },
                );
                if let Err(error) = result {
                    self.shared_frame = previous;
                    self.account_frame();
                    return Err(error);
                }
                if let Some(previous) = &previous {
                    preserve_row_revisions(&mut self.renderer.frame, previous);
                } else if self.captured_revision.is_none() {
                    for row in self
                        .renderer
                        .frame
                        .lines
                        .iter_mut()
                        .chain(&mut self.renderer.frame.overscan_lines)
                    {
                        row.revision = self.renderer.frame.revision;
                    }
                }
                let frame = Rc::new(std::mem::take(&mut self.renderer.frame));
                let id = replica.next_capture_id;
                replica.next_capture_id = id.wrapping_add(1);
                replica.captures.push(CapturedFrame {
                    frame: Rc::downgrade(&frame),
                    id,
                    previous: self.capture_id,
                    native_revision: replica.revision,
                    revision_offset: self.revision_offset,
                    overscan,
                });
                self.shared_frame = Some(frame);
                self.capture_id = Some(id);
                recycle(replica, previous, self.captured_revision);
            }
            replica.force_frame = false;
            self.alternate_screen = alternate;
            self.overscan = overscan;
            self.captured_revision = Some(replica.revision);
            replica
                .captures
                .retain(|capture| capture.frame.strong_count() != 0);
            self.account_frame();
        }
        drop(replica);
        Ok(self.current_frame())
    }
}
