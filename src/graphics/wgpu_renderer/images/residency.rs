use super::{
    CachedImage, GpuMemoryUsage, Image, ImageKey, ImageResources, Images, RenderOptions, Result,
    Source,
};
use crate::{Error, ErrorKind, render_core::images::validate_image};
use sha2::{Digest, Sha256};
use std::rc::{Rc, Weak};

impl Drop for Images {
    fn drop(&mut self) {
        self.textures.clear();
        let mut shared = self.shared.borrow_mut();
        shared.retain(|_, image| image.strong_count() != 0);
        shared.shrink_to_fit();
    }
}

impl ImageResources {
    pub(in super::super) fn memory_usage(&self) -> GpuMemoryUsage {
        let textures = self.textures.borrow();
        GpuMemoryUsage {
            texture_bytes: textures
                .values()
                .filter_map(Weak::upgrade)
                .map(|image| {
                    u64::from(image.texture.width()) * u64::from(image.texture.height()) * 4
                })
                .sum(),
            cache_bytes: (textures.capacity() * std::mem::size_of::<(ImageKey, Weak<Image>)>())
                as u64,
            ..Default::default()
        }
    }

    pub(in super::super) fn trim_caches(&self) {
        let mut textures = self.textures.borrow_mut();
        textures.retain(|_, image| image.strong_count() != 0);
        textures.shrink_to_fit();
    }
}

impl Images {
    pub(super) fn update_textures(
        &mut self,
        source: &mut Source<'_>,
        options: &RenderOptions,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        mut bytes: usize,
    ) -> Result<bool> {
        let mut geometry_changed = false;
        self.shared
            .borrow_mut()
            .retain(|_, image| image.strong_count() != 0);
        let mut visited = std::collections::HashSet::new();
        for placement in &self.placements {
            if !visited.insert(placement.image_id) {
                continue;
            }
            source.with_image(placement.image_id, |resource| -> Result<()> {
                let channels = validate_image(&resource, options)?;
                let allocation =
                    usize::try_from(u64::from(resource.width) * u64::from(resource.height) * 4)
                        .map_err(|_| {
                            Error::new(
                                ErrorKind::LimitExceeded,
                                "terminal image allocation exceeds byte limit",
                            )
                        })?;
                options.check_bytes(bytes, allocation)?;
                bytes += allocation;
                if resource.width > device.limits().max_texture_dimension_2d
                    || resource.height > device.limits().max_texture_dimension_2d
                {
                    return Err(Error::new(
                        ErrorKind::LimitExceeded,
                        "terminal image exceeds GPU texture limit",
                    ));
                }
                geometry_changed |= self.textures.get(&resource.id).is_none_or(|image| {
                    image.texture.width() != resource.width
                        || image.texture.height() != resource.height
                });
                if self.textures.get(&resource.id).is_some_and(|image| {
                    image.generation == resource.generation
                        && image.texture.width() == resource.width
                        && image.texture.height() == resource.height
                }) {
                    self.performance.update(|stats| stats.image_cache_hits += 1);
                    return Ok(());
                }
                // A lone renderer cannot reuse a peer's texture. Avoid a full
                // cryptographic pass over each incoming video frame.
                let key = (Rc::strong_count(&self.shared) > 2).then(|| ImageKey::Content {
                    digest: Sha256::digest(resource.pixels).into(),
                    channels,
                    width: resource.width,
                    height: resource.height,
                });
                if let Some(image) =
                    key.and_then(|key| self.shared.borrow().get(&key).and_then(Weak::upgrade))
                {
                    self.performance.update(|stats| stats.image_cache_hits += 1);
                    self.textures.insert(
                        resource.id,
                        CachedImage {
                            generation: resource.generation,
                            image,
                        },
                    );
                    return Ok(());
                }
                // Reuse a same-size allocation only after its last view releases it.
                // Unwrapping also expires the old content key's weak reference.
                let reusable = self
                    .textures
                    .remove(&resource.id)
                    .filter(|image| {
                        image.texture.width() == resource.width
                            && image.texture.height() == resource.height
                    })
                    .and_then(|image| Rc::into_inner(image.image));
                let measurement = self
                    .performance
                    .start(super::super::performance::Stage::ImageUpload);
                let image = Rc::new(if let Some(mut image) = reusable {
                    image.write_pixels(&resource, channels, queue, &self.performance);
                    image
                } else {
                    Image::upload(
                        &resource,
                        channels,
                        device,
                        queue,
                        &self.pipeline,
                        &self.sampler,
                        &self.performance,
                    )
                });
                drop(measurement);
                let key = key.unwrap_or_else(|| ImageKey::Private(Rc::as_ptr(&image)));
                self.shared.borrow_mut().insert(key, Rc::downgrade(&image));
                self.textures.insert(
                    resource.id,
                    CachedImage {
                        generation: resource.generation,
                        image,
                    },
                );
                Ok(())
            })??;
        }
        Ok(geometry_changed)
    }
}
