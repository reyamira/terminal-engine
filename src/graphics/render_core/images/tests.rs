use super::*;
use crate::{SelectionInput, Session, SessionOptions, Theme};
use base64::{Engine, engine::general_purpose::STANDARD};

fn options() -> RenderOptions {
    RenderOptions {
        cell_width: 4,
        cell_height: 4,
        baseline: 3.0,
        padding: 0,
        ..Default::default()
    }
}

fn session() -> Session {
    let mut session = Session::replay(SessionOptions {
        columns: 4,
        rows: 3,
        cell_width: 4,
        cell_height: 4,
        shell_integration: false,
        ..Default::default()
    })
    .unwrap();
    session
        .set_theme(&Theme {
            background: Some(0),
            ..Default::default()
        })
        .unwrap();
    session
}

fn transmit(session: &mut Session, parameters: &str, pixels: &[u8]) {
    session
        .feed(format!("\x1b_G{parameters},q=2;{}\x1b\\", STANDARD.encode(pixels)).as_bytes())
        .unwrap();
}

fn pixel(pixmap: &Option<Pixmap>, x: u32, y: u32) -> [u8; 4] {
    let pixmap = pixmap.as_ref().unwrap();
    let index = (y as usize * pixmap.width() as usize + x as usize) * 4;
    pixmap.data()[index..index + 4].try_into().unwrap()
}

#[test]
fn native_rgb_crop_offsets_and_viewport_clipping() {
    let mut session = session();
    transmit(
        &mut session,
        "a=t,f=24,i=7,s=3,v=2",
        &[
            255, 0, 0, 0, 255, 0, 0, 0, 255, 255, 255, 0, 0, 255, 255, 255, 0, 255,
        ],
    );
    session
        .feed(b"\x1b[1;2H\x1b_Ga=p,i=7,x=1,y=0,w=2,h=2,X=1,Y=2,z=-1,q=2\x1b\\")
        .unwrap();
    let mut view = session.view().unwrap();
    let mut layers = Layers::default();
    assert!(
        layers
            .update(&mut Source::View(&mut view), &options())
            .unwrap()
    );
    let p = &view.frame().unwrap().placements[0];
    assert_eq!((p.column, p.row, p.offset_x, p.offset_y), (1, 0, 1, 2));
    assert_eq!(
        (p.source_x, p.source_y, p.source_width, p.source_height),
        (1, 0, 2, 2)
    );
    assert_eq!(pixel(&layers.under, 5, 2), [0, 255, 0, 255]);
    assert_eq!(pixel(&layers.under, 6, 2), [0, 0, 255, 255]);
    assert_eq!(pixel(&layers.under, 5, 3), [0, 255, 255, 255]);
    assert_eq!(pixel(&layers.under, 4, 2), [0, 0, 0, 255]);
    // A negative viewport row keeps the lower half of the original source mapping.
    session
        .feed(b"\x1b[1;1H\x1b_Ga=p,i=7,p=2,c=1,r=2,z=-1,q=2\x1b\\\x1b[3;1H\n")
        .unwrap();
    assert!(
        layers
            .update(&mut Source::View(&mut view), &options())
            .unwrap()
    );
    assert!(view.frame().unwrap().placements.iter().any(|p| p.row < 0));
    assert_eq!(pixel(&layers.under, 0, 0), [255, 207, 0, 255]);
}

