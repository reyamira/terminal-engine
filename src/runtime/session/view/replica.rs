use super::{
    View,
    frames::{CapturedFrame, FrameMemory, RecycledFrame},
};
use crate::{
    Result,
    model::{CursorDefaults, Theme, dimensions},
    session::{Session, inspection::apply_cursor_defaults, resources},
    vt,
};
use libghostty_vt::{
    Terminal,
    render::RenderState,
    search::{MatchBuffer, Search},
    terminal::ScrollViewport,
};
use std::{
    cell::RefCell,
    collections::HashSet,
    mem::size_of,
    rc::{Rc, Weak},
};

pub(super) struct Replica {
    pub(super) terminal: Terminal<'static, 'static>,
    pub(super) native_render: RenderState<'static>,
    pub(super) search: Search<'static>,
    pub(super) matches: MatchBuffer,
    pub(super) columns: u32,
    pub(super) rows: u32,
    pub(super) revision: u64,
    #[cfg(any(
        feature = "native-offscreen",
        feature = "render-cpu",
        feature = "render-gpu"
    ))]
    pub(super) gpu_activity: u64,
    pub(super) force_frame: bool,
    pub(super) shareable: bool,
    pub(super) row_stamps: Vec<u64>,
    pub(super) captures: Vec<CapturedFrame>,
    pub(super) recycled_frame: Option<RecycledFrame>,
    pub(super) next_capture_id: u64,
    cursor_defaults: CursorDefaults,
    error: Option<crate::Error>,
}

impl View {
    #[cfg(any(feature = "render-cpu", feature = "render-gpu"))]
    pub(crate) fn with_render_search<T>(
        &mut self,
        read: impl FnOnce(&Terminal<'_, '_>, &mut Search<'_>, &mut MatchBuffer) -> Result<T>,
    ) -> Result<T> {
        let mut replica = self.replica.borrow_mut();
        replica.check()?;
        let Replica {
            terminal,
            search,
            matches,
            ..
        } = &mut *replica;
        read(terminal, search, matches)
    }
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
        let mut terminal = vt::decode_snapshot(
            &snapshot,
            source.kitty_image_storage_limit()?,
            Some(source.continuation_max_bytes()?),
            source.scrollback_max_bytes()?,
            source.scrollback_max_lines()?,
        )?;
        libghostty_vt::terminal::image_exchange::share_snapshot(source, &mut terminal);
        terminal.set_kitty_image_from_file_allowed(false)?;
        terminal.set_kitty_image_temp_file_dir(None)?;
        terminal.set_kitty_image_from_shared_mem_allowed(false)?;
        vt::apply_theme(&mut terminal, &vt::default_theme(source)?)?;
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
            #[cfg(any(
                feature = "native-offscreen",
                feature = "render-cpu",
                feature = "render-gpu"
            ))]
            gpu_activity: 1,
            force_frame: true,
            shareable: true,
            row_stamps: Vec::new(),
            captures: Vec::new(),
            recycled_frame: None,
            next_capture_id: 1,
            cursor_defaults,
            error: None,
        })
    }

    pub(super) fn check(&self) -> Result<()> {
        match &self.error {
            Some(error) => Err(error.clone()),
            None => Ok(()),
        }
    }

    pub(super) fn changed(&mut self) {
        self.revision = self.revision.wrapping_add(1);
        #[cfg(any(
            feature = "native-offscreen",
            feature = "render-cpu",
            feature = "render-gpu"
        ))]
        {
            self.gpu_activity = self.gpu_activity.wrapping_add(1);
        }
    }
}

/// Owner-side Kitty image decodes, before placement and GPU upload.
/// Excludes transport I/O, protocol queries and failed decodes.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
#[non_exhaustive]
pub struct ImageDecodeStats {
    /// Completed root images and animation frame payloads.
    pub images: u64,
    pub decoded_bytes: u64,
    /// Elapsed time in decompression, format decoding and pixel validation.
    pub decode_time: std::time::Duration,
}

