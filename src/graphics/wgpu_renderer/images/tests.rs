use super::*;
use crate::wgpu_renderer::tests::native_device;
use crate::{Session, SessionOptions};
#[cfg(feature = "render-cpu")]
use crate::{
    Theme,
    wgpu_renderer::{GpuResources, Readback, resources::FORMAT, tests::target},
};
use base64::{Engine, engine::general_purpose::STANDARD};

fn transmit(session: &mut Session, parameters: &str, pixels: &[u8]) -> Result<()> {
    session.feed(format!("\x1b_G{parameters},q=2;{}\x1b\\", STANDARD.encode(pixels)).as_bytes())
}

#[test]
#[ignore = "requires a physical Vulkan GPU"]
fn detached_capture_retains_native_pixels_and_search_after_source_drop() -> Result<()> {
    let (device, queue) = native_device()?;
    let resources = crate::wgpu_renderer::GpuResources::new(&device, &queue);
    let options = RenderOptions {
        cell_width: 4,
        cell_height: 4,
        baseline: 3.0,
        padding: 0,
        show_cursor: false,
        ..Default::default()
    };
    let mut renderer = resources.renderer(options)?;
    let mut session = Session::replay(SessionOptions {
        columns: 12,
        rows: 2,
        cell_width: 4,
        cell_height: 4,
        shell_integration: false,
        ..Default::default()
    })?;
    session.feed(b"find find")?;
    session.search("find", None)?;
    session.feed(b"\x1b[1;10H")?;
    transmit(
        &mut session,
        "a=T,f=32,i=7,s=1,v=1,c=1,r=1,z=1",
        &[255, 0, 0, 128],
    )?;
    renderer.render(&mut session)?;
    let texture = renderer.native_texture();
    let mut readback =
        crate::wgpu_renderer::Readback::new(&device, texture.width(), texture.height())?;
    let expected = readback.read(&device, &queue, texture)?;
    let capture = crate::wgpu_renderer::RenderableFrame::capture(
        &mut session,
        &crate::wgpu_renderer::FrameCaptureOptions::default(),
    )?;
    session.feed(b"\x1b_Ga=d,d=A,q=2\x1b\\\x1b[2J")?;
    session.search("", None)?;
    drop(session);
    renderer.render(&capture)?;
    assert_eq!(
        readback.read(&device, &queue, renderer.native_texture())?,
        expected
    );
    renderer.render(&capture)?;
    assert_eq!(
        readback.read(&device, &queue, renderer.native_texture())?,
        expected
    );
    assert!(renderer.scene.dirty.is_empty());
    assert!(!renderer.scene.layers_changed);
    Ok(())
}

