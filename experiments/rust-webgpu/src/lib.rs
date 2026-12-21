//! Prototype: the native wgpu/glyphon renderer in a browser, on a device that
//! Rust creates and JavaScript shares. Not a supported API.
use js_sys::{Array, Function, Uint8Array};
use std::sync::Arc;
use terminal_engine::{
    Session, SessionOptions,
    wgpu_renderer::{
        CompositionStage, GpuRenderer, GpuResources, PostprocessShader, PresentationRect,
        RenderOptions, wgpu,
    },
};
use wasm_bindgen::prelude::*;

fn js(error: impl std::fmt::Display) -> JsError {
    JsError::new(&error.to_string())
}

#[wasm_bindgen]
pub struct RustTerminal {
    session: Session,
    renderer: GpuRenderer,
    surface: wgpu::Surface<'static>,
    config: wgpu::SurfaceConfiguration,
}

#[wasm_bindgen]
impl RustTerminal {
    /// Fonts are uncompressed TrueType or OpenType files. The first family is primary.
    #[allow(clippy::too_many_arguments)]
    pub async fn create(
        canvas: web_sys::HtmlCanvasElement,
        columns: u32,
        rows: u32,
        fonts: Vec<Uint8Array>,
        families: Vec<String>,
        font_size: f32,
        cell_width: u32,
        cell_height: u32,
        baseline: f32,
    ) -> Result<RustTerminal, JsError> {
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
            backends: wgpu::Backends::BROWSER_WEBGPU,
            ..wgpu::InstanceDescriptor::new_without_display_handle()
        });
        let (width, height) = (canvas.width(), canvas.height());
        let surface = instance
            .create_surface(wgpu::SurfaceTarget::Canvas(canvas))
            .map_err(js)?;
        let adapter = instance
            .request_adapter(&wgpu::RequestAdapterOptions {
                compatible_surface: Some(&surface),
                ..Default::default()
            })
            .await
            .map_err(js)?;
        let (device, queue) = adapter
            .request_device(&GpuResources::recommended_device_descriptor())
            .await
            .map_err(js)?;
        let mut config = surface
            .get_default_config(&adapter, width, height)
            .ok_or_else(|| js("the canvas has no supported configuration"))?;
        config.alpha_mode = wgpu::CompositeAlphaMode::PreMultiplied;
        surface.configure(&device, &config);
        let resources = GpuResources::new(&device, &queue);
        resources.install_device_lost_callback();
        let mut options = RenderOptions::default();
        options.font_family = families[0].clone();
        options.font_size = font_size;
        options.cell_width = cell_width;
        options.cell_height = cell_height;
        options.baseline = baseline;
        options.padding = 0;
        options.load_system_fonts = false;
        options.typography.fallback_families = families[1..].to_vec();
        let fonts = fonts.iter().map(|font| Arc::new(font.to_vec())).collect();
        let renderer = resources.renderer_with_fonts(options, fonts).map_err(js)?;
        // An unlimited event journal needs a temporary file.
        let mut session_options = SessionOptions::default();
        session_options.columns = columns;
        session_options.rows = rows;
        session_options.cell_width = cell_width;
        session_options.cell_height = cell_height;
        session_options.shell_integration = false;
        session_options.scrollback_max_lines = Some(5000);
        session_options.image_storage_limit = 32 * 1024 * 1024;
        session_options.event_retention = Some(1024);
        let session = Session::replay(session_options).map_err(js)?;
        Ok(Self {
            session,
            renderer,
            surface,
            config,
        })
    }

    /// The `GPUDevice` that Rust created. JavaScript may build pipelines and submit on it.
    #[wasm_bindgen(getter)]
    pub fn device(&self) -> Option<JsValue> {
        self.renderer.device().as_webgpu().map(|d| d.clone().into())
    }

    pub fn feed(&mut self, bytes: &[u8]) -> Result<(), JsError> {
        self.session.feed(bytes).map_err(js)
    }

    #[wasm_bindgen(js_name = setEffects)]
    pub async fn set_effects(&mut self, sources: Vec<String>) -> Result<(), JsError> {
        let shaders: Vec<_> = sources.into_iter().map(PostprocessShader::new).collect();
        self.renderer
            .set_postprocess_shaders(&shaders)
            .await
            .map_err(js)
    }

    /// `compose(stage, texture)` receives "below" or "above" and the paint `GPUTexture`.
    /// It must finish and submit its own encoder before returning.
    pub fn render(&mut self, time: f32, compose: Option<Function>) -> Result<(), JsError> {
        self.renderer.set_postprocess_time(time).map_err(js)?;
        let device = self.renderer.device().clone();
        let queue = self.renderer.queue().clone();
        let mut encoder = device.create_command_encoder(&Default::default());
        if let Some(callback) = compose {
            let mut failure = None;
            self.renderer
                .encode_composed(
                    &mut self.session,
                    &mut encoder,
                    &mut |stage, texture, encoder| {
                        // wgpu does not expose its GPUCommandEncoder. Submission order on
                        // the shared queue replaces recording order in a shared encoder.
                        let next = device.create_command_encoder(&Default::default());
                        queue.submit([std::mem::replace(encoder, next).finish()]);
                        let stage = match stage {
                            CompositionStage::Below => "below",
                            CompositionStage::Above => "above",
                        };
                        let texture: JsValue = texture
                            .as_webgpu()
                            .map_or(JsValue::UNDEFINED, |t| t.clone().into());
                        if let Err(error) = callback.call2(&JsValue::NULL, &stage.into(), &texture)
                        {
                            failure = Some(error);
                        }
                    },
                )
                .map_err(js)?;
            if let Some(error) = failure {
                return Err(JsError::new(&format!(
                    "composition callback failed: {error:?}"
                )));
            }
        } else {
            self.renderer
                .encode(&mut self.session, &mut encoder)
                .map_err(js)?;
        }
        let frame = match self.surface.get_current_texture() {
            wgpu::CurrentSurfaceTexture::Success(frame)
            | wgpu::CurrentSurfaceTexture::Suboptimal(frame) => frame,
            _ => return Err(js("the canvas texture is unavailable")),
        };
        let background = self.renderer.background_color();
        self.renderer
            .encode_present_at(
                &mut encoder,
                &frame.texture,
                PresentationRect {
                    x: 0,
                    y: 0,
                    width: self.config.width,
                    height: self.config.height,
                },
                [
                    (background >> 16) as u8,
                    (background >> 8) as u8,
                    background as u8,
                    255,
                ],
            )
            .map_err(js)?;
        queue.submit([encoder.finish()]);
        queue.present(frame);
        Ok(())
    }

    #[wasm_bindgen(js_name = deviceLoss)]
    pub fn device_loss(&self) -> Option<String> {
        self.renderer.device_loss().map(|error| error.to_string())
    }
}

/// Report panics instead of an anonymous `unreachable` trap.
#[wasm_bindgen(start)]
pub fn start() {
    std::panic::set_hook(Box::new(|info| {
        let message = Array::of1(&info.to_string().into());
        let console = js_sys::Reflect::get(&js_sys::global(), &"console".into()).unwrap();
        let error: Function = js_sys::Reflect::get(&console, &"error".into())
            .unwrap()
            .unchecked_into();
        let _ = error.apply(&console, &message);
    }));
}