#[test]
fn layers_preserve_background_selection_alpha_and_z_order() {
    let mut session = session();
    session
        .feed(b"\x1b[1;1H\x1b[48;2;0;255;0m \x1b[0m")
        .unwrap();
    session.feed(b"\x1b[1;1H").unwrap();
    transmit(
        &mut session,
        "a=T,f=24,i=1,s=1,v=1,c=4,r=1,z=-1073741825",
        &[255, 0, 0],
    );
    session.feed(b"\x1b[1;3H").unwrap();
    transmit(
        &mut session,
        "a=T,f=32,i=2,s=1,v=1,c=1,r=1,z=-1",
        &[0, 0, 255, 128],
    );
    session.feed(b"\x1b[1;4H").unwrap();
    transmit(
        &mut session,
        "a=T,f=32,i=4,s=1,v=1,c=1,r=1,z=2",
        &[0, 255, 0, 128],
    );
    session.feed(b"\x1b[1;4H").unwrap();
    transmit(
        &mut session,
        "a=T,f=32,i=3,s=1,v=1,c=1,r=1,z=1",
        &[255, 0, 0, 128],
    );
    let mut view = session.view().unwrap();
    view.select(SelectionInput {
        kind: "range".into(),
        column: 1,
        row: 0,
        end_column: Some(1),
        end_row: Some(0),
        rectangle: false,
    })
    .unwrap();
    let mut layers = Layers::default();
    assert!(
        layers
            .update(&mut Source::View(&mut view), &options())
            .unwrap()
    );
    assert_eq!(pixel(&layers.under, 0, 0), [0, 255, 0, 255]);
    assert_eq!(pixel(&layers.under, 4, 0), [0x36, 0x4f, 0x73, 255]);
    assert_eq!(pixel(&layers.under, 8, 0), [187, 0, 188, 255]);
    assert_eq!(pixel(&layers.under, 12, 0), [255, 0, 0, 255]);
    assert_eq!(pixel(&layers.over, 12, 0), [137, 188, 0, 192]);
    assert_eq!(pixel(&layers.over, 0, 0), [0, 0, 0, 0]);
    let allocation = layers.under.as_ref().unwrap().data().as_ptr();
    assert!(
        !layers
            .update(&mut Source::View(&mut view), &options())
            .unwrap()
    );
    session.feed(b"\x1b[3;1Htext").unwrap();
    assert!(
        !layers
            .update(&mut Source::View(&mut view), &options())
            .unwrap()
    );
    assert_eq!(layers.under.as_ref().unwrap().data().as_ptr(), allocation);
    let custom = RenderOptions {
        selection_background: 0x102030,
        ..options()
    };
    assert!(
        layers
            .update(&mut Source::View(&mut view), &custom)
            .unwrap()
    );
    assert_eq!(pixel(&layers.under, 4, 0), [0x10, 0x20, 0x30, 255]);
    view.clear_selection().unwrap();
    assert!(
        layers
            .update(&mut Source::View(&mut view), &options())
            .unwrap()
    );
    assert_eq!(pixel(&layers.under, 4, 0), [255, 0, 0, 255]);
}

#[test]
fn image_replacement_deletion_and_view_rebinding_invalidate_layers() {
    let mut session = session();
    transmit(&mut session, "a=T,f=32,i=9,s=1,v=1,z=-1", &[255, 0, 0, 255]);
    let mut view = session.view().unwrap();
    let mut layers = Layers::default();
    layers
        .update(&mut Source::View(&mut view), &options())
        .unwrap();
    let old_storage = view.frame().unwrap().image_storage_generation;
    transmit(&mut session, "a=t,f=32,i=9,s=1,v=1", &[0, 0, 255, 255]);
    assert!(
        layers
            .update(&mut Source::View(&mut view), &options())
            .unwrap()
    );
    assert_ne!(view.frame().unwrap().image_storage_generation, old_storage);
    assert!(layers.under.is_none() && layers.over.is_none());
    session
        .feed(b"\x1b[1;1H\x1b_Ga=p,i=9,z=-1,q=2\x1b\\")
        .unwrap();
    assert!(
        layers
            .update(&mut Source::View(&mut view), &options())
            .unwrap()
    );
    assert_eq!(pixel(&layers.under, 0, 0), [0, 0, 255, 255]);
    session.feed(b"\x1b_Ga=d,d=A,q=2\x1b\\").unwrap();
    assert!(
        layers
            .update(&mut Source::View(&mut view), &options())
            .unwrap()
    );
    assert!(layers.under.is_none() && layers.over.is_none());
    assert!(
        !layers
            .update(&mut Source::View(&mut view), &options())
            .unwrap()
    );
    let mut other = self::session();
    transmit(&mut other, "a=T,f=24,i=9,s=1,v=1,z=-1", &[0, 255, 0]);
    view.bind(&other).unwrap();
    assert!(
        layers
            .update(&mut Source::View(&mut view), &options())
            .unwrap()
    );
    assert_eq!(pixel(&layers.under, 0, 0), [0, 255, 0, 255]);
}