impl Session {
    /// Start fresh counters when enabling tracking. Disabled by default.
    pub fn set_image_decode_tracking(&mut self, enabled: bool) {
        self.views.decode = enabled.then(ImageDecodeStats::default);
    }

    pub fn image_decode_stats(&self) -> Option<ImageDecodeStats> {
        self.views.decode
    }
}

/// Session-owned weak subscriptions. No view keeps its source session alive.
#[derive(Default)]
pub(crate) struct ViewFeed {
    replicas: Rc<RefCell<Vec<Weak<RefCell<Replica>>>>>,
    frames: RefCell<Vec<Weak<RefCell<FrameMemory>>>>,
    decode: Option<ImageDecodeStats>,
}

impl ViewFeed {
    pub(super) fn replica(&self, session: &Session) -> Result<Rc<RefCell<Replica>>> {
        match self.shared() {
            Some(replica) => Ok(replica),
            None => {
                let replica = Rc::new(RefCell::new(Replica::snapshot(
                    &session.terminal,
                    session.columns,
                    session.rows,
                    session.cursor_defaults,
                )?));
                self.attach(&replica);
                Ok(replica)
            }
        }
    }

    pub(super) fn subscribe(
        &self,
        frame_capacity: &Rc<RefCell<FrameMemory>>,
    ) -> Weak<RefCell<Vec<Weak<RefCell<Replica>>>>> {
        let mut frames = self.frames.borrow_mut();
        frames.retain(|frame| frame.strong_count() != 0);
        frames.push(Rc::downgrade(frame_capacity));
        Rc::downgrade(&self.replicas)
    }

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

