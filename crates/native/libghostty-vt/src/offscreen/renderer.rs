//! Terminal attachment, native rendering, presentation timing, and recovery.

use super::ffi::{
    NativeHold, NativePixels, gizmo_gpu_appearance, gizmo_gpu_copy_search, gizmo_gpu_device_lost,
    gizmo_gpu_device_state, gizmo_gpu_font, gizmo_gpu_free, gizmo_gpu_hold_state,
    gizmo_gpu_ime_rect, gizmo_gpu_info, gizmo_gpu_lease_latest, gizmo_gpu_limits, gizmo_gpu_new,
    gizmo_gpu_poison, gizmo_gpu_preedit, gizmo_gpu_readback, gizmo_gpu_release, gizmo_gpu_render,
    gizmo_gpu_search, gizmo_gpu_stats, native_error,
};
use super::{
    GpuAppearance, GpuDeviceState, GpuEglContext, GpuError, GpuErrorKind, GpuFontOptions, GpuFrame,
    GpuFrameInfo, GpuPixels, Result, frame::pixels,
};
use crate::{Terminal, render::RenderState};
use std::{
    ffi::{CStr, c_void},
    marker::PhantomData,
    ptr::NonNull,
    rc::Rc,
    time::{Duration, Instant},
};

/// Native font cell dimensions in physical pixels at the configured DPI.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct GpuMetrics {
    /// Cell width in pixels.
    pub width: u32,
    /// Cell height in pixels.
    pub height: u32,
}

/// Queried physical-pixel limits for this renderer's current OpenGL context.
/// Frames use textures and a viewport, not renderbuffers. Intersect their limits
/// with the consumer's own limits before fitting whole terminal cells.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GpuRenderLimits {
    /// `GL_MAX_TEXTURE_SIZE`, applied to both texture dimensions.
    pub texture_size: u32,
    /// `GL_MAX_RENDERBUFFER_SIZE`, reported for diagnostics, not used for texture targets.
    pub renderbuffer_size: u32,
    /// First component of `GL_MAX_VIEWPORT_DIMS`.
    pub viewport_width: u32,
    /// Second component of `GL_MAX_VIEWPORT_DIMS`.
    pub viewport_height: u32,
}

/// Composition caret cell rectangle in physical, top-left texture pixels.
/// During composition it covers the final visible native preedit cell.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GpuImeRect {
    /// Left edge.
    pub x: u32,
    /// Top edge.
    pub y: u32,
    /// Cell width.
    pub width: u32,
    /// Cell height.
    pub height: u32,
}

/// Measured native work, including actual dirty rows and synchronization calls.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct GpuStats {
    /// Render requests reaching the native adapter.
    pub requests: u64,
    /// Native renderer updates, excluding unchanged requests.
    pub updates: u64,
    /// Completed native draws.
    pub draws: u64,
    /// Requests that produced no new frame.
    pub skipped: u64,
    /// Rows with new native generations consumed by this renderer.
    pub dirty_rows: u64,
    /// Updates requiring full native cell rebuilding.
    pub full_updates: u64,
    /// Explicit producer diagnostic readbacks.
    pub readbacks: u64,
    /// Issued exclusive frame leases.
    pub leases: u64,
    /// Successfully released leases.
    pub releases: u64,
    /// Actual producer GLsync objects created.
    pub producer_fences: u64,
    /// Consumer GLsync objects returned for reuse synchronization.
    pub consumer_fences: u64,
    /// Actual server-side GL waits.
    pub waits: u64,
    /// Failed native rendering requests.
    pub failures: u64,
}

/// Native mode-2026 scheduling, following Ghostty's one-second reset timer.
/// The caller must wake at the deadline and call render, including while hidden.
/// Expiry clears the terminal mode before presentation resumes.
#[derive(Clone, Copy, Debug, Default)]
pub struct GpuSynchronizedOutput {
    /// Latest native mode value observed by render, including hidden calls.
    pub active: bool,
    /// Fixed expiry while holding; none after mode end or timeout.
    pub deadline: Option<Instant>,
    /// The most recently observed hold ended through the reset timeout.
    pub timed_out: bool,
}

