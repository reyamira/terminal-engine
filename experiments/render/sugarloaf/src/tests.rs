use super::*;
use terminal_engine::{Session, SessionOptions};

#[test]
fn native_consumer_copy_matches_incremental_render() -> Result<()> {
    let resources = SharedResources::new()?;
    let mut renderer = resources.renderer(true, 160, 88)?;
    let mut clean = resources.renderer(true, 160, 88)?;
    let mut session = Session::replay(SessionOptions {
        columns: 16,
        rows: 4,
        cell_width: 10,
        cell_height: 22,
        shell_integration: false,
        ..Default::default()
    })?;
    session.feed("\x1b[?25lffi -> !=\r\n日本語 🦀\r\nthird line".as_bytes())?;
    let mut view = session.view()?;
    renderer.draw_view(&mut view)?;
    session.feed(b"\x1b[1;1Hchanged")?;
    renderer.draw_view(&mut view)?;
    clean.draw_view(&mut view)?;
    assert_eq!(renderer.read()?, clean.read()?);
    let target = renderer.gpu_target().unwrap();
    let destination = target.device().create_texture(&wgpu::TextureDescriptor {
        label: Some("Independent native texture consumer"),
        size: target.texture().size(),
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8Unorm,
        usage: wgpu::TextureUsages::COPY_DST
            | wgpu::TextureUsages::COPY_SRC
            | wgpu::TextureUsages::TEXTURE_BINDING,
        view_formats: &[],
    });
    target.copy_to(&destination);
    let consumer = target.read_texture(&destination)?;
    let producer = target.read()?;
    assert!(
        producer
            .chunks_exact(4)
            .any(|pixel| pixel != &producer[..4])
    );
    assert_eq!(consumer, producer);
    Ok(())
}

#[test]
fn run_shaping_forms_ligatures_and_rasterizes_fallback() -> Result<()> {
    let resources = SharedResources::new()?;
    let mut shared = resources.0.borrow_mut();
    let fonts = &mut shared.fonts;
    let font = fonts.choose("->", false, false)?;
    let arrow = fonts.shape(font, "->", &[(0, 0), (1, 1)], 2)?;
    let dash = fonts.shape(font, "-", &[(0, 0)], 1)?;
    let greater = fonts.shape(font, ">", &[(0, 0)], 1)?;
    assert_ne!(
        arrow.iter().map(|g| g.glyph).collect::<Vec<_>>(),
        vec![dash[0].glyph, greater[0].glyph],
        "cross-cell code shaping must join the arrow"
    );
    let font = fonts.choose("لا", false, false)?;
    let arabic = fonts.shape(font, "لا", &[(0, 0), (2, 1)], 2)?;
    assert_eq!(
        arabic.len(),
        1,
        "fallback must retain contextual Arabic ligatures"
    );
    let rtl_font = fonts.choose("سلام", false, false)?;
    let joined = fonts.shape(rtl_font, "سلام", &[(0, 50), (2, 51), (4, 52), (6, 53)], 54)?;
    let positions: Vec<_> = joined
        .iter()
        .map(|g| g.column as i32 * 10 + i32::from(g.x))
        .collect();
    assert!(
        positions.windows(2).all(|pair| pair[0] <= pair[1]),
        "RTL must keep the shaper's visual order"
    );
    assert!(
        positions.iter().all(|&x| (500..540).contains(&x)),
        "RTL must stay inside its fixed grid span"
    );
    for glyph in arabic.iter() {
        assert_ne!(glyph.glyph, 0);
        let image = fonts.raster(GlyphKey {
            font_id: font as u32,
            glyph_id: glyph.glyph,
            size_bucket: 64,
        });
        assert!(image.data.iter().any(|&pixel| pixel != 0));
    }
    Ok(())
}