#[test]
fn failed_layer_allocation_does_not_publish_cache_identity() {
    let mut session = session();
    transmit(&mut session, "a=T,f=32,i=1,s=1,v=1,z=1", &[255, 0, 0, 255]);
    let mut view = session.view().unwrap();
    let mut layers = Layers::default();
    layers
        .update(&mut Source::View(&mut view), &options())
        .unwrap();
    session.feed(b"\x1b[1;1H").unwrap();
    transmit(&mut session, "a=T,f=32,i=2,s=1,v=1,z=2", &[0, 0, 255, 255]);
    let limited = RenderOptions {
        max_pixels: 1,
        ..options()
    };
    assert_eq!(
        layers
            .update(&mut Source::View(&mut view), &limited)
            .unwrap_err()
            .kind(),
        ErrorKind::LimitExceeded,
    );
    assert!(
        layers
            .update(&mut Source::View(&mut view), &options())
            .unwrap()
    );
    assert_eq!(pixel(&layers.under, 0, 0), [0, 0, 0, 255]);
    assert_eq!(pixel(&layers.over, 0, 0), [0, 0, 255, 255]);
}

#[test]
fn actual_animation_deadline_updates_native_generation_and_pixels() {
    let mut session = session();
    session
        .feed(
            b"\x1b_Ga=T,f=32,i=1,s=1,v=1,z=-1,q=2;/wAA/w==\x1b\\\
        \x1b_Ga=f,f=32,i=1,s=1,v=1,z=60,q=2;AAD//w==\x1b\\\
        \x1b_Ga=a,i=1,r=1,z=25,q=2\x1b\\",
        )
        .unwrap();
    let mut view = session.view().unwrap();
    let mut layers = Layers::default();
    layers
        .update(&mut Source::View(&mut view), &options())
        .unwrap();
    let generation = view.frame().unwrap().placements[0].generation;
    assert_eq!(pixel(&layers.under, 0, 0), [255, 0, 0, 255]);
    // Start only after sampling the initial pixels. One pass (v=2) parks
    // on blue even if the scheduler wakes us after the final frame's gap.
    session.feed(b"\x1b_Ga=a,i=1,s=3,v=2,q=2\x1b\\").unwrap();
    view.frame().unwrap();
    let deadline = view.next_deadline().expect("native animation deadline");
    std::thread::sleep(deadline.saturating_duration_since(std::time::Instant::now()));
    assert!(
        layers
            .update(&mut Source::View(&mut view), &options())
            .unwrap()
    );
    assert_ne!(view.frame().unwrap().placements[0].generation, generation);
    assert_eq!(pixel(&layers.under, 0, 0), [0, 0, 255, 255]);
}

#[test]
fn background_layer_reappears_after_an_empty_update() {
    let mut session = session();
    let mut layers = Layers::default();
    let mut base = Pixmap::new(16, 12).unwrap();
    base.fill(Color::from_rgba8(30, 60, 90, 255));
    for background in [Some(&base), None, Some(&base)] {
        assert!(
            layers
                .update_with_context(
                    &mut Source::Session(&mut session),
                    &options(),
                    background,
                    1,
                    &SearchHighlights::default(),
                    &ImeState::default(),
                )
                .unwrap()
        );
        if background.is_some() {
            assert_eq!(pixel(&layers.under, 0, 0), [30, 60, 90, 255]);
        } else {
            assert!(layers.under.is_none());
        }
    }
}