#[test]
#[ignore = "requires a physical Vulkan GPU"]
#[cfg(feature = "render-cpu")]
fn native_textures_match_cpu_crops_layers_alpha_and_retention() -> Result<()> {
    let (device, queue) = native_device()?;
    let resources = GpuResources::new(&device, &queue);
    for opacity in [1.0, 0.4] {
        let mut options = RenderOptions {
            cell_width: 4,
            cell_height: 4,
            baseline: 3.0,
            padding: 2,
            show_cursor: false,
            ..Default::default()
        };
        options.appearance.background_opacity = opacity;
        options.appearance.background_opacity_cells = true;
        let cpu = crate::headless::Renderer::new(options.clone())?;
        let mut retained = resources.renderer(options.clone())?;
        let mut external = resources.renderer(options.clone())?;
        let mut session = Session::replay(SessionOptions {
            columns: 6,
            rows: 3,
            cell_width: 4,
            cell_height: 4,
            shell_integration: false,
            ..Default::default()
        })?;
        session.set_theme(&Theme {
            background: Some(0x203040),
            ..Default::default()
        })?;
        session.feed(b"\x1b[?25l\x1b[2J\x1b[1;2H\x1b[48;2;20;180;40m  \x1b[0m\x1b[H")?;
        transmit(
            &mut session,
            "a=T,f=24,i=1,s=3,v=1,c=5,r=2,z=-1073741825",
            &[255, 0, 0, 0, 255, 0, 0, 0, 255],
        )?;
        session.feed(b"\x1b[1;3H")?;
        // Transparent red must contribute RGB during native straight-alpha filtering.
        transmit(
            &mut session,
            "a=t,f=32,i=2,s=3,v=2",
            &[
                255, 0, 0, 0, 0, 0, 255, 255, 20, 200, 30, 128, 20, 40, 60, 255, 200, 50, 70, 128,
                0, 255, 0, 0,
            ],
        )?;
        session.feed(b"\x1b_Ga=p,i=2,x=1,y=0,w=1,h=2,c=3,r=2,z=-1,q=2\x1b\\\x1b[2;1H")?;
        transmit(
            &mut session,
            "a=T,f=32,i=3,s=2,v=1,c=4,r=1,z=1",
            &[240, 20, 80, 96, 0, 180, 220, 192],
        )?;
        session.feed(b"\x1b[1;6H\x1b_Ga=p,i=2,p=5,c=2,r=3,X=2,Y=1,z=2,q=2\x1b\\")?;
        // Independent draws share a pass, but this later overlap must see their result.
        session.feed(b"\x1b[2;2H\x1b_Ga=p,i=2,p=6,c=3,r=1,z=3,q=2\x1b\\")?;
        // An opaque overlap can stay in that pass; the next alpha draw cannot.
        transmit(&mut session, "a=t,f=32,i=4,s=1,v=1", &[30, 150, 210, 255])?;
        session.feed(b"\x1b_Ga=p,i=4,p=7,c=2,r=1,z=4,q=2\x1b\\")?;
        session.feed(b"\x1b_Ga=p,i=2,p=8,c=2,r=1,z=5,q=2\x1b\\")?;
        for transition in 0..4 {
            if transition == 1 {
                session.feed(b"\x1b[2;1H")?;
                transmit(
                    &mut session,
                    "a=T,f=32,i=3,s=1,v=1,c=3,r=1,z=1",
                    &[30, 220, 150, 140],
                )?;
            } else if transition == 2 {
                session.resize(7, 4, 4, 4)?;
            } else if transition == 3 {
                session.feed(b"\x1b_Ga=d,d=A,q=2\x1b\\")?;
            }
            retained.render(&mut session)?;
            let texture = retained.native_texture();
            let mut readback = Readback::new(&device, texture.width(), texture.height())?;
            let pixels = readback.read(&device, &queue, texture)?;
            let screenshot = cpu.render_session(&mut session)?;
            let reference = screenshot.rgba();
            for (index, (gpu, cpu)) in pixels
                .chunks_exact(4)
                .zip(reference.chunks_exact(4))
                .enumerate()
            {
                for channel in 0..3 {
                    let expected =
                        ((u32::from(cpu[channel]) * u32::from(cpu[3]) + 127) / 255) as u8;
                    assert!(
                        gpu[channel].abs_diff(expected) <= 3,
                        "opacity={opacity} transition={transition} pixel={index} channel={channel}: GPU={gpu:?} CPU={cpu:?}"
                    );
                    assert!(gpu[channel] <= gpu[3], "premultiplied target contract");
                }
                assert!(gpu[3].abs_diff(cpu[3]) <= 1, "alpha at pixel {index}");
            }
            external.set_target(target(
                &device,
                texture.width(),
                texture.height(),
                FORMAT,
                super::super::TARGET_USAGE,
            ))?;
            external.render(&mut session)?;
            assert_eq!(
                pixels,
                readback.read(&device, &queue, external.native_texture())?
            );
            let mut fresh = resources.renderer(options.clone())?;
            fresh.render(&mut session)?;
            assert_eq!(
                pixels,
                readback.read(&device, &queue, fresh.native_texture())?
            );
            if transition == 0 {
                retained.trim_caches()?;
                retained.render(&mut session)?;
                assert_eq!(
                    pixels,
                    readback.read(&device, &queue, retained.native_texture())?
                );
            }
        }
    }
    Ok(())
}

