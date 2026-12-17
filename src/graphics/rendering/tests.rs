use super::*;
use crate::{SelectionInput, Session, SessionOptions};

#[cfg(feature = "render-gpu")]
mod portable;

fn options() -> RenderOptions {
    RenderOptions {
        cpu: headless::RenderOptions {
            padding: 0,
            font_family: "DejaVu Sans Mono".into(),
            ..Default::default()
        },
        #[cfg(feature = "native-offscreen")]
        gpu_font: crate::GpuFontOptions {
            family: "DejaVu Sans Mono".into(),
            points: 16.0,
            dpi_x: 72,
            dpi_y: 72,
        },
        ..Default::default()
    }
}

fn make_session(renderer: &Renderer) -> Session {
    let (cell_width, cell_height) = renderer.cell_size();
    let mut session = Session::replay(SessionOptions {
        columns: 6,
        rows: 3,
        cell_width,
        cell_height,
        shell_integration: false,
        ..Default::default()
    })
    .unwrap();
    session
        .feed(b"\x1b[?25l\x1b[48;2;201;32;48m \x1b[0m\x1b[3;1H\x1b[48;2;25;49;200m \x1b[0m")
        .unwrap();
    session
}

fn pixel(image: &RgbaImage, x: u32, y: u32) -> &[u8] {
    let start = ((y * image.width() + x) * 4) as usize;
    &image.rgba()[start..start + 4]
}

#[test]
fn automatic_initialization_does_not_hide_input_or_resource_errors() {
    for kind in [
        ErrorKind::InvalidInput,
        ErrorKind::InvalidData,
        ErrorKind::LimitExceeded,
        ErrorKind::State,
        ErrorKind::Io(std::io::ErrorKind::NotFound),
    ] {
        let error = Renderer::uninitialized(RenderPolicy::Auto, options())
            .finish_initialization(
                Err(Error::new(kind, "not a device failure")),
                GpuBackend::Portable,
            )
            .err()
            .unwrap();
        assert_eq!(error.kind(), kind);
    }
}

#[test]
fn cpu_renders_independent_view_and_rejects_texture() {
    let mut renderer = Renderer::new(RenderPolicy::Cpu, options()).unwrap();
    let mut session = make_session(&renderer);
    let mut view = session.view().unwrap();
    view.select(SelectionInput {
        kind: "range".into(),
        column: 2,
        row: 0,
        end_column: Some(2),
        end_row: Some(0),
        rectangle: false,
    })
    .unwrap();
    let owner = renderer.render_rgba(&mut session).unwrap();
    let observer = renderer.render_rgba(&mut view).unwrap();
    assert_ne!(pixel(&owner, 25, 5), pixel(&observer, 25, 5));
    assert_eq!(pixel(&owner, 5, 5), &[201, 32, 48, 255]);
    assert_eq!(pixel(&observer, 25, 5), &[54, 79, 115, 255]);
    let png = renderer.render_png(&mut view).unwrap();
    let decoded = tiny_skia::Pixmap::decode_png(&png).unwrap();
    assert_eq!(decoded.data(), observer.rgba());
    assert_eq!(
        renderer.render_texture(&mut session).err().unwrap().kind(),
        ErrorKind::Unsupported
    );
}

#[cfg(not(feature = "native-offscreen"))]
#[test]
fn cpu_only_auto_falls_back_but_explicit_gpu_fails() {
    let mut renderer = Renderer::new(RenderPolicy::Auto, options()).unwrap();
    assert_eq!(
        renderer.fallback_reason().unwrap().kind(),
        ErrorKind::Unsupported
    );
    let diagnostic = renderer.fallback_diagnostic().unwrap();
    assert_eq!(diagnostic.gpu_backend, GpuBackend::Native);
    assert_eq!(diagnostic.stage, FallbackStage::Initialization);
    let mut session = make_session(&renderer);
    assert_eq!(
        pixel(&renderer.render_rgba(&mut session).unwrap(), 5, 5),
        &[201, 32, 48, 255]
    );
    assert_eq!(
        Renderer::new(RenderPolicy::Gpu, options())
            .err()
            .unwrap()
            .kind(),
        ErrorKind::Unsupported
    );
}

#[cfg(feature = "native-offscreen")]
#[test]
fn gpu_pixels_normalize_origin_alpha_and_png() {
    let native = [0, 32, 64, 128, 255, 0, 0, 255];
    let image = RgbaImage::from_gpu(
        crate::GpuPixels {
            data: &native,
            width: 1,
            height: 2,
        },
        2,
    )
    .unwrap();
    assert_eq!(image.rgba(), &[255, 0, 0, 255, 0, 47, 90, 128]);
    let png = tiny_skia::Pixmap::decode_png(&image.png().unwrap()).unwrap();
    assert_eq!(png.data(), &[255, 0, 0, 255, 0, 24, 45, 128]);
    assert_eq!(
        RgbaImage::from_gpu(
            crate::GpuPixels {
                data: &native,
                width: 1,
                height: 2
            },
            1
        )
        .err()
        .unwrap()
        .kind(),
        ErrorKind::LimitExceeded
    );
}

