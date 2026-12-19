use super::*;
use crate::interchange::{Image, ImageKey, PixelFormat};
use std::collections::HashMap;

impl RenderableFrame {
    /// Consume a frame and decoded exchange images without accessing a live source.
    ///
    /// Every frame placement must match an exchange placement, including its exact
    /// image ID, generation, layer, and geometry. Placement order can differ.
    /// Only one generation of each image ID is allowed. Both CPU and GPU renderers
    /// can render the result through their existing captured-frame interfaces.
    /// The byte limit also includes temporary placement-validation metadata.
    pub fn from_exchange(
        frame: Frame,
        mut resources: Vec<Image>,
        options: &FrameCaptureOptions,
    ) -> Result<Self> {
        let mut budget = Budget {
            used: size_of::<Self>(),
            limit: options.max_bytes,
        };
        budget.add(0, 1)?;
        check_frame(&frame, options, &mut budget)?;
        images::validate_layers(&frame.placements)?;
        if resources.len() > options.max_images {
            return Err(limit());
        }
        budget.add(resources.len(), size_of::<OwnedImage>())?;
        budget.add(
            frame.placements.len(),
            size_of::<(&ImagePlacement, usize)>(),
        )?;
        resources.sort_unstable_by_key(|image| image.key.id);
        if resources
            .windows(2)
            .any(|pair| pair[0].key.id == pair[1].key.id)
        {
            return Err(Error::data("duplicate or ambiguous detached image ID"));
        }
        let mut images = Vec::new();
        images.try_reserve_exact(resources.len())?;
        // Compare multisets: ordering is irrelevant but multiplicity matters.
        let mut placements = HashMap::new();
        placements.try_reserve(frame.placements.len())?;
        for placement in &frame.placements {
            *placements.entry(placement).or_insert(0usize) += 1;
        }
        let mut placement_count = 0usize;
        for image in resources {
            placement_count = placement_count
                .checked_add(image.placements.len())
                .ok_or_else(limit)?;
            if placement_count > options.max_placements {
                return Err(limit());
            }
            let owned = OwnedImage {
                id: image.key.id,
                generation: image.key.generation,
                width: image.width,
                height: image.height,
                format: match image.format {
                    PixelFormat::Rgb => "rgb",
                    PixelFormat::Rgba => "rgba",
                },
                pixels: image.pixels,
            };
            validate_pixels(&owned.resource(), options.max_image_pixels)?;
            budget.add(owned.pixels.len(), 1)?;
            for placement in image.placements {
                placement.validate(owned.width, owned.height)?;
                let placement = native_placement(image.key, &placement)?;
                let count = placements
                    .get_mut(&placement)
                    .ok_or_else(|| Error::data("exchange image placement does not match frame"))?;
                *count -= 1;
                if *count == 0 {
                    placements.remove(&placement);
                }
            }
            images.push(owned);
        }
        if !placements.is_empty() {
            return Err(Error::data(
                "frame image placement has no matching exchange resource",
            ));
        }
        drop(placements);
        Ok(Self {
            id: uuid::Uuid::new_v4(),
            frame,
            images,
            search: SearchHighlights::default(),
        })
    }
}