#[test]
#[ignore = "requires a physical Vulkan GPU"]
#[cfg(feature = "render-cpu")]
fn animated_clipped_placements_match_full_redraw_after_lifecycle_changes() -> Result<()> {
    let (device, queue) = native_device()?;
    let resources = GpuResources::new(&device, &queue);
    let options = RenderOptions {
        cell_width: 4,
        cell_height: 4,
        baseline: 3.0,
        padding: 2,
        show_cursor: false,
        ..Default::default()
    };
    let cpu = crate::headless::Renderer::new(options.clone())?;
    let mut cpu_target = cpu.target();
    let mut retained = resources.renderer(options.clone())?;
    let mut session = Session::replay(SessionOptions {
        columns: 6,
        rows: 4,
        cell_width: 4,
        cell_height: 4,
        shell_integration: false,
        ..Default::default()
    })?;
    session.set_theme(&Theme {
        background: Some(0x203040),
        ..Default::default()
    })?;
    session.feed(b"\x1b[?25l\x1b[H")?;
    transmit(
        &mut session,
        "a=T,f=32,i=1,s=2,v=2,c=4,r=3,z=-1,C=1",
        &[255, 0, 0, 255].repeat(4),
    )?;
    transmit(
        &mut session,
        "a=f,f=32,i=1,s=2,v=2,z=60000",
        &[0, 0, 255, 200].repeat(4),
    )?;
    // Scroll the first placement above the viewport, then crop another at its right edge.
    session.feed(
        b"\x1b[4;1H\n\x1b[1;6H\x1b_Ga=p,i=1,p=2,x=1,w=1,h=2,c=2,r=3,X=2,Y=1,z=1,C=1,q=2\x1b\\",
    )?;
    assert!(
        session
            .frame()?
            .placements
            .iter()
            .any(|placement| placement.row < 0)
    );
    retained.render(&mut session)?;
    let source_texture = retained.images.textures[&1].texture.clone();
    let first = retained.images.textures[&1].generation;
    for transition in 0..7 {
        match transition {
            1 => {
                session.feed(b"\x1b_Ga=a,i=1,r=1,z=25,q=2\x1b\\\x1b_Ga=a,i=1,s=3,q=2\x1b\\")?;
                retained.render(&mut session)?;
                let deadline = session.next_deadline().expect("native animation deadline");
                std::thread::sleep(deadline.saturating_duration_since(std::time::Instant::now()));
                retained.render(&mut session)?;
                session.feed(b"\x1b_Ga=a,i=1,s=1,q=2\x1b\\")?;
                assert_ne!(retained.images.textures[&1].generation, first);
                assert_eq!(retained.images.textures[&1].texture, source_texture);
            }
            2 => session.feed(b"\x1b[2;2H\x1b[48;2;70;100;30m \x1b[0m")?,
            3 => session.resize(5, 3, 4, 4)?,
            4 => {
                // A hidden consumer skips these changes and renders only the final state.
                transmit(
                    &mut session,
                    "a=f,f=32,i=1,r=2,s=2,v=2",
                    &[0, 255, 0, 96].repeat(4),
                )?;
                transmit(
                    &mut session,
                    "a=f,f=32,i=1,r=2,s=2,v=2",
                    &[240, 180, 20, 255].repeat(4),
                )?;
            }
            5 => {
                retained.trim_caches()?;
                cpu_target.invalidate();
            }
            6 => {
                pollster::block_on(retained.recover(&resources))?;
                cpu_target.invalidate();
            }
            _ => {}
        }
        retained.render(&mut session)?;
        if transition == 2 {
            assert!(!retained.scene.layers_changed);
            assert!(retained.scene.dirty.len() < session.frame()?.rows as usize);
        }
        let texture = retained.native_texture();
        let mut readback = Readback::new(&device, texture.width(), texture.height())?;
        let pixels = readback.read(&device, &queue, texture)?;
        let mut fresh = resources.renderer(options.clone())?;
        fresh.render(&mut session)?;
        assert_eq!(
            pixels,
            readback.read(&device, &queue, fresh.native_texture())?,
            "GPU retained/full mismatch after transition {transition}"
        );
        let cpu_pixels = cpu_target.render_session(&mut session)?.rgba();
        assert_eq!(
            cpu_pixels,
            cpu.render_session(&mut session)?.rgba(),
            "CPU retained/full mismatch after transition {transition}"
        );
        for (index, (gpu, cpu)) in pixels
            .chunks_exact(4)
            .zip(cpu_pixels.chunks_exact(4))
            .enumerate()
        {
            for channel in 0..4 {
                assert!(
                    gpu[channel].abs_diff(cpu[channel]) <= 3,
                    "transition={transition} pixel={index} channel={channel}: GPU={gpu:?} CPU={cpu:?}"
                );
            }
        }
        retained.render(&mut session)?;
        assert!(retained.scene.dirty.is_empty());
        assert!(!retained.scene.layers_changed);
        if transition <= 4 {
            assert_eq!(retained.images.textures[&1].texture, source_texture);
        }
    }
    Ok(())
}

