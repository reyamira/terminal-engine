//! Bounded, decoded Kitty graphics. Only inline transmission is enabled.
use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde::Serialize;
use terminal_engine::{ImagePlacement, ImageResource, Result, Session, SessionOptions};

pub const CELL_WIDTH: u32 = 8;
pub const CELL_HEIGHT: u32 = 16;
#[cfg(test)]
const MAX_PLACEMENTS: usize = 128;

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GraphicPlacement {
    pub x: i64,
    pub y: i64,
    pub width: u32,
    pub height: u32,
    pub source_x: u32,
    pub source_y: u32,
    pub source_width: u32,
    pub source_height: u32,
    pub image_width: u32,
    pub image_height: u32,
    pub rgba: String,
    pub layer: &'static str,
    pub z: i32,
}

pub fn configure(options: &mut SessionOptions, limits: &crate::Limits) {
    options.cell_width = CELL_WIDTH;
    options.cell_height = CELL_HEIGHT;
    options.image_storage_limit = limits.graphics_storage_bytes as u64;
    options.image_file_access = false;
    options.image_temp_file_access = false;
    options.image_shared_memory_access = false;
}

/// Export complete placements, not protocol data or local image references.
/// Both decoded bytes and placement count are bounded for every frame.
pub fn capture_placements(
    session: &Session,
    placements: &[ImagePlacement],
    limits: &crate::Limits,
) -> Result<Vec<GraphicPlacement>> {
    let mut output = Vec::new();
    let mut decoded_bytes = 0;
    for placement in placements {
        if output.len() == limits.max_graphics_placements {
            break;
        }
        let layer = match placement.layer {
            "below_background" => "belowBackground",
            "below_text" => "belowText",
            "above_text" => "aboveText",
            _ => continue,
        };
        let encoded = session.with_image(placement.image_id, |image| {
            encode_pixels(
                image,
                limits.graphics_inline_bytes - decoded_bytes,
                limits.max_image_edge,
            )
        })?;
        let Some((rgba, bytes, image_width, image_height)) = encoded else {
            continue;
        };
        output.push(GraphicPlacement {
            x: i64::from(placement.column) * i64::from(CELL_WIDTH) + i64::from(placement.offset_x),
            y: i64::from(placement.row) * i64::from(CELL_HEIGHT) + i64::from(placement.offset_y),
            width: placement.width,
            height: placement.height,
            source_x: placement.source_x,
            source_y: placement.source_y,
            source_width: placement.source_width,
            source_height: placement.source_height,
            image_width,
            image_height,
            rgba,
            layer,
            z: placement.z,
        });
        decoded_bytes += bytes;
    }
    output.sort_by_key(|placement| (layer_order(placement.layer), placement.z));
    Ok(output)
}

fn encode_pixels(
    image: ImageResource<'_>,
    remaining: usize,
    max_edge: u32,
) -> Option<(String, usize, u32, u32)> {
    if image.width == 0 || image.height == 0 || image.width > max_edge || image.height > max_edge {
        return None;
    }
    let pixels = image.width as usize * image.height as usize;
    let bytes = pixels * 4;
    if bytes > remaining {
        return None;
    }
    let rgba = match image.format {
        "rgba" if image.pixels.len() == bytes => STANDARD.encode(image.pixels),
        "rgb" if image.pixels.len() == pixels * 3 => {
            let mut rgba = Vec::with_capacity(bytes);
            for pixel in image.pixels.chunks_exact(3) {
                rgba.extend_from_slice(&[pixel[0], pixel[1], pixel[2], 255]);
            }
            STANDARD.encode(rgba)
        }
        _ => return None,
    };
    Some((rgba, bytes, image.width, image.height))
}

fn layer_order(layer: &str) -> u8 {
    match layer {
        "belowBackground" => 0,
        "belowText" => 1,
        _ => 2,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session() -> Session {
        let mut options = SessionOptions::default();
        configure(&mut options, &crate::Limits::default());
        options.columns = 20;
        options.rows = 6;
        Session::replay(options).unwrap()
    }

    #[test]
    fn inline_pixels_and_deletion_without_host_grants() {
        let mut session = session();
        let capabilities = session.graphics_capabilities().unwrap();
        assert!(capabilities.direct);
        assert!(!capabilities.file_access);
        assert!(!capabilities.temp_file_access);
        assert!(!capabilities.shared_memory_access);
        session
            .feed(b"\x1b_Ga=T,f=32,s=1,v=1,c=4,r=2,i=7,q=2;/wAA/w==\x1b\\")
            .unwrap();
        let placements = session.frame().unwrap().placements.clone();
        let limits = crate::Limits::default();
        let images = capture_placements(&session, &placements, &limits).unwrap();
        assert_eq!(images.len(), 1);
        let image = &images[0];
        assert_eq!(image.rgba, "/wAA/w==");
        assert_eq!((image.width, image.height), (32, 32));
        assert_eq!((image.image_width, image.image_height), (1, 1));
        session.feed(b"\x1b_Ga=d,d=I,i=7,q=2\x1b\\").unwrap();
        let placements = session.frame().unwrap().placements.clone();
        assert!(
            capture_placements(&session, &placements, &limits)
                .unwrap()
                .is_empty()
        );
        for transmission in [
            "\x1b_Ga=T,f=24,s=1,v=1,i=8,q=2;/wAA\x1b\\",
            "\x1b_Ga=T,f=100,i=8,q=2;iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVQI12P4z8DwHwAFAAH/cpxSZwAAAABJRU5ErkJggg==\x1b\\",
        ] {
            session.feed(transmission.as_bytes()).unwrap();
            let placements = session.frame().unwrap().placements.clone();
            let images = capture_placements(&session, &placements, &limits).unwrap();
            assert_eq!(images.len(), 1);
            assert_eq!(images[0].rgba, "/wAA/w==");
            session.feed(b"\x1b_Ga=d,d=I,i=8,q=2\x1b\\").unwrap();
        }
    }

    #[test]
    fn bounds_decoded_placements() {
        let mut session = session();
        session
            .feed(b"\x1b_Ga=t,f=32,s=1,v=1,i=7,q=2;/wAA/w==\x1b\\")
            .unwrap();
        for id in 1..=MAX_PLACEMENTS + 10 {
            session
                .feed(format!("\x1b[1;1H\x1b_Ga=p,i=7,p={id},c=1,r=1,q=2\x1b\\").as_bytes())
                .unwrap();
        }
        let placements = session.frame().unwrap().placements.clone();
        assert_eq!(
            capture_placements(&session, &placements, &crate::Limits::default())
                .unwrap()
                .len(),
            MAX_PLACEMENTS
        );
        let limits = crate::Limits {
            max_graphics_placements: 2,
            graphics_inline_bytes: 4,
            ..crate::Limits::default()
        };
        assert_eq!(
            capture_placements(&session, &placements, &limits)
                .unwrap()
                .len(),
            1
        );
        let limits = crate::Limits {
            graphics_inline_bytes: 8,
            ..limits
        };
        assert_eq!(
            capture_placements(&session, &placements, &limits)
                .unwrap()
                .len(),
            2
        );
        let limits = crate::Limits {
            graphics_inline_bytes: 0,
            ..limits
        };
        assert!(
            capture_placements(&session, &placements, &limits)
                .unwrap()
                .is_empty()
        );
    }
}
