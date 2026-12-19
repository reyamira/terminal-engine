//! Opt-in snapshots and row/image deltas against one acknowledged frame.
use crate::{graphics::GraphicPlacement, limits, session::Frame};
use anyhow::{Result, ensure};
use serde::{Serialize, Serializer, ser::SerializeMap};
use std::{collections::HashMap, sync::Arc};
use terminal_engine::InputModes;

pub(crate) struct Delivery {
    enabled: bool,
    next_id: u64,
    baseline: Option<(u64, Arc<Frame>)>,
    pending: Option<(u64, Option<Arc<Frame>>)>,
}

impl Delivery {
    pub(crate) fn new(enabled: bool) -> Self {
        Self {
            enabled,
            next_id: 1,
            baseline: None,
            pending: None,
        }
    }

    /// Retain the outstanding ID, but never acknowledge a pre-resize baseline.
    pub(crate) fn reset(&mut self) {
        self.baseline = None;
        if let Some((_, frame)) = &mut self.pending {
            *frame = None;
        }
    }

    pub(crate) fn ack(&mut self, frame_id: Option<u64>) -> bool {
        let Some((pending_id, _)) = &self.pending else {
            return false;
        };
        if self.enabled && frame_id != Some(*pending_id) {
            return false;
        }
        let (id, frame) = self.pending.take().unwrap();
        if self.enabled {
            self.baseline = frame.map(|frame| (id, frame));
        }
        true
    }

    /// Serialize only the smaller representation. Keep at most two snapshots.
    pub(crate) fn prepare(&mut self, frame: Arc<Frame>, max_bytes: usize) -> Result<String> {
        ensure!(self.pending.is_none(), "frame acknowledgement required");
        let id = self.next_id;
        ensure!(
            id <= 9_007_199_254_740_991,
            "frame ID exceeds JavaScript integer precision"
        );
        let next_id = id
            .checked_add(1)
            .ok_or_else(|| anyhow::anyhow!("frame ID exhausted"))?;
        let json = if !self.enabled {
            #[derive(Serialize)]
            struct Legacy<'a> {
                r#type: &'static str,
                #[serde(flatten)]
                frame: &'a Frame,
            }
            limits::serialize(
                &Legacy {
                    r#type: "frame",
                    frame: &frame,
                },
                max_bytes,
            )?
        } else {
            let parts = viewport(&frame);
            let full = Message {
                r#type: "frame",
                frame_id: id,
                base_frame: None,
                metadata: Metadata::from(frame.as_ref()),
                viewport: Some(&parts),
                viewport_delta: None,
                images: Images::Full(&frame.images),
            };
            let baseline = self.baseline.as_ref().filter(|(_, previous)| {
                previous.columns == frame.columns
                    && previous.rows == frame.rows
                    && previous.viewport_ends.len() == frame.viewport_ends.len()
            });
            if let Some((base_id, previous)) = baseline {
                let old_parts = viewport(previous);
                let changes: Vec<_> = parts
                    .iter()
                    .zip(old_parts)
                    .enumerate()
                    .filter_map(|(index, (current, old))| {
                        (*current != old).then_some((index, *current))
                    })
                    .collect();
                // Hash each bounded payload once, rather than comparing every
                // new payload with every old placement's potentially large RGBA.
                let mut image_index = HashMap::with_capacity(previous.images.len());
                for (index, image) in previous.images.iter().enumerate() {
                    image_index
                        .entry((image.image_width, image.image_height, image.rgba.as_str()))
                        .or_insert(index);
                }
                let images: Vec<_> = frame
                    .images
                    .iter()
                    .map(|image| image_delta(image, &previous.images, &image_index))
                    .collect();
                let delta = Message {
                    r#type: "frame",
                    frame_id: id,
                    base_frame: Some(*base_id),
                    metadata: Metadata::from(frame.as_ref()),
                    viewport: None,
                    viewport_delta: Some(&changes),
                    images: Images::Delta(&images),
                };
                // Both representations are capped even during size measurement.
                // A candidate that exceeds the cap cannot beat one that fits.
                let full_bytes = limits::serialized_size(&full, max_bytes);
                let delta_bytes = limits::serialized_size(&delta, max_bytes);
                match (full_bytes, delta_bytes) {
                    (Ok(full_bytes), Ok(delta_bytes)) if delta_bytes < full_bytes => {
                        limits::serialize(&delta, max_bytes)?
                    }
                    (Err(_), Ok(_)) => limits::serialize(&delta, max_bytes)?,
                    (Ok(_), _) => limits::serialize(&full, max_bytes)?,
                    (Err(error), Err(_)) => return Err(error),
                }
            } else {
                limits::serialize(&full, max_bytes)?
            }
        };
        self.next_id = next_id;
        self.pending = Some((id, self.enabled.then_some(frame)));
        Ok(json)
    }
}