/// One renderer per terminal identity, with independent native caches.
/// Multiple renderers share a reference-counted EGL device/display.
/// No terminal or application pointer survives a rendering call.
#[derive(Debug)]
pub struct GpuRenderer {
    context: Option<NonNull<c_void>>,
    metrics: GpuMetrics,
    terminal_id: Option<u64>,
    font: GpuFontOptions,
    appearance: GpuAppearance,
    preedit: String,
    external: Option<GpuEglContext>,
    external_group: u64,
    pub(super) poisoned: bool,
    visible: bool,
    blink_visible: bool,
    blink_due: Option<Instant>,
    activity: Option<u64>,
    pub(super) orphaned_completion: Option<*mut c_void>,
    synchronized_output: GpuSynchronizedOutput,
    hold_epoch: Option<u64>,
    thread_bound: PhantomData<Rc<()>>,
}
impl GpuRenderer {
    /// Create an owned surfaceless EGL renderer. No user configuration loads.
    pub fn new(family: &str, points: f32) -> Result<Self> {
        Self::create(family, points, None, 1)
    }
    /// Share with an external EGL host. The host retains display ownership.
    ///
    /// # Safety
    /// All EGL handles must be valid OpenGL 4.3 objects on this thread.
    /// Keep the display and sharing context live until this renderer closes.
    /// Callers must not destroy, concurrently use, or switch their API to GLES.
    pub unsafe fn from_egl(family: &str, points: f32, host: GpuEglContext) -> Result<Self> {
        // SAFETY: The caller supplies the same lifetime and sharing guarantees.
        unsafe { Self::from_egl_in_group(family, points, host, host.context as u64) }
    }
    /// Import contexts that the caller declares belong to one EGL share group.
    /// Use the same nonzero key for every context in that group.
    ///
    /// # Safety
    /// All `from_egl` lifetime rules apply. Equal keys must identify genuinely
    /// shared contexts on the same display, never unrelated GL namespaces.
    pub unsafe fn from_egl_in_group(
        family: &str,
        points: f32,
        host: GpuEglContext,
        group: u64,
    ) -> Result<Self> {
        if host.display.is_null() || host.context.is_null() || group == 0 {
            return Err(GpuError::new(
                GpuErrorKind::InvalidInput,
                "EGL host needs a display, context, and group key",
            ));
        }
        Self::create(family, points, Some(host), group)
    }
    fn create(
        family: &str,
        points: f32,
        external: Option<GpuEglContext>,
        external_group: u64,
    ) -> Result<Self> {
        Self::create_with_options(
            &GpuFontOptions {
                family: family.into(),
                points,
                ..GpuFontOptions::default()
            },
            external,
            external_group,
        )
    }
    fn create_with_options(
        font: &GpuFontOptions,
        external: Option<GpuEglContext>,
        external_group: u64,
    ) -> Result<Self> {
        let family = font.validate()?;
        let mut context = std::ptr::null_mut();
        let mut metrics = GpuMetrics::default();
        // SAFETY: Native code copies font options; external lifetimes are the
        // caller's explicit unsafe contract. No Rust object layout crosses FFI.
        if unsafe {
            gizmo_gpu_new(
                family.as_ptr(),
                font.points,
                font.dpi_x,
                font.dpi_y,
                external
                    .as_ref()
                    .map_or(std::ptr::null(), std::ptr::from_ref),
                external_group,
                &mut context,
                &mut metrics,
            )
        } != 0
        {
            return Err(native_error("cannot create Ghostty EGL renderer"));
        }
        Ok(Self {
            context: NonNull::new(context),
            metrics,
            terminal_id: None,
            font: font.clone(),
            appearance: GpuAppearance::default(),
            preedit: String::new(),
            external,
            external_group,
            poisoned: false,
            visible: true,
            blink_visible: true,
            blink_due: None,
            activity: None,
            orphaned_completion: None,
            synchronized_output: GpuSynchronizedOutput::default(),
            hold_epoch: None,
            thread_bound: PhantomData,
        })
    }
    pub(super) fn raw(&self) -> Result<*mut c_void> {
        self.context
            .map(NonNull::as_ptr)
            .ok_or("renderer is closed".into())
    }
    fn require_renderable(&self) -> Result<()> {
        if self.device_state()?.is_lost() {
            return Err(GpuError::new(
                GpuErrorKind::DeviceLost,
                "GPU device group is lost; explicit recovery is required",
            ));
        }
        if self.poisoned {
            return Err(GpuError::new(
                GpuErrorKind::RecoveryRequired,
                "renderer is poisoned; recover or close it",
            ));
        }
        Ok(())
    }
    /// Attach an independent observer, retaining its context, font, and appearance.
    /// Changing terminal identity clears old content, highlights, and composition.
    pub fn attach(&mut self, terminal: &Terminal<'_, '_>) -> Result<()> {
        self.raw()?;
        if self.terminal_id == Some(terminal.id) {
            return Ok(());
        }
        if self.terminal_id.is_some() {
            self.detach()?;
        }
        self.terminal_id = Some(terminal.id);
        Ok(())
    }
    /// Native font cell size.
    pub fn metrics(&self) -> GpuMetrics {
        self.metrics
    }
    /// Text baseline in physical pixels from the top of the current font cell.
    pub fn baseline(&self) -> Result<u32> {
        // SAFETY: The live, owner-thread context retains its current font grid.
        Ok(unsafe { super::ffi::gizmo_gpu_baseline(self.raw()?) })
    }
    /// Cached device limits, queried with this renderer's context current at creation.
    /// Reading them neither enters a context nor executes GPU work.
    pub fn render_limits(&self) -> Result<GpuRenderLimits> {
        let mut limits = GpuRenderLimits::default();
        // SAFETY: This reads only the retained owner-thread CPU record.
        unsafe { gizmo_gpu_limits(self.raw()?, &mut limits) };
        Ok(limits)
    }
    /// Accepted font settings, retained across explicit recovery.
    pub fn font_options(&self) -> &GpuFontOptions {
        &self.font
    }
    /// Replace the native font grid without replacing the EGL context or hosts.
    /// Resize the terminal/PTY with these measured physical cell dimensions.
    pub fn set_font(&mut self, font: &GpuFontOptions) -> Result<GpuMetrics> {
        let family = font.validate()?;
        if self.font == *font {
            self.raw()?;
            return Ok(self.metrics);
        }
        let mut metrics = GpuMetrics::default();
        // SAFETY: Exclusive access excludes leases; native builds before switching grids.
        if unsafe {
            gizmo_gpu_font(
                self.raw()?,
                family.as_ptr(),
                font.points,
                font.dpi_x,
                font.dpi_y,
                &mut metrics,
            )
        } != 0
        {
            return Err(native_error("cannot replace GPU font"));
        }
        self.font = font.clone();
        self.metrics = metrics;
        Ok(metrics)
    }
    /// Accepted renderer-only appearance.
    pub fn appearance(&self) -> &GpuAppearance {
        &self.appearance
    }
    /// Apply native renderer style without changing terminal colors or capture generations.
    pub fn set_appearance(&mut self, appearance: &GpuAppearance) -> Result<()> {
        let native = appearance.native()?;
        if self.appearance == *appearance {
            self.raw()?;
            return Ok(());
        }
        // SAFETY: Native receives a validated, synchronous POD copy.
        if unsafe { gizmo_gpu_appearance(self.raw()?, &native) } != 0 {
            return Err(native_error("cannot change GPU appearance"));
        }
        self.appearance = appearance.clone();
        Ok(())
    }
    /// Current host-owned composition text. This never enters terminal input.
    pub fn preedit(&self) -> &str {
        &self.preedit
    }
    /// Set plain UTF-8 native preedit. Empty text clears it, including after commit.
    /// Graphemes use Ghostty's terminal widths and font shaping. Standalone
    /// zero-width clusters and C0/C1 controls have no display cells.
    /// The visible suffix shifts left at the right edge without splitting a
    /// grapheme. Native preedit has no internal caret, selection, or rich styles.
    pub fn set_preedit(&mut self, text: &str) -> Result<()> {
        if self.preedit == text {
            self.raw()?;
            return Ok(());
        }
        // SAFETY: UTF-8 bytes live through the call; native owns converted codepoints.
        if unsafe { gizmo_gpu_preedit(self.raw()?, text.as_ptr(), text.len()) } != 0 {
            return Err(native_error("cannot change GPU preedit"));
        }
        self.preedit.clear();
        self.preedit.push_str(text);
        Ok(())
    }
    /// Copy existing native search highlights; `None` clears them.
    /// Feed the search before calling this after terminal or viewport changes.
    /// No terminal or search handle survives the call.
    pub fn set_search(
        &mut self,
        terminal: &Terminal<'_, '_>,
        search: Option<&crate::search::Search<'_>>,
    ) -> Result<()> {
        if self.terminal_id.is_some_and(|id| id != terminal.id) {
            return Err("renderer belongs to another terminal; detach first".into());
        }
        let handle = match search {
            Some(search) => search.gpu_handle(terminal)?,
            None => std::ptr::null_mut(),
        };
        // SAFETY: Validated canonical handles live through the synchronous native copy.
        if unsafe { gizmo_gpu_search(self.raw()?, terminal.inner.as_raw(), handle) } != 0 {
            return Err(native_error("cannot change GPU search highlights"));
        }
        self.terminal_id = Some(terminal.id);
        Ok(())
    }
    /// Native cursor/composition cell, absent when hidden or outside the viewport.
    /// Convert physical texture pixels to host logical/screen coordinates yourself.
    /// Capture may update, but does not clear another consumer's pending dirty rows.
    pub fn ime_rect<'alloc>(
        &self,
        terminal: &mut Terminal<'alloc, '_>,
        state: &mut RenderState<'alloc>,
    ) -> Result<Option<GpuImeRect>> {
        if self.terminal_id.is_some_and(|id| id != terminal.id) {
            return Err("renderer belongs to another terminal; detach first".into());
        }
        let raw = self.raw()?;
        if !self.visible {
            return Ok(None);
        }
        state.update(terminal)?;
        let mut rect = GpuImeRect::default();
        let mut visible = false;
        // SAFETY: Both canonical handles live through this synchronous read.
        if unsafe { gizmo_gpu_ime_rect(raw, state.gpu_handle(), &mut rect, &mut visible) } != 0 {
            return Err(native_error("cannot query GPU composition caret"));
        }
        Ok(visible.then_some(rect))
    }
    /// Whether rendering requires explicit recovery.
    pub fn is_poisoned(&self) -> bool {
        self.poisoned
    }
    /// Actual OpenGL identity strings and queried texture, renderbuffer, and viewport limits.
    pub fn graphics_info(&self) -> Result<&str> {
        // SAFETY: Immutable native string lives until exclusive close.
        unsafe { CStr::from_ptr(gizmo_gpu_info(self.raw()?)) }
            .to_str()
            .map_err(|error| GpuError::with_source(GpuErrorKind::InvalidData, error))
    }
    /// Observed adapter counters.
    pub fn stats(&self) -> Result<GpuStats> {
        let mut out = GpuStats::default();
        // SAFETY: Both objects live through this synchronous call.
        unsafe { gizmo_gpu_stats(self.raw()?, &mut out) };
        Ok(out)
    }
    /// Current group generation, including losses reported by another host.
    pub fn device_state(&self) -> Result<GpuDeviceState> {
        let mut out = GpuDeviceState::default();
        // SAFETY: This only reads the retained native device state.
        unsafe { gizmo_gpu_device_state(self.raw()?, &mut out) };
        Ok(out)
    }
    /// Notify all consumers of this device generation. This injects no fault.
    pub fn notify_device_loss(&self) -> Result<()> {
        // SAFETY: This atomically marks the shared generation without GL calls.
        unsafe { gizmo_gpu_device_lost(self.raw()?) };
        Ok(())
    }
    /// Mode-reset timeout used by pinned Ghostty's termio timer.
    pub const fn synchronized_output_timeout() -> Duration {
        Duration::from_secs(1)
    }
    /// Latest observed hold state. Terminal input and capture never wait for it.
    pub fn synchronized_output(&self) -> GpuSynchronizedOutput {
        self.synchronized_output
    }
    fn observe_synchronized_output(&mut self, active: bool, native: NativeHold) {
        let now = Instant::now();
        if self.hold_epoch != Some(native.epoch) {
            self.synchronized_output = GpuSynchronizedOutput::default();
            self.hold_epoch = Some(native.epoch);
        }
        let state = &mut self.synchronized_output;
        if !active {
            *state = GpuSynchronizedOutput::default();
            return;
        }
        if !state.active {
            state.active = true;
            let remaining = Self::synchronized_output_timeout()
                .saturating_sub(Duration::from_nanos(native.elapsed_ns));
            state.deadline = Some(now + remaining);
        }
        if state.deadline.is_some_and(|due| now >= due) {
            state.deadline = None;
            state.timed_out = true;
        }
    }
    /// Hidden consumers stop rendering and blink timers, not caller animation ticks.
    pub fn set_visible(&mut self, visible: bool) {
        if self.visible == visible {
            return;
        }
        self.visible = visible;
        if !visible {
            self.blink_due = None;
        } else {
            self.activity = None;
        }
    }
    /// Next caller-driven wake, including native mode reset while hidden.
    /// A mode-reset deadline takes precedence over cursor deadlines.
    pub fn next_deadline(&self) -> Option<Instant> {
        self.synchronized_output
            .deadline
            .or(if self.visible { self.blink_due } else { None })
    }
    fn cursor_phase(&mut self, blinking: bool, revision: u64) -> bool {
        let now = Instant::now();
        if !blinking {
            self.blink_due = None;
            self.blink_visible = true;
        } else if self.activity != Some(revision) || self.blink_due.is_none() {
            self.blink_visible = true;
            self.blink_due = Some(now + Duration::from_millis(600));
        } else if self.blink_due.is_some_and(|due| now >= due) {
            self.blink_visible = !self.blink_visible;
            self.blink_due = Some(now + Duration::from_millis(600));
        }
        self.activity = Some(revision);
        self.blink_visible
    }
    /// Borrow the real terminal and canonical native capture for one update.
    /// `revision` tracks I/O or user activity, not animation ticks. This keeps
    /// cursor deadlines independent of continuously changing Kitty images.
    /// Unchanged calls return None. The caller owns output and Kitty deadlines.
    pub fn render<'a, 'alloc, 'cb>(
        &'a mut self,
        terminal: &mut Terminal<'alloc, 'cb>,
        state: &mut RenderState<'alloc>,
        blinking: bool,
        revision: u64,
    ) -> Result<Option<GpuFrame<'a>>> {
        self.require_renderable()?;
        if self.terminal_id.is_some_and(|id| id != terminal.id) {
            return Err("renderer belongs to another terminal; detach first".into());
        }
        let mut hold = NativeHold::default();
        // SAFETY: The real C terminal owns the native hold epoch and clock.
        if unsafe { gizmo_gpu_hold_state(terminal.inner.as_raw(), &mut hold) } != 0 {
            return Err(native_error("cannot read native presentation hold"));
        }
        self.observe_synchronized_output(terminal.mode(crate::mode::Mode::SYNC_OUTPUT)?, hold);
        if self.synchronized_output.active && self.synchronized_output.timed_out {
            terminal.set_mode(crate::mode::Mode::SYNC_OUTPUT, false)?;
            self.synchronized_output.active = false;
        }
        self.terminal_id = Some(terminal.id);
        // Ensures a caller cannot pair a stale capture with another terminal.
        // The native coordinator preserves lazy agent dirty bits and advances
        // row generations only for newly captured changes.
        state.update(terminal)?;
        if !self.visible || self.synchronized_output.deadline.is_some() {
            return Ok(None);
        }
        let phase = self.cursor_phase(blinking, revision);
        let mut info = GpuFrameInfo::default();
        // SAFETY: Both real C handles are exclusively borrowed and thread-bound.
        if unsafe {
            gizmo_gpu_render(
                self.raw()?,
                terminal.inner.as_raw(),
                state.gpu_handle(),
                phase,
                &mut info,
            )
        } != 0
        {
            self.poisoned = true;
            return Err(native_error(
                "Ghostty GPU update failed; renderer is poisoned",
            ));
        }
        if info.texture == 0 {
            return Ok(None);
        }
        Ok(Some(GpuFrame {
            renderer: self,
            info,
            completion: std::ptr::null_mut(),
            released: false,
            consumed: false,
        }))
    }
    /// Reacquire the current texture without drawing or clearing terminal dirty state.
    /// Use this after export backpressure, following a normal render attempt.
    /// A new lease has the same exclusive lifetime and completion rules.
    pub fn lease_latest(&mut self) -> Result<Option<GpuFrame<'_>>> {
        self.require_renderable()?;
        let mut info = GpuFrameInfo::default();
        // SAFETY: Native retains the current target until another exclusive render call.
        if unsafe { gizmo_gpu_lease_latest(self.raw()?, &mut info) } != 0 {
            return Err(native_error("cannot lease latest GPU texture"));
        }
        Ok((info.texture != 0).then(|| GpuFrame {
            renderer: self,
            info,
            completion: std::ptr::null_mut(),
            released: false,
            consumed: false,
        }))
    }
    /// Optional diagnostic readback of the latest completed producer frame.
    /// Missing the first frame leaves the renderer usable for later presentation.
    pub fn readback(&mut self) -> Result<GpuPixels<'_>> {
        self.require_renderable()?;
        let mut out = NativePixels::default();
        // SAFETY: Pixels belong to this renderer and exclusive borrow.
        let status = unsafe { gizmo_gpu_readback(self.raw()?, &mut out) };
        if status != 0 {
            if status != super::ffi::READBACK_NO_FRAME {
                self.invalidate()?;
            }
            return Err(native_error("GPU diagnostic readback failed"));
        }
        // SAFETY: Returned storage remains owned by this exclusive renderer borrow.
        unsafe { pixels(out) }
    }
    /// Mark this renderer unusable after a host reports a graphics error.
    pub fn invalidate(&mut self) -> Result<()> {
        // SAFETY: This only sets native state; no driver fault is injected.
        unsafe { gizmo_gpu_poison(self.raw()?) };
        self.poisoned = true;
        Ok(())
    }
    /// Recreate GPU state without changing the terminal or its PTY.
    /// Old hosts belong to the old context identity and must be recreated.
    pub fn recover(&mut self) -> Result<()> {
        if self.external.is_some() && self.device_state()?.is_lost() {
            return Err(GpuError::new(
                GpuErrorKind::DeviceLost,
                "lost borrowed EGL group needs recover_from_egl with a live replacement host context",
            ));
        }
        self.replace(self.external)
    }
    /// Rebind a lost borrowed group to a caller-created live sharing context.
    /// Old hosts remain stale and must close or recover separately.
    ///
    /// # Safety
    /// The replacement satisfies `from_egl_in_group` and outlives this renderer.
    /// After loss, its context must differ from the failed sharing context.
    pub unsafe fn recover_from_egl(&mut self, host: GpuEglContext) -> Result<()> {
        if self.external.is_none() {
            return Err("owned renderer does not accept a borrowed replacement".into());
        }
        if host.display.is_null() || host.context.is_null() {
            return Err(GpuError::new(
                GpuErrorKind::InvalidInput,
                "replacement EGL host needs a display and context",
            ));
        }
        self.replace(Some(host))
    }
    fn replace(&mut self, external: Option<GpuEglContext>) -> Result<()> {
        let mut replacement = Self::create_with_options(&self.font, external, self.external_group)?;
        replacement.set_appearance(&self.appearance)?;
        replacement.set_preedit(&self.preedit)?;
        // SAFETY: Flattened native highlights contain self-owned copies, not borrowed handles.
        if unsafe { gizmo_gpu_copy_search(self.raw()?, replacement.raw()?) } != 0 {
            return Err(native_error("cannot recover GPU search highlights"));
        }
        replacement.visible = self.visible;
        replacement.terminal_id = self.terminal_id;
        replacement.synchronized_output = self.synchronized_output;
        replacement.hold_epoch = self.hold_epoch;
        self.close()?;
        *self = replacement;
        Ok(())
    }
    /// Clear the terminal attachment while retaining EGL hosts, fonts, and appearance.
    /// All old frame content and presentation deadlines are discarded.
    pub fn detach(&mut self) -> Result<()> {
        // SAFETY: Exclusive access excludes leases; native drops only local caches.
        if unsafe { super::ffi::gizmo_gpu_detach(self.raw()?) } != 0 {
            return Err(native_error("cannot detach GPU terminal"));
        }
        self.preedit.clear();
        self.terminal_id = None;
        self.synchronized_output = GpuSynchronizedOutput::default();
        self.hold_epoch = None;
        self.activity = None;
        self.blink_due = None;
        self.blink_visible = true;
        Ok(())
    }
    /// Close explicitly. A forgotten lease is rejected, never silently reused.
    /// If the driver cannot provide a cleanup context, close reports an error.
    pub fn close(&mut self) -> Result<()> {
        if let Some(context) = self.context {
            if let Some(completion) = self.orphaned_completion {
                // SAFETY: This is the completion fence retained after failed release.
                if unsafe { gizmo_gpu_release(context.as_ptr(), completion) } != 0 {
                    return Err(native_error("cannot release outstanding GPU frame"));
                }
                self.orphaned_completion = None;
            }
            // SAFETY: Exclusive access excludes all live frame/pixel borrows.
            if unsafe { gizmo_gpu_free(context.as_ptr()) } != 0 {
                return Err(native_error(
                    "cannot close GPU renderer; native resources remain owned",
                ));
            }
            self.context = None;
        }
        Ok(())
    }
}
impl Drop for GpuRenderer {
    fn drop(&mut self) {
        if let Err(error) = self.close() {
            eprintln!("{error}");
        }
    }
}
