use super::*;
use crate::{EglDevice, GpuColor, ScrollNavigation, SelectionInput, Session, SessionOptions};
use std::{rc::Rc, time::Duration};

fn device() -> Result<EglDevice> {
    let node = std::env::var("GIZMO_DRM_RENDER_NODE")
        .map_err(|_| "set GIZMO_DRM_RENDER_NODE for this hardware check")?;
    EglDevice::new(&node)
}

fn renderer(device: &EglDevice, points: f32) -> Result<GpuRenderer> {
    // SAFETY: Each test keeps the device live until its renderers close.
    let gpu = unsafe { GpuRenderer::from_egl("monospace", points, device.handles())? };
    let graphics = gpu.graphics_info()?.to_ascii_lowercase();
    if ["llvmpipe", "softpipe", "swrast", "software"]
        .iter()
        .any(|word| graphics.contains(word))
    {
        return Err(format!("hardware OpenGL required: {graphics}").into());
    }
    Ok(gpu)
}

fn session(columns: u32, rows: u32) -> Result<Session> {
    Session::replay(SessionOptions {
        columns,
        rows,
        cell_width: 1,
        cell_height: 1,
        shell_integration: false,
        ..Default::default()
    })
}

fn word() -> SelectionInput {
    SelectionInput {
        kind: "word".into(),
        column: 0,
        row: 0,
        end_column: None,
        end_row: None,
        rectangle: false,
    }
}

fn capture(view: &mut View, gpu: &mut GpuRenderer) -> Result<Vec<u8>> {
    Ok(view.capture_gpu(gpu)?.data.to_vec())
}

fn has_color(pixels: &[u8], color: [u8; 3]) -> bool {
    pixels.chunks_exact(4).any(|pixel| pixel[..3] == color)
}

#[test]
#[ignore = "requires an explicitly selected hardware DRM node"]
fn gpu_views_keep_scroll_selection_search_and_leases_independent() -> Result<()> {
    let mut device = device()?;
    let mut first_gpu = renderer(&device, 10.0)?;
    let mut second_gpu = renderer(&device, 10.0)?;
    let mut host = first_gpu.create_host()?;
    let mut owner = session(12, 2)?;
    owner.feed(b"\x1b[?25lfirst\r\nsecond\r\nthird\r\nfourth")?;
    owner.select(word())?;
    owner.search("fourth", None)?;
    owner.set_preedit("owner composition")?;
    let mut history = owner.view()?;
    let mut tail = owner.view()?;
    assert!(Rc::ptr_eq(&history.replica, &tail.replica));
    history.set_gpu_appearance(
        &mut first_gpu,
        &GpuAppearance {
            selection_background: Some(GpuColor::Rgb(255, 0, 0)),
            search_background: Some(GpuColor::Rgb(0, 255, 0)),
            search_selected_background: Some(GpuColor::Rgb(0, 255, 0)),
            ..Default::default()
        },
    )?;
    let before = capture(&mut history, &mut first_gpu)?;
    assert_eq!(before, capture(&mut tail, &mut second_gpu)?);
    assert!(Rc::ptr_eq(&history.replica, &tail.replica));
    assert!(first_gpu.preedit().is_empty());
    assert!(history.render_gpu(&mut first_gpu)?.is_none());
    owner.feed(b"\r\x1b[2Kdelta")?;
    let mut lease = history
        .render_gpu(&mut first_gpu)?
        .ok_or("missing output frame")?;
    let context = lease.info().context;
    owner.feed(b"\r\x1b[2Knewest")?;
    history.scroll(ScrollNavigation::Top)?;
    host.present(&mut lease)?;
    lease.release()?;
    let owner_revision = owner.revision();
    let owner_selection = owner.selection_text()?;
    let owner_viewport = owner.viewport_offset;
    // CPU capture must not consume the GPU consumer's pending row generations.
    assert!(tail.frame()?.lines[1].cells[0].text == "n");
    assert_ne!(before, capture(&mut tail, &mut second_gpu)?);
    assert_eq!(history.select(word())?, "first");
    assert!(has_color(
        &capture(&mut history, &mut first_gpu)?,
        [255, 0, 0]
    ));
    assert!(!has_color(
        &capture(&mut tail, &mut second_gpu)?,
        [255, 0, 0]
    ));
    history.clear_selection()?;
    assert_eq!(history.search("first", None)?.total_matches, 1);
    assert!(has_color(
        &capture(&mut history, &mut first_gpu)?,
        [0, 255, 0]
    ));
    assert!(!has_color(
        &capture(&mut tail, &mut second_gpu)?,
        [0, 255, 0]
    ));
    assert_eq!(owner.revision(), owner_revision);
    assert_eq!(owner.selection_text()?, owner_selection);
    assert_eq!(owner.viewport_offset, owner_viewport);
    assert_eq!(tail.selection_text()?, "");
    assert_eq!(tail.viewport_offset()?, 0);
    drop(owner);
    // Native detachment preserves the EGL host and renderer identity.
    drop(history.render_gpu(&mut first_gpu)?);
    let mut frame = first_gpu
        .lease_latest()?
        .ok_or("missing retained view frame")?;
    assert_eq!(frame.info().context, context);
    host.present(&mut frame)?;
    frame.release()?;
    assert!(
        history
            .read(crate::ReadScope::Viewport, crate::ReadFormat::Plain)?
            .starts_with("first")
    );
    host.close()?;
    first_gpu.close()?;
    second_gpu.close()?;
    device.close()?;
    Ok(())
}