fn viewport(frame: &Frame) -> Vec<&str> {
    let mut start = 0;
    frame
        .viewport_ends
        .iter()
        .map(|&end| {
            let part = &frame.ansi[start..end];
            start = end;
            part
        })
        .collect()
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Message<'a> {
    r#type: &'static str,
    frame_id: u64,
    base_frame: Option<u64>,
    #[serde(flatten)]
    metadata: Metadata,
    #[serde(skip_serializing_if = "Option::is_none")]
    viewport: Option<&'a [&'a str]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    viewport_delta: Option<&'a [(usize, &'a str)]>,
    images: Images<'a>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Metadata {
    columns: u16,
    rows: u16,
    #[serde(rename = "input_modes", skip_serializing_if = "Option::is_none")]
    input_modes: Option<InputModes>,
    mouse_tracking: &'static str,
    bracketed_paste: bool,
    mouse_sgr: bool,
    scrollback_allowed: bool,
}
impl From<&Frame> for Metadata {
    fn from(frame: &Frame) -> Self {
        Self {
            columns: frame.columns,
            rows: frame.rows,
            input_modes: frame.input_modes,
            mouse_tracking: frame.mouse_tracking,
            bracketed_paste: frame.bracketed_paste,
            mouse_sgr: frame.mouse_sgr,
            scrollback_allowed: frame.scrollback_allowed,
        }
    }
}

#[derive(Serialize)]
#[serde(untagged)]
enum Images<'a> {
    Full(&'a [GraphicPlacement]),
    Delta(&'a [ImageDelta<'a>]),
}

enum ImageDelta<'a> {
    Reuse(usize),
    Placement(&'a GraphicPlacement, Option<usize>),
}

fn image_delta<'a>(
    image: &'a GraphicPlacement,
    previous: &[GraphicPlacement],
    image_index: &HashMap<(u32, u32, &str), usize>,
) -> ImageDelta<'a> {
    let pixels = image_index
        .get(&(image.image_width, image.image_height, image.rgba.as_str()))
        .copied();
    if let Some(index) = pixels {
        let old = &previous[index];
        if old.x == image.x
            && old.y == image.y
            && old.width == image.width
            && old.height == image.height
            && old.source_x == image.source_x
            && old.source_y == image.source_y
            && old.source_width == image.source_width
            && old.source_height == image.source_height
            && old.layer == image.layer
            && old.z == image.z
        {
            return ImageDelta::Reuse(index);
        }
    }
    ImageDelta::Placement(image, pixels)
}