    pub(crate) fn memory_usage(
        &self,
        source: &Terminal<'_, '_>,
    ) -> Result<resources::ViewMemoryAccounting> {
        use libghostty_vt::terminal::image_exchange::duplicate_bytes;
        let mut replicas = self.replicas.borrow_mut();
        replicas.retain(|replica| replica.strong_count() != 0);
        let mut frames = self.frames.borrow_mut();
        frames.retain(|frame| frame.strong_count() != 0);
        let mut usage = resources::ViewMemoryAccounting {
            // Frame snapshots can belong to both a replica cache and several views.
            accounted_rust_capacity_bytes: size_of::<RefCell<Vec<Weak<RefCell<Replica>>>>>()
                + 2 * size_of::<usize>()
                + replicas.capacity() * size_of::<Weak<RefCell<Replica>>>()
                + frames.capacity() * size_of::<Weak<RefCell<FrameMemory>>>(),
            ..Default::default()
        };
        let mut captured = HashSet::new();
        let mut pixels = HashSet::new();
        if !replicas.is_empty() {
            duplicate_bytes(source, &mut pixels);
        }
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
                .saturating_add(native.alternate.image_bytes)
                .saturating_sub(duplicate_bytes(&replica.terminal, &mut pixels));
            usage.accounted_rust_capacity_bytes = usage
                .accounted_rust_capacity_bytes
                .saturating_add(size_of::<RefCell<Replica>>() + 2 * size_of::<usize>())
                .saturating_add(replica.row_stamps.capacity() * size_of::<u64>())
                .saturating_add(replica.captures.capacity() * size_of::<CapturedFrame>())
                .saturating_add(
                    replica
                        .recycled_frame
                        .as_ref()
                        .map_or(0, |buffer| resources::frame_capacity_bytes(&buffer.frame)),
                )
                .saturating_add(
                    replica
                        .error
                        .as_ref()
                        .map_or(0, crate::Error::heap_capacity_bytes),
                );
            for capture in &replica.captures {
                if let Some(frame) = capture.frame.upgrade()
                    && captured.insert(Rc::as_ptr(&frame))
                {
                    usage.accounted_rust_capacity_bytes = usage
                        .accounted_rust_capacity_bytes
                        .saturating_add(resources::frame_capacity_bytes(&frame))
                        .saturating_add(size_of::<crate::Frame>() + 2 * size_of::<usize>());
                } else if captured.insert(capture.frame.as_ptr()) {
                    // An expired weak cache entry still owns its Rc allocation.
                    usage.accounted_rust_capacity_bytes = usage
                        .accounted_rust_capacity_bytes
                        .saturating_add(size_of::<crate::Frame>() + 2 * size_of::<usize>());
                }
            }
        }
        for frame in frames.iter().filter_map(Weak::upgrade) {
            usage.count += 1;
            let frame = frame.borrow();
            usage.accounted_rust_capacity_bytes = usage
                .accounted_rust_capacity_bytes
                .saturating_add(size_of::<RefCell<FrameMemory>>() + 2 * size_of::<usize>())
                .saturating_add(frame.private_capacity);
            if let Some(shared) = frame.shared.upgrade()
                && captured.insert(Rc::as_ptr(&shared))
            {
                usage.accounted_rust_capacity_bytes = usage
                    .accounted_rust_capacity_bytes
                    .saturating_add(resources::frame_capacity_bytes(&shared))
                    .saturating_add(size_of::<crate::Frame>() + 2 * size_of::<usize>());
            }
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

    // Stop at the native APC boundary so two images in one read never
    // overwrite each other's transfer. No output log or pathname is retained.
    pub(crate) fn write(
        &mut self,
        terminal: &mut Terminal<'_, '_>,
        bytes: &[u8],
        boundaries: libghostty_vt::terminal::Boundary,
        capture: bool,
        replay: bool,
        image: Option<libghostty_vt::terminal::image_exchange::DecodedImage<'_>>,
    ) -> Result<(
        Option<libghostty_vt::terminal::WriteStop>,
        Option<crate::AcquiredImage>,
        bool,
    )> {
        use libghostty_vt::terminal::image_exchange::ImageTurn;
        let share = !self.replicas.borrow().is_empty();
        if !share && !capture && !replay && self.decode.is_none() {
            return Ok((terminal.vt_write_until(bytes, boundaries)?, None, false));
        }
        let mut turn = if replay {
            ImageTurn::replay(terminal, bytes, boundaries, image)?
        } else {
            ImageTurn::capture(
                terminal,
                bytes,
                boundaries,
                share || capture,
                self.decode.is_some(),
            )?
        };
        if let (Some(stats), Some((bytes, elapsed))) = (&mut self.decode, turn.decoded) {
            stats.images = stats.images.saturating_add(1);
            stats.decoded_bytes = stats.decoded_bytes.saturating_add(bytes as u64);
            stats.decode_time = stats.decode_time.saturating_add(elapsed);
        }
        if share {
            self.update(|replica| {
                turn.mirror(&mut replica.terminal);
                Ok(())
            });
        }
        let resource = turn.acquired();
        let completed_external = resource.is_some();
        let acquired = if capture {
            resource.map(crate::AcquiredImage::acquire)
        } else {
            None
        };
        Ok((turn.stop, acquired, completed_external))
    }

    pub(crate) fn resize(&self, columns: u32, rows: u32, cell_width: u32, cell_height: u32) {
        self.update(|replica| {
            let (native_columns, native_rows) = dimensions(columns, rows)?;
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

    pub(crate) fn set_resource_limits(&self, limits: &resources::SessionResourceLimits) {
        self.update(|replica| {
            limits.apply_native(&mut replica.terminal)?;
            replica.force_frame = true;
            Ok(())
        });
    }

    pub(crate) fn compress_scrollback(
        &self,
        status: &mut resources::ScrollbackCompression,
    ) -> Result<()> {
        for replica in self.replicas.borrow().iter().filter_map(Weak::upgrade) {
            let mut replica = replica.borrow_mut();
            replica.check()?;
            status.include(&mut replica.terminal)?;
        }
        Ok(())
    }
}

impl View {
    pub(super) fn detach(&mut self) -> Result<()> {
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
        #[cfg(any(
            feature = "native-offscreen",
            feature = "render-cpu",
            feature = "render-gpu"
        ))]
        {
            replacement.gpu_activity = replica.gpu_activity;
        }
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
        self.capture_id = None;
        Ok(())
    }
}