fn native_placement(
    key: ImageKey,
    p: &crate::interchange::ImagePlacement,
) -> Result<ImagePlacement> {
    let layer = match p.layer.as_str() {
        "below_background" => "below_background",
        "below_text" => "below_text",
        "above_text" => "above_text",
        _ => return Err(Error::data("unsupported exchange image layer")),
    };
    Ok(ImagePlacement {
        image_id: key.id,
        generation: key.generation,
        placement_id: p.placement_id,
        layer,
        z: p.z,
        column: p.column,
        row: p.row,
        offset_x: p.offset_x,
        offset_y: p.offset_y,
        width: p.width,
        height: p.height,
        source_x: p.source_x,
        source_y: p.source_y,
        source_width: p.source_width,
        source_height: p.source_height,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render_core::{RenderOptions, images::Layers};

    fn inputs() -> (Frame, Vec<Image>) {
        let placement = crate::interchange::ImagePlacement {
            placement_id: 1,
            layer: "above_text".into(),
            z: 1,
            column: 0,
            row: 0,
            offset_x: 0,
            offset_y: 0,
            width: 4,
            height: 4,
            source_x: 0,
            source_y: 0,
            source_width: 1,
            source_height: 1,
        };
        let key = ImageKey {
            id: 7,
            generation: 3,
        };
        let mut second = placement.clone();
        second.placement_id = 2;
        second.column = 1;
        let frame = Frame {
            columns: 2,
            rows: 1,
            placements: vec![
                native_placement(key, &placement).unwrap(),
                native_placement(key, &second).unwrap(),
            ],
            ..Default::default()
        };
        let images = vec![Image {
            key,
            width: 1,
            height: 1,
            format: PixelFormat::Rgba,
            pixels: vec![255, 0, 0, 255],
            // Attachment order need not match the frame.
            placements: vec![second, placement],
        }];
        (frame, images)
    }

    #[test]
    fn exchange_frame_renders_owned_pixels_without_a_live_source() {
        let (frame, images) = inputs();
        let pixels = images[0].pixels.as_ptr();
        let captured =
            RenderableFrame::from_exchange(frame, images, &FrameCaptureOptions::default()).unwrap();
        captured
            .with_image(7, |image| {
                assert_eq!(image.generation, 3);
                assert_eq!(image.pixels.as_ptr(), pixels);
            })
            .unwrap();
        let options = RenderOptions {
            cell_width: 4,
            cell_height: 4,
            baseline: 3.0,
            padding: 0,
            show_cursor: false,
            ..Default::default()
        };
        let mut layers = Layers::default();
        layers
            .update(&mut Source::Captured(&captured), &options)
            .unwrap();
        assert!(
            layers
                .over
                .as_ref()
                .unwrap()
                .data()
                .chunks_exact(4)
                .all(|pixel| pixel == [255, 0, 0, 255])
        );
        #[cfg(feature = "render-cpu")]
        {
            let renderer = crate::headless::Renderer::new(options).unwrap();
            let rendered = renderer.render_captured(&captured).unwrap();
            assert!(
                rendered
                    .rgba()
                    .chunks_exact(4)
                    .all(|pixel| pixel == [255, 0, 0, 255])
            );
        }
    }

    #[test]
    fn exchange_frame_rejects_malformed_resources_and_mismatched_placements() {
        for malformed in 0..10 {
            let (mut frame, mut images) = inputs();
            match malformed {
                0 => {
                    images[0].pixels.pop();
                }
                1 => images[0].width = 0,
                2 => images[0].key.generation += 1,
                3 => images[0].placements[0].source_x = u32::MAX,
                4 => images[0].placements[0].source_height = 0,
                5 => images[0].placements[0].layer = "file:///host/image".into(),
                6 => images[0].placements[0].width += 1,
                7 => images[0].placements.clear(),
                8 => frame.placements.push(frame.placements[0].clone()),
                9 => {
                    let mut duplicate = images[0].clone();
                    duplicate.key.generation += 1;
                    images.push(duplicate);
                }
                _ => unreachable!(),
            }
            assert!(
                RenderableFrame::from_exchange(frame, images, &FrameCaptureOptions::default())
                    .is_err(),
                "malformed resource case {malformed}"
            );
        }
    }

    #[test]
    fn exchange_frame_enforces_capture_limits() {
        for limited in 0..6 {
            let (frame, images) = inputs();
            let mut options = FrameCaptureOptions::default();
            match limited {
                0 => options.max_bytes = 0,
                1 => options.max_cells = 1,
                2 => options.max_images = 0,
                3 => options.max_placements = 1,
                4 => options.max_image_pixels = 0,
                5 => {
                    // Frame and validation metadata fit, but the pixels do not.
                    options.max_bytes = size_of::<RenderableFrame>()
                        + frame.placements.len()
                            * (size_of::<ImagePlacement>() + size_of::<(&ImagePlacement, usize)>())
                        + size_of::<OwnedImage>();
                }
                _ => unreachable!(),
            }
            let error = RenderableFrame::from_exchange(frame, images, &options)
                .err()
                .unwrap();
            assert_eq!(
                error.kind(),
                ErrorKind::LimitExceeded,
                "limit case {limited}"
            );
        }
    }
}