#[test]
fn session_and_view_share_pixels_but_frame_rejects_unavailable_images() {
    let mut session = session();
    transmit(&mut session, "a=T,f=24,i=1,s=1,v=1,z=-1", &[255, 0, 0]);
    let mut layers = Layers::default();
    let padded = RenderOptions {
        padding: 5,
        ..options()
    };
    assert!(
        layers
            .update(&mut Source::Session(&mut session), &padded)
            .unwrap()
    );
    assert_eq!(layers.under.as_ref().unwrap().width(), 16);
    assert_eq!(pixel(&layers.under, 0, 0), [255, 0, 0, 255]);
    assert!(
        !layers
            .update(&mut Source::Session(&mut session), &padded)
            .unwrap()
    );
    let mut view = session.view().unwrap();
    assert!(
        layers
            .update(&mut Source::View(&mut view), &padded)
            .unwrap()
    );
    assert_eq!(pixel(&layers.under, 0, 0), [255, 0, 0, 255]);

    let frame = view.frame().unwrap();
    let mut unavailable = Layers::default();
    assert_eq!(
        unavailable
            .update(&mut Source::Frame(frame), &padded)
            .unwrap_err()
            .kind(),
        ErrorKind::Unsupported,
    );
    assert!(unavailable.under.is_none() && unavailable.over.is_none());
    let empty = Frame {
        columns: 4,
        rows: 3,
        ..Default::default()
    };
    assert!(
        !unavailable
            .update(&mut Source::Frame(&empty), &padded)
            .unwrap()
    );
}

#[test]
fn image_budget_change_invalidates_cached_pixels_and_failed_updates() {
    let mut session = session();
    transmit(
        &mut session,
        "a=T,f=32,i=1,s=17,v=17,c=1,r=1,z=-1",
        &[255; 17 * 17 * 4],
    );
    let mut layers = Layers::default();
    layers
        .update(&mut Source::Session(&mut session), &options())
        .unwrap();
    for limited in [
        RenderOptions {
            max_pixels: 192,
            ..options()
        },
        RenderOptions {
            max_svg_bytes: 1024,
            ..options()
        },
    ] {
        for _ in 0..2 {
            assert_eq!(
                layers
                    .update(&mut Source::Session(&mut session), &limited)
                    .unwrap_err()
                    .kind(),
                ErrorKind::LimitExceeded,
            );
        }
        assert!(
            layers
                .update(&mut Source::Session(&mut session), &options())
                .unwrap()
        );
        assert_eq!(pixel(&layers.under, 0, 0), [255; 4]);
    }
}

#[test]
fn invalid_native_resources_return_typed_errors_without_pixel_access() {
    let mut target = Pixmap::new(1, 1).unwrap();
    let p = ImagePlacement {
        generation: 1,
        image_id: 1,
        placement_id: 1,
        layer: "below_text",
        z: -1,
        column: 0,
        row: 0,
        offset_x: 0,
        offset_y: 0,
        width: 1,
        height: 1,
        source_x: 0,
        source_y: 0,
        source_width: 1,
        source_height: 1,
    };
    for (format, width, height, pixels, limit, kind) in [
        ("png", 1, 1, &[][..], 1, ErrorKind::Unsupported),
        ("rgba", 0, 1, &[][..], 1, ErrorKind::InvalidData),
        ("rgba", 1, 1, &[255][..], 1, ErrorKind::InvalidData),
        (
            "rgb",
            u32::MAX,
            u32::MAX,
            &[][..],
            1,
            ErrorKind::LimitExceeded,
        ),
    ] {
        let image = ImageResource {
            id: 1,
            width,
            height,
            format,
            pixels,
            generation: 1,
        };
        assert_eq!(
            composite(
                &mut target,
                &p,
                &image,
                4,
                4,
                &RenderOptions {
                    max_pixels: limit,
                    ..options()
                }
            )
            .unwrap_err()
            .kind(),
            kind
        );
    }
}

#[test]
fn linear_crop_samples_neighbors_and_clamps_image_edges() {
    let mut session = session();
    transmit(
        &mut session,
        "a=t,f=24,i=1,s=3,v=1",
        &[255, 0, 0, 0, 255, 0, 0, 0, 255],
    );
    session
        .feed(b"\x1b_Ga=p,i=1,x=1,w=1,c=1,r=1,z=-1,q=2\x1b\\")
        .unwrap();
    let mut layers = Layers::default();
    layers
        .update(&mut Source::Session(&mut session), &options())
        .unwrap();
    // Clamp to the image, not the crop: both outside crop neighbors contribute.
    assert_eq!(pixel(&layers.under, 0, 0), [165, 207, 0, 255]);
    assert_eq!(pixel(&layers.under, 3, 0), [0, 207, 165, 255]);
    session.feed(b"\x1b_Ga=d,d=A,q=2\x1b\\\x1b[H").unwrap();
    transmit(
        &mut session,
        "a=T,f=24,i=2,s=2,v=1,c=1,r=1,z=-1",
        &[255, 0, 0, 0, 0, 255],
    );
    layers
        .update(&mut Source::Session(&mut session), &options())
        .unwrap();
    assert_eq!(pixel(&layers.under, 0, 0), [255, 0, 0, 255]);
    assert_eq!(pixel(&layers.under, 3, 0), [0, 0, 255, 255]);
}