#[test]
#[ignore = "requires an explicitly selected hardware DRM node"]
fn gpu_view_fonts_appearance_resize_and_rebind_leave_owner_geometry_unchanged() -> Result<()> {
    let mut device = device()?;
    let mut first_gpu = renderer(&device, 10.0)?;
    let mut second_gpu = renderer(&device, 16.0)?;
    let mut host = first_gpu.create_host()?;
    let mut owner = session(12, 3)?;
    owner.feed(b"\x1b[?25lold source")?;
    let mut first = owner.view()?;
    let mut second = owner.view()?;
    let appearance = GpuAppearance {
        background_opacity: 0.5,
        ..Default::default()
    };
    first.set_gpu_appearance(&mut first_gpu, &appearance)?;
    let options = GpuFontOptions {
        points: 18.0,
        dpi_x: 144,
        dpi_y: 144,
        ..Default::default()
    };
    let measured = first.set_gpu_font(&mut first_gpu, &options)?;
    assert_eq!((owner.cell_width, owner.cell_height), (1, 1));
    assert_eq!(second_gpu.font_options().points, 16.0);
    {
        let pixels = first.capture_gpu(&mut first_gpu)?;
        assert_eq!(
            (pixels.width, pixels.height),
            (12 * measured.width, 3 * measured.height)
        );
        assert!(pixels.data.chunks_exact(4).any(|pixel| pixel[3] < 255));
    }
    assert!(
        second
            .capture_gpu(&mut second_gpu)?
            .data
            .chunks_exact(4)
            .all(|pixel| pixel[3] == 255)
    );
    let context = first_gpu
        .lease_latest()?
        .ok_or("missing initial texture")?
        .info()
        .context;
    owner.resize(8, 2, 2, 3)?;
    for (view, gpu) in [(&mut first, &mut first_gpu), (&mut second, &mut second_gpu)] {
        let metrics = gpu.metrics();
        let pixels = view.capture_gpu(gpu)?;
        assert_eq!(
            (pixels.width, pixels.height),
            (8 * metrics.width, 2 * metrics.height)
        );
    }
    assert_eq!(
        (
            owner.columns,
            owner.rows,
            owner.cell_width,
            owner.cell_height
        ),
        (8, 2, 2, 3)
    );
    first.select(word())?;
    first.search("old", None)?;
    drop(first.render_gpu(&mut first_gpu)?);
    let mut replacement = session(9, 2)?;
    replacement.feed(b"\x1b[?25lnew source")?;
    first.bind(&replacement)?;
    assert_eq!(first.selection_text()?, "");
    assert_eq!(first.viewport_offset()?, 0);
    let mut clean = replacement.view()?;
    clean.set_gpu_font(&mut second_gpu, &options)?;
    clean.set_gpu_appearance(&mut second_gpu, &appearance)?;
    let pixels = capture(&mut first, &mut first_gpu)?;
    assert_eq!(pixels, capture(&mut clean, &mut second_gpu)?);
    let mut frame = first_gpu.lease_latest()?.ok_or("missing rebound texture")?;
    assert_eq!(frame.info().context, context);
    host.present(&mut frame)?;
    frame.release()?;
    assert_eq!(first_gpu.font_options(), &options);
    assert_eq!(first_gpu.appearance(), &appearance);
    assert_eq!((replacement.cell_width, replacement.cell_height), (1, 1));
    host.close()?;
    first_gpu.close()?;
    second_gpu.close()?;
    device.close()?;
    Ok(())
}