#[cfg(feature = "native-offscreen")]
#[test]
#[ignore = "requires a real EGL/OpenGL device; run explicitly with EGL_PLATFORM=surfaceless"]
fn gpu_pixels_preserve_transparent_native_colors() {
    for opacity in [0.0, 0.25, 0.55, 0.95, 1.0] {
        for cells in [false, true] {
            let mut options = options();
            options.gpu_appearance.background_opacity = opacity;
            options.gpu_appearance.background_opacity_cells = cells;
            let mut renderer = Renderer::new(RenderPolicy::Gpu, options).unwrap();
            let mut session = make_session(&renderer);
            session
                .set_theme(&crate::Theme {
                    background: Some(0x5a8cd2),
                    ..Default::default()
                })
                .unwrap();
            let (cw, ch) = renderer.cell_size();
            let image = renderer.render_rgba(&mut session).unwrap();
            for (x, color, alpha) in [
                (2 * cw + cw / 2, [90_u8, 140, 210], opacity),
                (
                    cw / 2,
                    [201_u8, 32, 48],
                    if cells {
                        opacity * (2.0 - opacity)
                    } else {
                        1.0
                    },
                ),
            ] {
                let pixel = pixel(&image, x, ch / 2);
                assert!(
                    pixel[3].abs_diff((alpha * 255.0).round() as u8) <= 1,
                    "opacity={opacity} cells={cells}: {pixel:?}, expected alpha {alpha}"
                );
                if alpha == 0.0 {
                    assert_eq!(pixel, [0, 0, 0, 0]);
                } else if !cells || x > cw {
                    assert!(
                        pixel[..3]
                            .iter()
                            .zip(color)
                            .all(|(a, b)| a.abs_diff(b) <= 3),
                        "opacity={opacity} cells={cells}: {pixel:?} != {color:?}"
                    );
                }
            }
        }
    }
}

#[cfg(feature = "native-offscreen")]
#[test]
#[ignore = "requires a real EGL/OpenGL device; run explicitly with EGL_PLATFORM=surfaceless"]
fn native_gpu_textures_pixels_views_and_device_loss_policy() {
    let mut renderer = Renderer::new(RenderPolicy::Auto, options()).unwrap();
    assert_eq!(
        renderer.backend(),
        Backend::Gpu,
        "{:?}",
        renderer.fallback_reason()
    );
    println!(
        "unified GPU: {}",
        renderer.gpu().unwrap().graphics_info().unwrap()
    );
    let no_frame = renderer.gpu_mut().unwrap().readback().unwrap_err();
    assert_eq!(no_frame.kind(), crate::GpuErrorKind::NoFrame);
    assert!(std::error::Error::source(&no_frame).is_some());
    assert!(!renderer.gpu().unwrap().is_poisoned());
    let (cw, ch) = renderer.cell_size();
    let mut session = make_session(&renderer);
    let mut host = renderer.gpu().unwrap().create_host().unwrap();
    let mut texture = renderer.render_texture(&mut session).unwrap().unwrap();
    assert_ne!(texture.info().texture, 0);
    host.present(texture.native_mut()).unwrap();
    texture.release().unwrap();
    assert_eq!(renderer.gpu().unwrap().stats().unwrap().readbacks, 0);
    assert_eq!(host.diagnostic_readbacks(), 0);
    assert!(renderer.render_texture(&mut session).unwrap().is_none());
    let image = renderer.render_rgba(&mut session).unwrap();
    assert_eq!((image.width(), image.height()), (6 * cw, 3 * ch));
    assert_eq!(pixel(&image, cw / 2, ch / 2), &[201, 32, 48, 255]);
    assert_eq!(pixel(&image, cw / 2, 2 * ch + ch / 2), &[25, 49, 200, 255]);
    image.save_png("target/unified-gpu.png").unwrap();
    let mut view = session.view().unwrap();
    renderer.render_rgba(&mut view).unwrap();
    // Reusing the renderer for a session after a view resets the native identity.
    renderer.render_rgba(&mut session).unwrap();
    host.close().unwrap();
    renderer.gpu().unwrap().notify_device_loss().unwrap();
    assert_eq!(
        renderer.render_texture(&mut session).err().unwrap().kind(),
        ErrorKind::DeviceLost
    );
    assert_eq!(renderer.backend(), Backend::Gpu);
    let fallback = renderer.render_rgba(&mut session).unwrap();
    assert_eq!(renderer.backend(), Backend::Cpu);
    assert_eq!(
        renderer.fallback_reason().unwrap().kind(),
        ErrorKind::DeviceLost
    );
    assert_eq!(pixel(&fallback, 5, 5), &[201, 32, 48, 255]);
    fallback.save_png("target/unified-cpu.png").unwrap();
    assert_eq!(
        renderer.render_texture(&mut view).err().unwrap().kind(),
        ErrorKind::Unsupported
    );
    // Explicit GPU policy must return a loss error without changing backend.
    let mut strict = Renderer::new(RenderPolicy::Gpu, options()).unwrap();
    let mut session = make_session(&strict);
    drop(strict.render_texture(&mut session).unwrap());
    strict.gpu().unwrap().notify_device_loss().unwrap();
    assert_eq!(
        strict.render_rgba(&mut session).err().unwrap().kind(),
        ErrorKind::DeviceLost
    );
    assert_eq!(strict.backend(), Backend::Gpu);
}