#[test]
#[ignore = "requires a physical Vulkan GPU"]
fn native_texture_storage_rejects_aggregate_budget_overflow() -> Result<()> {
    let (device, queue) = native_device()?;
    let shared = ImageResources::new(&device);
    let mut images = Images::new(&device, &shared);
    let options = RenderOptions {
        max_svg_bytes: 1700,
        cell_width: 4,
        cell_height: 4,
        baseline: 3.0,
        ..Default::default()
    };
    let mut session = Session::replay(SessionOptions {
        columns: 2,
        rows: 1,
        cell_width: 4,
        cell_height: 4,
        shell_integration: false,
        ..Default::default()
    })?;
    // One 16x16 resource fits a single Kitty chunk and the budget, two do not.
    let pixels = vec![255; 16 * 16 * 4];
    transmit(&mut session, "a=T,f=32,i=1,s=16,v=16,c=1,r=1,C=1", &pixels)?;
    images.update(
        &mut Source::Session(&mut session),
        &options,
        &device,
        &queue,
    )?;
    session.feed(b"\x1b[1;2H")?;
    transmit(&mut session, "a=T,f=32,i=2,s=16,v=16,c=1,r=1,C=1", &pixels)?;
    assert_eq!(session.frame()?.placements.len(), 2);
    assert_eq!(
        images
            .update(
                &mut Source::Session(&mut session),
                &options,
                &device,
                &queue
            )
            .unwrap_err()
            .kind(),
        ErrorKind::LimitExceeded
    );
    session.feed(b"\x1b_Ga=d,d=A,q=2\x1b\\")?;
    images.update(
        &mut Source::Session(&mut session),
        &options,
        &device,
        &queue,
    )?;
    assert_eq!(images.memory_usage().texture_bytes, 0);
    Ok(())
}

#[test]
#[ignore = "requires a physical Vulkan GPU"]
fn native_image_pool_reuses_content_across_sessions_and_releases_last_owner() -> Result<()> {
    let (device, queue) = native_device()?;
    let shared = ImageResources::new(&device);
    let options = RenderOptions {
        cell_width: 4,
        cell_height: 4,
        baseline: 3.0,
        ..Default::default()
    };
    let mut first = Images::new(&device, &shared);
    let mut second = Images::new(&device, &shared);
    let mut sessions = [
        Session::replay(SessionOptions::default())?,
        Session::replay(SessionOptions::default())?,
    ];
    let pixels = [40, 80, 120, 255];
    for (session, images) in sessions.iter_mut().zip([&mut first, &mut second]) {
        transmit(session, "a=T,f=32,i=1,s=1,v=1,c=1,r=1,C=1", &pixels)?;
        images.update(&mut Source::Session(session), &options, &device, &queue)?;
    }
    assert_eq!(shared.memory_usage().texture_bytes, 4);
    assert!(Rc::ptr_eq(
        &first.textures[&1].image,
        &second.textures[&1].image
    ));
    assert_eq!(first.memory_usage().texture_bytes, 0);
    transmit(
        &mut sessions[1],
        "a=T,f=32,i=1,s=1,v=1,c=1,r=1,C=1",
        &[41, 80, 120, 255],
    )?;
    second.update(
        &mut Source::Session(&mut sessions[1]),
        &options,
        &device,
        &queue,
    )?;
    assert_eq!(shared.memory_usage().texture_bytes, 8);
    drop(first);
    assert_eq!(shared.memory_usage().texture_bytes, 4);
    drop(second);
    assert_eq!(shared.memory_usage().texture_bytes, 0);
    assert_eq!(shared.memory_usage().cache_bytes, 0);
    Ok(())
}