impl Serialize for ImageDelta<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        let (image, pixels) = match self {
            Self::Reuse(index) => return index.serialize(serializer),
            Self::Placement(image, pixels) => (image, pixels),
        };
        let mut map = serializer.serialize_map(Some(13))?;
        map.serialize_entry("x", &image.x)?;
        map.serialize_entry("y", &image.y)?;
        map.serialize_entry("width", &image.width)?;
        map.serialize_entry("height", &image.height)?;
        map.serialize_entry("sourceX", &image.source_x)?;
        map.serialize_entry("sourceY", &image.source_y)?;
        map.serialize_entry("sourceWidth", &image.source_width)?;
        map.serialize_entry("sourceHeight", &image.source_height)?;
        map.serialize_entry("imageWidth", &image.image_width)?;
        map.serialize_entry("imageHeight", &image.image_height)?;
        if let Some(index) = pixels {
            map.serialize_entry("rgba", index)?;
        } else {
            map.serialize_entry("rgba", &image.rgba)?;
        }
        map.serialize_entry("layer", &image.layer)?;
        map.serialize_entry("z", &image.z)?;
        map.end()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    use serde_json::{Value, json};

    const MAX_BYTES: usize = 16 * 1024 * 1024;

    fn frame(text: &str, image_x: i64) -> Arc<Frame> {
        let parts: Vec<_> = std::iter::once("\x1b[H\x1b[2J".to_owned())
            .chain((0..24).map(|row| {
                format!(
                    "\x1b[{};1H{:80}",
                    row + 1,
                    if row == 10 { text } else { "unchanged" }
                )
            }))
            .chain(std::iter::once("\x1b[24;1H\x1b[?25h".to_owned()))
            .collect();
        let mut length = 0;
        let viewport_ends = parts
            .iter()
            .map(|part| {
                length += part.len();
                length
            })
            .collect();
        Arc::new(Frame {
            columns: 80,
            rows: 24,
            ansi: parts.concat(),
            viewport_ends,
            images: vec![GraphicPlacement {
                x: image_x,
                y: 0,
                width: 128,
                height: 128,
                source_x: 0,
                source_y: 0,
                source_width: 128,
                source_height: 128,
                image_width: 128,
                image_height: 128,
                rgba: STANDARD.encode(vec![255u8; 128 * 128 * 4]),
                layer: "aboveText",
                z: 0,
            }],
            input_modes: None,
            mouse_tracking: "none",
            bracketed_paste: false,
            mouse_sgr: false,
            scrollback_allowed: true,
        })
    }

    fn prepare(delivery: &mut Delivery, frame: Arc<Frame>) -> Value {
        serde_json::from_str(&delivery.prepare(frame, MAX_BYTES).unwrap()).unwrap()
    }

    #[test]
    fn only_acknowledged_snapshots_become_baselines_and_resize_resets_them() {
        let mut delivery = Delivery::new(true);
        let first = prepare(&mut delivery, frame("before", 0));
        assert_eq!(first["baseFrame"], Value::Null);
        assert!(!delivery.ack(None));
        assert!(!delivery.ack(Some(999)));
        assert!(delivery.prepare(frame("after", 0), MAX_BYTES).is_err());
        assert!(delivery.ack(Some(1)));
        assert!(!delivery.ack(Some(1)));
        let second = prepare(&mut delivery, frame("after", 0));
        assert_eq!(second["baseFrame"], 1);
        delivery.reset();
        assert!(delivery.ack(Some(2)));
        let third = prepare(&mut delivery, frame("after", 0));
        assert_eq!(third["baseFrame"], Value::Null);
        assert!(delivery.ack(Some(3)));
        delivery.reset();
        assert_eq!(
            prepare(&mut delivery, frame("same size resize", 0))["baseFrame"],
            Value::Null
        );
    }

    #[test]
    fn viewport_and_moved_graphics_reduce_actual_serialized_bytes() {
        let mut delivery = Delivery::new(true);
        prepare(&mut delivery, frame("before", 0));
        assert!(delivery.ack(Some(1)));
        let current = frame("unicode 界 🦀", 8);
        let delta_json = delivery.prepare(current.clone(), MAX_BYTES).unwrap();
        let delta: Value = serde_json::from_str(&delta_json).unwrap();
        let full_json = Delivery::new(true)
            .prepare(current.clone(), MAX_BYTES)
            .unwrap();
        assert_eq!(delta["viewportDelta"].as_array().unwrap().len(), 1);
        assert_eq!(delta["images"][0]["rgba"], 0);
        assert_eq!(delta["images"][0]["x"], 8);
        let mut parts = viewport(&frame("before", 0))
            .iter()
            .map(|part| part.to_string())
            .collect::<Vec<_>>();
        for change in delta["viewportDelta"].as_array().unwrap() {
            parts[change[0].as_u64().unwrap() as usize] = change[1].as_str().unwrap().to_owned();
        }
        assert_eq!(parts.concat(), current.ansi);
        assert!(delta_json.len() * 10 < full_json.len());
        println!(
            "actual host wire bytes: full={}, delta={}, saved={} ({:.2}%)",
            full_json.len(),
            delta_json.len(),
            full_json.len() - delta_json.len(),
            100.0 * (full_json.len() - delta_json.len()) as f64 / full_json.len() as f64
        );
        assert!(delivery.ack(Some(2)));
        let unchanged = prepare(&mut delivery, current);
        assert_eq!(unchanged["images"], json!([0]));
        assert_eq!(unchanged["viewportDelta"], json!([]));
        let mut text_before = frame("before", 0);
        Arc::get_mut(&mut text_before).unwrap().images.clear();
        let mut text_after = frame("unicode 界 🦀", 0);
        Arc::get_mut(&mut text_after).unwrap().images.clear();
        let mut text_delivery = Delivery::new(true);
        prepare(&mut text_delivery, text_before);
        assert!(text_delivery.ack(Some(1)));
        let text_delta = text_delivery
            .prepare(text_after.clone(), MAX_BYTES)
            .unwrap();
        let text_full = Delivery::new(true).prepare(text_after, MAX_BYTES).unwrap();
        assert!(text_delta.len() * 2 < text_full.len());
        println!(
            "actual viewport-only bytes: full={}, delta={}, saved={} ({:.2}%)",
            text_full.len(),
            text_delta.len(),
            text_full.len() - text_delta.len(),
            100.0 * (text_full.len() - text_delta.len()) as f64 / text_full.len() as f64
        );
    }

    #[test]
    fn image_replacement_deletion_and_legacy_frames_remain_complete() {
        let mut legacy = Delivery::new(false);
        let snapshot = prepare(&mut legacy, frame("legacy", 0));
        assert!(snapshot["ansi"].is_string());
        assert!(snapshot.get("viewport").is_none());
        assert!(snapshot.get("frameId").is_none());
        assert!(legacy.ack(None));

        let mut delivery = Delivery::new(true);
        prepare(&mut delivery, frame("before", 0));
        assert!(delivery.ack(Some(1)));
        let mut changed = frame("after", 0);
        Arc::get_mut(&mut changed).unwrap().images[0].rgba =
            STANDARD.encode(vec![0u8; 128 * 128 * 4]);
        assert!(prepare(&mut delivery, changed)["images"][0]["rgba"].is_string());
        assert!(delivery.ack(Some(2)));
        let mut empty = frame("after", 0);
        Arc::get_mut(&mut empty).unwrap().images.clear();
        assert_eq!(prepare(&mut delivery, empty)["images"], json!([]));
    }

    #[test]
    fn full_fallback_and_byte_limits_do_not_create_pending_baselines() {
        let mut delivery = Delivery::new(true);
        assert!(delivery.prepare(frame("before", 0), 64).is_err());
        let first = prepare(&mut delivery, frame("before", 0));
        assert_eq!(first["frameId"], 1);
        assert!(delivery.ack(Some(1)));
        let mut changed = frame("after", 0);
        let changed_frame = Arc::get_mut(&mut changed).unwrap();
        changed_frame.columns = 81;
        assert_eq!(prepare(&mut delivery, changed)["baseFrame"], Value::Null);

        let tiny = |text: &str| {
            let mut tiny = frame("tiny", 0);
            let value = Arc::get_mut(&mut tiny).unwrap();
            value.images.clear();
            value.ansi = text.to_owned();
            value.viewport_ends = vec![1, 2];
            tiny
        };
        let mut delivery = Delivery::new(true);
        prepare(&mut delivery, tiny("ab"));
        assert!(delivery.ack(Some(1)));
        let replacement = prepare(&mut delivery, tiny("cd"));
        assert!(
            replacement.get("viewport").is_some(),
            "full frames win when patch overhead is larger"
        );
        assert_eq!(replacement["baseFrame"], Value::Null);
    }
}
