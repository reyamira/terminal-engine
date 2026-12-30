//! The native WGPU renderer on a device that Rust creates and JavaScript shares.
//! `example/webgpu.js` owns fonts, layout and host layers.
//! `example/gpu-device.js` owns device pools and loss notification.
use crate::live::LiveTerminal;
use js_sys::{Array, Promise, Reflect, Uint8Array};
use std::{cell::RefCell, rc::Rc, sync::Arc};
use terminal_engine::wgpu_renderer::{
    CellMetrics, GpuRenderer, GpuResources, PostprocessShader, RenderOptions, font_families,
};
use wasm_bindgen::prelude::*;
use wasm_bindgen_futures::future_to_promise;
use web_time::Instant;

type Fonts = Vec<Arc<Vec<u8>>>;

fn js(error: impl std::fmt::Display) -> JsError {
    JsError::new(&error.to_string())
}

#[wasm_bindgen(typescript_custom_section)]
const REQUEST: &str = r#"
/** What Rust asks for when it creates the shared GPUDevice. Unsupported requests reject. */
export interface WebGpuDeviceRequest {
  /** WebGPU feature names, for example `shader-f16`. */
  features?: string[];
  /** WebGPU limit names and values. Omitted limits use the WebGPU defaults. */
  limits?: Record<string, number>;
  powerPreference?: 'low-power' | 'high-performance';
}
"#;

#[derive(Default)]
struct Request {
    features: wgpu::Features,
    limits: wgpu::Limits,
    power: wgpu::PowerPreference,
}

impl Request {
    fn parse(value: &JsValue) -> Result<Self, JsError> {
        let mut request = Self::default();
        if value.is_undefined() {
            return Ok(request);
        }
        let get = |name: &str| {
            Reflect::get(value, &name.into())
                .map_err(|_| js("the device request must be an object"))
        };
        let features = get("features")?;
        if !features.is_undefined() {
            for name in Array::from(&features) {
                let name = name.as_string().unwrap_or_default();
                request.features |=
                    wgpu::Features::from_name(&name.to_uppercase().replace('-', "_"))
                        .filter(|feature| wgpu::Features::all_webgpu_mask().contains(*feature))
                        .ok_or_else(|| js(format!("unknown WebGPU feature: {name}")))?;
            }
        }
        let limits = get("limits")?;
        if !limits.is_undefined() {
            let mut fields = serde_json::to_value(&request.limits).map_err(js)?;
            for entry in js_sys::Object::entries(limits.unchecked_ref()) {
                let entry = Array::from(&entry);
                let name = entry.get(0).as_string().unwrap_or_default();
                let value = entry
                    .get(1)
                    .as_f64()
                    .filter(|v| v.fract() == 0.0 && *v >= 0.0);
                match (fields.get_mut(&name), value) {
                    (Some(slot), Some(value)) => *slot = serde_json::json!(value as u64),
                    (None, _) => return Err(js(format!("unknown WebGPU limit: {name}"))),
                    _ => return Err(js(format!("{name} must be a nonnegative integer"))),
                }
            }
            request.limits = serde_json::from_value(fields).map_err(js)?;
        }
        request.power = match get("powerPreference")?.as_string().as_deref() {
            None => wgpu::PowerPreference::None,
            Some("low-power") => wgpu::PowerPreference::LowPower,
            Some("high-performance") => wgpu::PowerPreference::HighPerformance,
            Some(other) => return Err(js(format!("unknown power preference: {other}"))),
        };
        Ok(request)
    }
}

struct Gpu {
    instance: wgpu::Instance,
    adapter: wgpu::Adapter,
    device: wgpu::Device,
    resources: GpuResources,
}

/// `gpu-device.js` recognizes this prefix. Browsers word their own messages differently.
fn unavailable(error: impl std::fmt::Display) -> JsError {
    js(format!("GPU unavailable: {error}"))
}