#[test]
#[ignore = "requires an explicitly selected hardware DRM node"]
fn gpu_view_deadlines_track_animation_blink_hidden_holds_and_rebind() -> Result<()> {
    let mut device = device()?;
    let mut gpu = renderer(&device, 10.0)?;
    let mut owner = session(8, 2)?;
    owner.feed(
        b"\x1b[?25h\x1b[1 q\x1b_Ga=T,f=32,i=1,s=1,v=1,q=2;/wAA/w==\x1b\\\
          \x1b_Ga=f,f=32,i=1,s=1,v=1,z=60,q=2;AAD//w==\x1b\\\
          \x1b_Ga=a,i=1,r=1,z=25,q=2\x1b\\\
          \x1b_Ga=a,i=1,s=3,q=2\x1b\\",
    )?;
    let mut view = owner.view()?;
    let before = capture(&mut view, &mut gpu)?;
    let blink = gpu.next_deadline().ok_or("missing cursor blink deadline")?;
    let animation = view
        .next_deadline()
        .ok_or("missing Kitty animation deadline")?;
    assert_eq!(view.gpu_deadline(&gpu), Some(animation.min(blink)));
    // Advance the caller-owned animation clock without waiting for real time.
    view.clock -= Duration::from_millis(100);
    assert_ne!(before, capture(&mut view, &mut gpu)?);
    assert_eq!(gpu.next_deadline(), Some(blink));
    gpu.set_visible(false);
    drop(view.render_gpu(&mut gpu)?);
    assert!(gpu.next_deadline().is_none());
    assert_eq!(view.gpu_deadline(&gpu), view.next_deadline());
    owner.feed(b"\x1b[?2026h")?;
    assert!(view.render_gpu(&mut gpu)?.is_none());
    assert!(gpu.synchronized_output().active);
    assert!(gpu.synchronized_output().deadline.is_some());
    owner.feed(b"\x1b[?2026l")?;
    drop(view.render_gpu(&mut gpu)?);
    assert!(!gpu.synchronized_output().active);
    let mut replacement = session(5, 2)?;
    replacement.feed(b"\x1b[?25lclear")?;
    view.bind(&replacement)?;
    assert!(view.render_gpu(&mut gpu)?.is_none());
    assert!(view.gpu_deadline(&gpu).is_none());
    assert!(gpu.lease_latest()?.is_none());
    assert!(gpu.readback().is_err());
    assert!(!gpu.is_poisoned());
    gpu.set_visible(true);
    assert!(view.render_gpu(&mut gpu)?.is_some());
    gpu.close()?;
    device.close()?;
    Ok(())
}