#[test]
fn linear_filter_interpolates_straight_alpha_before_premultiplying() {
    let sampler = sampling::Sampler::new(&[255, 0, 0, 0, 0, 0, 255, 255], 2, 1, 4);
    let x = sampler.x(1, 0, 2, 3);
    let y = sampler.y(0, 0, 1, 1);
    let mut transparent = [0; 4];
    sampler.over(x, y, &mut transparent);
    assert_eq!(transparent, [137, 0, 137, 128]);
    let mut opaque = [20, 40, 60, 255];
    sampler.over(x, y, &mut opaque);
    assert_eq!(opaque, [138, 26, 143, 255]);
}

#[test]
fn pixel_matched_rows_equal_texel_sampling() {
    for channels in [3, 4] {
        for opaque in [false, true] {
            let mut pixels: Vec<u8> = (0..257 * 3 * channels)
                .map(|n| ((n * 73 + n / 7 * 29) % 256) as u8)
                .collect();
            if opaque && channels == 4 {
                for pixel in pixels.chunks_exact_mut(4) {
                    pixel[3] = 255;
                }
            }
            for code_target in [false, true] {
                let sampler =
                    sampling::Sampler::new(&pixels, 257, 3, channels).with_code_target(code_target);
                for (start, count) in [(-3, 263), (0, 257), (7, 239), (254, 9)] {
                    for alpha in [0, 127, 255] {
                        let mut actual = [17, 43, 61, alpha].repeat(count);
                        let mut expected = actual.clone();
                        sampler.texel_row(start, 2, &mut actual);
                        for (x, target) in expected.chunks_exact_mut(4).enumerate() {
                            sampler.texel_over(
                                (start + x as i64).clamp(0, 256) as usize,
                                2,
                                target,
                            );
                        }
                        assert_eq!(
                            actual, expected,
                            "{channels} {opaque} {code_target} {start}"
                        );
                    }
                }
            }
        }
    }
}

#[test]
fn cached_scaled_rows_equal_bilinear_sampling() {
    for (channels, opaque) in [(3, false), (4, false), (4, true)] {
        let mut pixels: Vec<u8> = (0..13 * 7 * channels)
            .map(|n| ((n * 73 + n / 7 * 29) % 256) as u8)
            .collect();
        if opaque {
            for pixel in pixels.chunks_exact_mut(4) {
                pixel[3] = 255;
            }
        }
        for code_target in [false, true] {
            let sampler =
                sampling::Sampler::new(&pixels, 13, 7, channels).with_code_target(code_target);
            // Upscale, downscale, one-axis scaling, and cropped/clamped neighbors.
            for (width, height, sx, sy, sw, sh) in [
                (31, 19, 0, 0, 13, 7),
                (5, 3, 0, 0, 13, 7),
                (13, 19, 0, 0, 13, 7),
                (31, 7, 0, 0, 13, 7),
                (23, 17, 3, 2, 5, 3),
                (23, 17, 11, 5, 5, 3),
            ] {
                for alpha in [0, 127, 255] {
                    let mut rows = sampling::Rows::new(&sampler, -2, width, sx, sw, width as u32);
                    for y in -2..height + 2 {
                        let axis_y = sampler.y(y, sy, sh, height as u32);
                        let mut actual = [17, 43, 61, alpha].repeat(width);
                        let mut expected = actual.clone();
                        rows.over(&sampler, axis_y, &mut actual);
                        for (x, target) in expected.chunks_exact_mut(4).enumerate() {
                            let axis_x = sampler.x(x as i64 - 2, sx, sw, width as u32);
                            sampler.over(axis_x, axis_y, target);
                        }
                        assert_eq!(
                            actual, expected,
                            "{channels} {code_target} {width}x{height} crop={sx},{sy} row={y}"
                        );
                    }
                }
            }
        }
    }
}