async fn open(instance: wgpu::Instance, request: &Request) -> Result<Gpu, JsError> {
    let adapter = instance
        .request_adapter(&wgpu::RequestAdapterOptions {
            compatible_surface: None,
            power_preference: request.power,
            ..Default::default()
        })
        .await
        .map_err(unavailable)?;
    let (device, queue) = adapter
        .request_device(&wgpu::DeviceDescriptor {
            label: Some("terminal"),
            required_features: request.features,
            required_limits: request.limits.clone(),
            ..GpuResources::recommended_device_descriptor()
        })
        .await
        .map_err(unavailable)?;
    let resources = GpuResources::new(&device, &queue);
    resources.install_device_lost_callback();
    Ok(Gpu {
        instance,
        adapter,
        device,
        resources,
    })
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Presentation {
    Stale,
    AwaitingFrame,
    Revision(u64),
}

struct State {
    renderer: GpuRenderer,
    gpu: Rc<Gpu>,
    layers: [Option<wgpu::Texture>; 2],
    config: Option<wgpu::SurfaceConfiguration>,
    /// The output revision on the canvas.
    presented: Presentation,
    submitted_grid: bool,
    /// Keep the submitted mask alive if the next encoder is abandoned.
    coverage: Option<wgpu::Texture>,
    effect_request: u32,
    /// Keep installed sources while recovery rebuilds device-local pipelines.
    effects: Vec<PostprocessShader>,
    effect_revision: u64,
    /// Settings that changed while the device was lost. Recovery applies them.
    deferred: Option<(RenderOptions, Option<Fonts>)>,
}

struct Shared {
    surface: wgpu::Surface<'static>,
    state: RefCell<State>,
}

/// Internal device and caches. JavaScript owns pool leases and device disposal.
#[wasm_bindgen]
pub struct WebGpuResources(Rc<Gpu>);

#[wasm_bindgen]
impl WebGpuResources {
    pub async fn create(
        #[wasm_bindgen(unchecked_param_type = "WebGpuDeviceRequest | undefined")] request: JsValue,
    ) -> Result<WebGpuResources, JsError> {
        let request = Request::parse(&request)?;
        let mut descriptor = wgpu::InstanceDescriptor::new_without_display_handle();
        descriptor.backends = wgpu::Backends::BROWSER_WEBGPU;
        let instance = wgpu::Instance::new(descriptor);
        Ok(Self(Rc::new(open(instance, &request).await?)))
    }

    #[wasm_bindgen(getter, unchecked_return_type = "GPUDevice")]
    pub fn device(&self) -> JsValue {
        device(&self.0)
    }

    #[wasm_bindgen(js_name = createRenderer)]
    pub fn create_renderer(
        &self,
        canvas: web_sys::HtmlCanvasElement,
        files: Vec<Uint8Array>,
    ) -> Result<WebGpuRenderer, JsError> {
        let files = fonts(&files);
        let mut options = RenderOptions::default();
        options.padding = 0;
        configure(&mut options, &files)?;
        let surface = self
            .0
            .instance
            .create_surface(wgpu::SurfaceTarget::Canvas(canvas))
            .map_err(js)?;
        let renderer = self
            .0
            .resources
            .renderer_with_fonts(options, files)
            .map_err(js)?;
        Ok(WebGpuRenderer(Rc::new(Shared {
            surface,
            state: RefCell::new(State {
                renderer,
                gpu: self.0.clone(),
                layers: [None, None],
                config: None,
                presented: Presentation::Stale,
                submitted_grid: false,
                coverage: None,
                effect_request: 0,
                effects: Vec::new(),
                effect_revision: 0,
                deferred: None,
            }),
        })))
    }
}

fn device(gpu: &Gpu) -> JsValue {
    gpu.device
        .as_webgpu()
        .map_or(JsValue::UNDEFINED, |device| device.clone().into())
}

/// Internal to the SDK. Use `createWebGpuSurface`.
#[wasm_bindgen]
pub struct WebGpuRenderer(Rc<Shared>);

fn fonts(files: &[Uint8Array]) -> Fonts {
    files.iter().map(|file| Arc::new(file.to_vec())).collect()
}

/// The first family draws text. Every other family is a fallback, in order.
fn configure(options: &mut RenderOptions, files: &Fonts) -> Result<(), JsError> {
    let mut families = Vec::new();
    for file in files {
        for family in font_families(file).map_err(js)? {
            if !families.contains(&family) {
                families.push(family);
            }
        }
    }
    if families.is_empty() {
        return Err(js("supply at least one font"));
    }
    options.font_family = families.remove(0);
    options.typography.fallback_families = families;
    options.load_system_fonts = false;
    Ok(())
}

/// Reject a damaged font file before it reaches the renderer.
#[wasm_bindgen(js_name = checkFont)]
pub fn check_font(file: &Uint8Array) -> Result<(), JsError> {
    match font_families(&file.to_vec()).map_err(js)?.is_empty() {
        true => Err(js("the file contains no usable font")),
        false => Ok(()),
    }
}

#[wasm_bindgen]
impl WebGpuRenderer {
    /// The device that Rust created. It changes after recovery.
    #[wasm_bindgen(getter, unchecked_return_type = "GPUDevice")]
    pub fn device(&self) -> JsValue {
        device(&self.0.state.borrow().gpu)
    }

    /// Replace every font file. Cached glyphs are rebuilt; effects and layers stay.
    #[wasm_bindgen(js_name = setFonts)]
    pub fn set_fonts(&self, files: Vec<Uint8Array>) -> Result<(), JsError> {
        let files = fonts(&files);
        let mut state = self.0.state.borrow_mut();
        let mut options = state.options().clone();
        configure(&mut options, &files)?;
        state.reconfigure(options, Some(files))
    }

    /// Set size and colors in device pixels. Returns the cell width and height.
    #[allow(clippy::too_many_arguments)]
    pub fn configure(
        &self,
        primary: &Uint8Array,
        font_size: f32,
        line_height: Option<f32>,
        padding: u32,
        ligatures: bool,
        selection_background: u32,
        selection_foreground: Option<u32>,
        background_opacity: f64,
    ) -> Result<Vec<u32>, JsError> {
        let cell = CellMetrics::measure(&primary.to_vec(), font_size, line_height).map_err(js)?;
        let mut state = self.0.state.borrow_mut();
        let mut options = state.options().clone();
        options.font_size = font_size;
        options.cell_width = cell.cell_width;
        options.cell_height = cell.cell_height;
        options.baseline = cell.baseline;
        options.padding = padding;
        options.typography.ligatures = ligatures;
        options.selection_background = selection_background;
        if let Some(color) = selection_foreground {
            options.selection_foreground = color;
        }
        options.appearance.background_opacity = background_opacity;
        state.reconfigure(options, None)?;
        Ok(vec![cell.cell_width, cell.cell_height])
    }

    #[wasm_bindgen(js_name = setFocused)]
    pub fn set_focused(&self, focused: bool) {
        self.0.state.borrow_mut().renderer.set_focused(focused);
    }

    /// Return `[below, above]` on a mask or size change. A missing side is null.
    #[wasm_bindgen(unchecked_return_type = "[GPUTexture | null, GPUTexture | null] | undefined")]
    pub fn layers(
        &self,
        terminal: &LiveTerminal,
        below: bool,
        above: bool,
    ) -> Result<JsValue, JsError> {
        let mut state = self.0.state.borrow_mut();
        let mask = [below, above];
        let size = if below || above {
            let grid = terminal.terminal.size;
            Some(
                state
                    .renderer
                    .options()
                    .dimensions(grid.columns.into(), grid.rows.into())
                    .map_err(js)?,
            )
        } else {
            None
        };
        if mask == state.layers.each_ref().map(Option::is_some)
            && size
                == state
                    .layers
                    .iter()
                    .flatten()
                    .next()
                    .map(|texture| (texture.width(), texture.height()))
        {
            return Ok(JsValue::UNDEFINED);
        }
        let textures = if let Some((width, height)) = size {
            let sides = [
                (below, "host graphics below"),
                (above, "host graphics above"),
            ];
            sides.map(|(show, label)| {
                show.then(|| {
                    state.gpu.device.create_texture(&wgpu::TextureDescriptor {
                        label: Some(label),
                        size: wgpu::Extent3d {
                            width,
                            height,
                            depth_or_array_layers: 1,
                        },
                        mip_level_count: 1,
                        sample_count: 1,
                        dimension: wgpu::TextureDimension::D2,
                        texture_binding_view_dimension: None,
                        format: wgpu::TextureFormat::Rgba8Unorm,
                        usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                            | wgpu::TextureUsages::TEXTURE_BINDING,
                        view_formats: &[wgpu::TextureFormat::Rgba8UnormSrgb],
                    })
                })
            })
        } else {
            [None, None]
        };
        let [below, above] = textures.clone();
        state.renderer.set_host_layers(below, above).map_err(js)?;
        let result = Array::new();
        for texture in &textures {
            match texture.as_ref().and_then(wgpu::Texture::as_webgpu) {
                Some(texture) => result.push(texture),
                None => result.push(&JsValue::NULL),
            };
        }
        state.destroy_layers();
        state.layers = textures;
        Ok(result.into())
    }

    /// Host commands drew into a layer. Redraw every row on the next render.
    #[wasm_bindgen(js_name = layersChanged)]
    pub fn layers_changed(&self) {
        self.0.state.borrow_mut().renderer.host_layers_changed();
    }

    /// Keep a glyph mask only while the SDK has at least one lease.
    #[wasm_bindgen(js_name = setGlyphCoverage)]
    pub fn set_glyph_coverage(&self, enabled: bool) {
        let mut state = self.0.state.borrow_mut();
        state.renderer.set_glyph_coverage(enabled);
        if !enabled {
            state.destroy_coverage();
        }
    }

    /// Read the submitted mask immediately after a complete grid draw.
    #[wasm_bindgen(js_name = glyphCoverage, unchecked_return_type = "GPUTexture | undefined")]
    pub fn glyph_coverage(&self) -> JsValue {
        let state = self.0.state.borrow();
        state
            .coverage
            .as_ref()
            .filter(|_| state.submitted_grid && state.renderer.device_loss().is_none())
            .and_then(wgpu::Texture::as_webgpu)
            .map_or(JsValue::UNDEFINED, |texture| texture.clone().into())
    }

    /// Read code points by row from the just-submitted grid.
    #[wasm_bindgen(js_name = renderedText)]
    pub fn rendered_text(&self, full: bool) -> Vec<u32> {
        let state = self.0.state.borrow();
        if state.submitted_grid {
            state.renderer.rendered_text(full)
        } else {
            Vec::new()
        }
    }

    /// Request a new grid submission for an idle font retry.
    #[wasm_bindgen(js_name = requestFontRefresh)]
    pub fn request_font_refresh(&self) {
        self.0.state.borrow_mut().renderer.request_font_refresh();
    }

    /// The last render submitted a complete grid, not a hold placeholder.
    #[wasm_bindgen(js_name = submittedGrid)]
    pub fn submitted_grid(&self) -> bool {
        self.0.state.borrow().submitted_grid
    }

    /// Release canvas-sized resources. JavaScript unconfigures the canvas.
    pub fn evict(&self) -> Result<(), JsError> {
        let mut state = self.0.state.borrow_mut();
        state.renderer.evict_targets().map_err(js)?;
        state.destroy_coverage();
        state.destroy_layers();
        state.config = None;
        state.presented = Presentation::AwaitingFrame;
        state.submitted_grid = false;
        Ok(())
    }

    #[wasm_bindgen(js_name = outputHeld)]
    pub fn output_held(&self, terminal: &mut LiveTerminal) -> Result<bool, JsError> {
        self.0
            .state
            .borrow_mut()
            .renderer
            .output_held(&mut terminal.terminal.session)
            .map_err(js)
    }

    #[wasm_bindgen(js_name = liveCursorRow)]
    pub fn live_cursor_row(&self, terminal: &LiveTerminal) -> Result<u32, JsError> {
        terminal.terminal.session.live_cursor_row().map_err(js)
    }

    #[wasm_bindgen(js_name = anchorCells)]
    pub fn anchor_cells(
        &self,
        terminal: &mut LiveTerminal,
        column: u32,
        row: i32,
        columns: u32,
        rows: u32,
    ) -> Result<u32, JsError> {
        self.0
            .state
            .borrow_mut()
            .renderer
            .anchor_cells(&mut terminal.terminal.session, column, row, columns, rows)
            .map_err(js)
    }

    /// 0 expired, 1 hidden, 2 visible.
    #[wasm_bindgen(js_name = cellVisibility)]
    pub fn cell_visibility(&self, terminal: &mut LiveTerminal, id: u32) -> Result<u8, JsError> {
        self.0
            .state
            .borrow_mut()
            .renderer
            .cell_visibility(&mut terminal.terminal.session, id)
            .map(|visible| visible.map_or(0, |v| 1 + u8::from(v)))
            .map_err(js)
    }

    #[wasm_bindgen(js_name = setCellFrame)]
    pub fn set_cell_frame(&self, id: u32, lines: Vec<String>) -> Result<(), JsError> {
        self.0
            .state
            .borrow_mut()
            .renderer
            .set_cell_frame(id, &lines)
            .map_err(js)
    }

    #[wasm_bindgen(js_name = removeCells)]
    pub fn remove_cells(&self, id: u32) {
        self.0.state.borrow_mut().renderer.remove_cells(id);
    }

    /// Draw and present changes in one submission. Returns false when the canvas is
    /// already current, or while the device is lost.
    pub fn render(
        &self,
        terminal: &mut LiveTerminal,
        time: f32,
        track_font_text: bool,
    ) -> Result<bool, JsError> {
        let mut state = self.0.state.borrow_mut();
        let state = &mut *state;
        state.submitted_grid = false;
        if state.renderer.device_loss().is_some() {
            return Ok(false);
        }
        state.renderer.set_postprocess_time(time).map_err(js)?;
        state.renderer.set_track_font_text(track_font_text);
        let device = &state.gpu.device;
        let mut encoder = device.create_command_encoder(&Default::default());
        state
            .renderer
            .encode(&mut terminal.terminal.session, &mut encoder)
            .map_err(js)?;
        let revision = state.renderer.output_revision();
        if state.presented == Presentation::Revision(revision) {
            return Ok(false);
        }
        let held = state.renderer.synchronized_output().deadline.is_some();
        if held && (state.presented == Presentation::AwaitingFrame || state.config.is_some()) {
            // Retain the canvas through a hold even if encoding rebuilt its source.
            // An evicted canvas must also wait for a complete grid.
            state.renderer.invalidate();
            return Ok(false);
        }
        let output = state.renderer.native_texture();
        let (width, height) = (output.width(), output.height());
        if state
            .config
            .as_ref()
            .is_none_or(|config| (config.width, config.height) != (width, height))
        {
            let Some(mut config) =
                self.0
                    .surface
                    .get_default_config(&state.gpu.adapter, width, height)
            else {
                state.renderer.invalidate();
                return Err(js("the canvas has no supported configuration"));
            };
            config.alpha_mode = wgpu::CompositeAlphaMode::PreMultiplied;
            // This also sizes the canvas and clears it, just before the new pixels.
            self.0.surface.configure(device, &config);
            state.config = Some(config);
        }
        let frame = match self.0.surface.get_current_texture() {
            wgpu::CurrentSurfaceTexture::Success(frame)
            | wgpu::CurrentSurfaceTexture::Suboptimal(frame) => frame,
            _ => {
                state.renderer.invalidate();
                return Ok(false);
            }
        };
        if let Err(error) = state.renderer.encode_present(&mut encoder, &frame.texture) {
            state.renderer.invalidate();
            return Err(js(error));
        }
        let queue = state.renderer.queue();
        queue.submit([encoder.finish()]);
        queue.present(frame);
        state.presented = Presentation::Revision(revision);
        if !held {
            state.remember_coverage();
            state.submitted_grid = true;
        }
        Ok(true)
    }

    /// Milliseconds until a cursor blink or a synchronized-output timeout.
    #[wasm_bindgen(js_name = nextDeadline)]
    pub fn next_deadline(&self) -> Option<f64> {
        let due = self.0.state.borrow().renderer.next_deadline()?;
        Some(due.saturating_duration_since(Instant::now()).as_secs_f64() * 1000.0)
    }

    /// Compile trusted WGSL while the current effects keep drawing. Resolves to
    /// false when a later call replaced this one. Invalid WGSL rejects.
    #[wasm_bindgen(js_name = setEffects, unchecked_return_type = "Promise<boolean>")]
    pub fn set_effects(&self, sources: Vec<String>) -> Promise {
        let shared = self.0.clone();
        let shaders: Vec<_> = sources.into_iter().map(PostprocessShader::new).collect();
        let request = {
            let mut state = shared.state.borrow_mut();
            state.effect_request += 1;
            state.effect_request
        };
        future_to_promise(async move {
            loop {
                // No borrow is held across the wait, so rendering continues.
                let (device, compile) = {
                    let state = shared.state.borrow();
                    let compile = state.renderer.prepare_postprocess_shaders(&shaders);
                    (state.gpu.device.clone(), compile)
                };
                let compiled = match compile {
                    Ok(compile) => compile.await,
                    Err(error) => Err(error),
                };
                let mut state = shared.state.borrow_mut();
                if state.effect_request != request {
                    return Ok(false.into());
                }
                if state.gpu.device != device {
                    // Recovery replaced the device meanwhile. Compile again there.
                    continue;
                }
                let prepared = compiled.map_err(|error| JsValue::from(js(error)))?;
                state
                    .renderer
                    .install_postprocess(prepared)
                    .map_err(|error| JsValue::from(js(error)))?;
                state.effects = shaders;
                state.effect_revision += 1;
                return Ok(true.into());
            }
        })
    }

    /// Move fonts, colors, focus and effects to a replacement resource pool.
    /// Host layers and pipelines belong to the old device; make them again.
    #[wasm_bindgen(unchecked_return_type = "Promise<void>")]
    pub fn recover(&self, resources: &WebGpuResources) -> Promise {
        // wasm-bindgen releases both JS borrows before this future can suspend.
        // Cloned owners keep the native state safe if either wrapper is freed.
        let shared = self.0.clone();
        let gpu = resources.0.clone();
        let (compile, revision) = {
            let mut state = shared.state.borrow_mut();
            if let Err(error) = state.renderer.rebind(&gpu.resources) {
                return Promise::reject(&JsValue::from(js(error)));
            }
            state.gpu = gpu.clone();
            state.destroy_layers();
            state.destroy_coverage();
            state.config = None;
            state.invalidate_presentation();
            if let Some((options, files)) = &state.deferred {
                let options = options.clone();
                let files = files.clone();
                if let Err(error) = state.renderer.reconfigure(options, files) {
                    return Promise::reject(&JsValue::from(js(error)));
                }
                state.deferred = None;
            }
            (
                state.renderer.prepare_postprocess_shaders(&state.effects),
                state.effect_revision,
            )
        };
        future_to_promise(async move {
            let fail = |error| JsValue::from(js(error));
            let prepared = match compile {
                Ok(compile) => compile.await,
                Err(error) => Err(error),
            }
            .map_err(fail)?;
            let mut state = shared.state.borrow_mut();
            if !Rc::ptr_eq(&state.gpu, &gpu) {
                return Err(JsValue::from(js("GPU recovery was superseded")));
            }
            // A newer successful setEffects owns the chain, including an empty one.
            if state.effect_revision != revision {
                return Ok(JsValue::UNDEFINED);
            }
            state.renderer.install_postprocess(prepared).map_err(fail)?;
            Ok(JsValue::UNDEFINED)
        })
    }
}

impl State {
    fn remember_coverage(&mut self) {
        let coverage = self.renderer.glyph_coverage();
        if self.coverage.as_ref() != coverage
            && let Some(previous) = std::mem::replace(&mut self.coverage, coverage.cloned())
        {
            previous.destroy();
        }
    }

    fn destroy_coverage(&mut self) {
        if let Some(texture) = self.coverage.take() {
            texture.destroy();
        }
    }

    fn destroy_layers(&mut self) {
        for texture in self.layers.iter_mut().filter_map(Option::take) {
            texture.destroy();
        }
    }

    fn invalidate_presentation(&mut self) {
        self.submitted_grid = false;
        if self.presented != Presentation::AwaitingFrame {
            self.presented = Presentation::Stale;
        }
    }

    fn options(&self) -> &RenderOptions {
        match &self.deferred {
            Some((options, _)) => options,
            None => self.renderer.options(),
        }
    }

    fn reconfigure(&mut self, options: RenderOptions, files: Option<Fonts>) -> Result<(), JsError> {
        if self.renderer.device_loss().is_some() {
            self.submitted_grid = false;
            let earlier = self.deferred.take().and_then(|(_, files)| files);
            self.deferred = Some((options, files.or(earlier)));
            return Ok(());
        }
        self.renderer.reconfigure(options, files).map_err(js)?;
        // Revisions restart with the replacement renderer.
        self.invalidate_presentation();
        Ok(())
    }
}

impl Drop for State {
    fn drop(&mut self) {
        self.destroy_coverage();
    }
}
