use super::*;
use crate::{
    Session, SessionOptions,
    render_core::{RenderOptions, Scene, TextResources, images::Layers, search::SearchHighlight},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use std::{cell::RefCell, rc::Rc};

fn session() -> Session {
    Session::replay(SessionOptions {
        columns: 12,
        rows: 2,
        cell_width: 4,
        cell_height: 4,
        shell_integration: false,
        ..Default::default()
    })
    .unwrap()
}

fn image(session: &mut Session, pixels: &[u8]) {
    session
        .feed(
            format!(
                "\x1b[1;9H\x1b_Ga=T,f=32,i=7,s=1,v=1,c=1,r=1,z=1,q=2;{}\x1b\\",
                STANDARD.encode(pixels)
            )
            .as_bytes(),
        )
        .unwrap();
}

fn options() -> RenderOptions {
    RenderOptions {
        cell_width: 4,
        cell_height: 4,
        baseline: 3.0,
        padding: 0,
        show_cursor: false,
        ..Default::default()
    }
}

#[test]
fn captures_keep_pixels_placements_and_native_search_after_rebind_and_drop() {
    let mut source = session();
    source.feed(b"find find").unwrap();
    image(&mut source, &[255, 0, 0, 255]);
    let mut view = source.view().unwrap();
    source
        .feed(b"\x1b[2;9H\x1b_Ga=p,i=7,p=2,c=1,r=1,z=-1,q=2\x1b\\")
        .unwrap();
    source
        .feed(b"\x1b_Ga=t,f=24,i=8,s=1,v=1,q=2;AAAA\x1b\\")
        .unwrap();
    let active = view.search("find", None).unwrap().selected.unwrap().start;
    let other = if active.column == 0 { 5 } else { 0 };
    let captured = Source::View(&mut view)
        .capture(&FrameCaptureOptions::default())
        .unwrap();
    assert_eq!(captured.images.len(), 1);
    assert_eq!(captured.frame().placements.len(), 2);
    assert_eq!(
        captured.search.at(active.column, active.row),
        Some(SearchHighlight::ActiveMatch)
    );
    assert_eq!(captured.search.at(other, 0), Some(SearchHighlight::Match));
    image(&mut source, &[0, 255, 0, 255]);
    source.resize(6, 3, 4, 4).unwrap();
    let replacement = session();
    view.bind(&replacement).unwrap();
    drop(view);
    drop(source);
    drop(replacement);
    assert_eq!((captured.frame().columns, captured.frame().rows), (12, 2));
    captured
        .with_image(7, |image| assert_eq!(image.pixels, [255, 0, 0, 255]))
        .unwrap();
    let mut highlights = SearchHighlights::default();
    highlights.update(&mut Source::Captured(&captured)).unwrap();
    assert_eq!(
        highlights.at(active.column, active.row),
        Some(SearchHighlight::ActiveMatch)
    );
    assert!(!highlights.update(&mut Source::Captured(&captured)).unwrap());
    let mut layers = Layers::default();
    assert!(
        layers
            .update(&mut Source::Captured(&captured), &options())
            .unwrap()
    );
    let pixels = layers.over.as_ref().unwrap().data().to_vec();
    assert!(
        !layers
            .update(&mut Source::Captured(&captured), &options())
            .unwrap()
    );
    assert_eq!(pixels, layers.over.as_ref().unwrap().data());
    assert!(
        pixels
            .chunks_exact(4)
            .any(|pixel| pixel == [255, 0, 0, 255])
    );
}

#[test]
fn capture_budgets_reject_cells_text_images_placements_and_search() {
    let mut source = session();
    source.feed(b"find find").unwrap();
    image(&mut source, &[255, 0, 0, 255]);
    source.search("find", None).unwrap();
    for limits in [
        FrameCaptureOptions {
            max_cells: 23,
            ..Default::default()
        },
        FrameCaptureOptions {
            max_placements: 0,
            ..Default::default()
        },
        FrameCaptureOptions {
            max_images: 0,
            ..Default::default()
        },
        FrameCaptureOptions {
            max_image_pixels: 0,
            ..Default::default()
        },
        FrameCaptureOptions {
            max_bytes: 1,
            ..Default::default()
        },
    ] {
        let error = Source::Session(&mut source).capture(&limits).err().unwrap();
        assert_eq!(error.kind(), ErrorKind::LimitExceeded);
    }
    let mut search = SearchHighlights::default();
    assert_eq!(
        search
            .update_bounded(&mut Source::Session(&mut source), 0)
            .unwrap_err()
            .kind(),
        ErrorKind::LimitExceeded
    );
    // Overscan and UTF-8 strings count even when they do not paint viewport cells.
    let frame = Frame {
        columns: 1,
        rows: 1,
        overscan_lines: vec![FrameRow {
            cells: vec![FrameCell {
                text: "a".repeat(1024),
                ..Default::default()
            }],
            ..Default::default()
        }],
        ..Default::default()
    };
    let limit = size_of::<RenderableFrame>() + size_of::<FrameRow>() + size_of::<FrameCell>();
    assert_eq!(
        RenderableFrame::capture(
            &frame,
            &FrameCaptureOptions {
                max_bytes: limit,
                ..Default::default()
            }
        )
        .err()
        .unwrap()
        .kind(),
        ErrorKind::LimitExceeded
    );
}

#[test]
fn placement_crop_validation_rejects_overflow_and_missing_pixels() {
    let image = ImageResource {
        id: 7,
        width: 1,
        height: 1,
        format: "rgba",
        pixels: &[1, 2, 3, 4],
        generation: 1,
    };
    let mut placement = ImagePlacement {
        generation: 1,
        image_id: 7,
        placement_id: 1,
        layer: "above_text",
        z: 1,
        column: -1,
        row: -1,
        offset_x: 0,
        offset_y: 0,
        width: 4,
        height: 4,
        source_x: 0,
        source_y: 0,
        source_width: 1,
        source_height: 1,
    };
    validate_placement(&placement, &image).unwrap();
    placement.source_x = u32::MAX;
    assert_eq!(
        validate_placement(&placement, &image).unwrap_err().kind(),
        ErrorKind::InvalidData
    );
    placement.source_x = 0;
    placement.source_height = 0;
    assert!(validate_placement(&placement, &image).is_err());
    assert_eq!(
        validate_pixels(
            &ImageResource {
                pixels: &[1, 2, 3],
                ..image
            },
            1
        )
        .unwrap_err()
        .kind(),
        ErrorKind::InvalidData
    );
}

#[test]
fn immutable_captures_reuse_scene_and_replaced_pixels_invalidate_it() {
    let mut source = session();
    image(&mut source, &[255, 0, 0, 255]);
    let first = RenderableFrame::capture(&mut source, &FrameCaptureOptions::default()).unwrap();
    image(&mut source, &[0, 255, 0, 255]);
    let second = RenderableFrame::capture(&mut source, &FrameCaptureOptions::default()).unwrap();
    drop(source);
    let options = options();
    let resources = Rc::new(RefCell::new(TextResources::new(&options).unwrap()));
    let mut scene = Scene::new(resources, options);
    scene.update(Source::Captured(&first)).unwrap();
    scene.update(Source::Captured(&first)).unwrap();
    assert!(scene.dirty.is_empty());
    assert!(!scene.layers_changed);
    scene.update(Source::Captured(&second)).unwrap();
    assert_eq!(scene.dirty, [0, 1]);
    assert!(scene.layers_changed);
    let pixels = scene.layers.over.as_ref().unwrap().data();
    assert!(
        pixels
            .chunks_exact(4)
            .any(|pixel| pixel == [0, 255, 0, 255])
    );
    scene.update(Source::Captured(&second)).unwrap();
    assert!(scene.dirty.is_empty());
}

#[cfg(feature = "render-cpu")]
#[test]
fn detached_cpu_output_matches_live_search_and_images_after_source_drop() {
    let mut source = session();
    source.feed(b"find find").unwrap();
    source.search("find", None).unwrap();
    image(&mut source, &[230, 60, 20, 128]);
    let renderer = crate::headless::Renderer::new(options()).unwrap();
    let expected = renderer.render_session(&mut source).unwrap();
    let capture = RenderableFrame::capture(&mut source, &FrameCaptureOptions::default()).unwrap();
    source.feed(b"\x1b_Ga=d,d=A,q=2\x1b\\\x1b[2J").unwrap();
    source.search("", None).unwrap();
    drop(source);
    let actual = renderer.render_captured(&capture).unwrap();
    assert_eq!(actual.rgba(), expected.rgba());
}

#[test]
fn synchronized_captures_do_not_share_retained_presentation_identity() {
    let frame = Frame {
        columns: 1,
        rows: 1,
        synchronized_output: true,
        ..Default::default()
    };
    let first = RenderableFrame::capture(&frame, &FrameCaptureOptions::default()).unwrap();
    let second = RenderableFrame::capture(&frame, &FrameCaptureOptions::default()).unwrap();
    let mut sync = crate::render_core::sync::SynchronizedOutput::default();
    assert!(sync.update(&mut Source::Captured(&first)).unwrap());
    assert!(sync.same_source(&Source::Captured(&first)));
    assert!(!sync.same_source(&Source::Captured(&second)));
    assert!(sync.update(&mut Source::Captured(&second)).unwrap());
    assert!(sync.same_source(&Source::Captured(&second)));
}
