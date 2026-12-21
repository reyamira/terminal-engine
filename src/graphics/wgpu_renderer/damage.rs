use super::*;

/// A persistent compositor texture with an explicitly committed damage baseline.
///
/// Keep one target per retained texture. Use ordinary `encode_present` for a new
/// swapchain image unless its previous contents are known to be preserved.
pub struct PresentationTarget {
    texture: wgpu::Texture,
    state: Rc<RefCell<TargetState>>,
}

impl PresentationTarget {
    pub fn new(texture: wgpu::Texture) -> Self {
        Self {
            texture,
            state: Rc::new(RefCell::new(TargetState::default())),
        }
    }

    pub fn texture(&self) -> &wgpu::Texture {
        &self.texture
    }

    /// Replace the texture and require a full presentation, even at the same size.
    pub fn set_texture(&mut self, texture: wgpu::Texture) {
        self.texture = texture;
        self.invalidate();
    }

    /// Require a full presentation after another producer changes this texture.
    pub fn invalidate(&self) {
        let mut state = self.state.borrow_mut();
        state.invalidation += 1;
        state.stamp = None;
    }
}

#[derive(Default)]
struct TargetState {
    invalidation: u64,
    sequence: u64,
    committed_sequence: u64,
    stamp: Option<Stamp>,
}

struct Stamp {
    source: Rc<()>,
    revision: u64,
}

/// Pixel work encoded for one presentation, excluding terminal rendering.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PresentationDamageStats {
    pub regions: u32,
    pub pixels: u64,
    pub full: bool,
}

/// A pending baseline update. Dropping it leaves the target baseline unchanged.
#[must_use = "commit only after submitting the presentation commands"]
pub struct PresentationReceipt {
    state: Rc<RefCell<TargetState>>,
    invalidation: u64,
    sequence: u64,
    stamp: Stamp,
    stats: PresentationDamageStats,
}

impl PresentationReceipt {
    pub fn stats(&self) -> PresentationDamageStats {
        self.stats
    }

    /// Commit immediately after submitting these commands on the renderer's queue.
    ///
    /// Commands must follow the same submission order as terminal updates. Do not
    /// commit abandoned encodes. Older receipts cannot replace a newer baseline,
    /// and receipts from before target replacement or invalidation have no effect.
    pub fn commit(self) {
        let mut state = self.state.borrow_mut();
        if state.invalidation == self.invalidation && self.sequence > state.committed_sequence {
            state.committed_sequence = self.sequence;
            state.stamp = Some(self.stamp);
        }
    }
}

#[derive(Default)]
pub(super) struct DamageState {
    identity: Rc<()>,
    revision: u64,
    full_revision: u64,
    rows: Vec<u64>,
    width: u32,
    height: u32,
    padding: u32,
    cell_height: u32,
}

impl DamageState {
    pub(super) fn record(
        &mut self,
        width: u32,
        height: u32,
        padding: u32,
        cell_height: u32,
        dirty: &[usize],
        full: bool,
    ) {
        self.revision += 1;
        let row_count = ((height - padding * 2) / cell_height) as usize;
        let full = full
            || self.width != width
            || self.height != height
            || self.padding != padding
            || self.cell_height != cell_height;
        self.width = width;
        self.height = height;
        self.padding = padding;
        self.cell_height = cell_height;
        self.rows.resize(row_count, 0);
        if full {
            self.full_revision = self.revision;
            self.rows.fill(self.revision);
        } else {
            for &row in dirty {
                self.rows[row] = self.revision;
            }
        }
    }

    fn regions(&self, since: Option<u64>, width: u32, height: u32) -> DamageRegions<'_> {
        let full = since.is_none_or(|revision| revision < self.full_revision);
        DamageRegions {
            damage: self,
            since: since.unwrap_or(0),
            next_row: 0,
            full: full.then_some(DamageRect {
                x: 0,
                y: 0,
                width,
                height,
            }),
            rows_done: full || since == Some(self.revision),
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct DamageRect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

#[derive(Clone)]
struct DamageRegions<'a> {
    damage: &'a DamageState,
    since: u64,
    next_row: usize,
    full: Option<DamageRect>,
    rows_done: bool,
}

impl Iterator for DamageRegions<'_> {
    type Item = DamageRect;

    fn next(&mut self) -> Option<Self::Item> {
        if let Some(full) = self.full.take() {
            return Some(full);
        }
        if self.rows_done {
            return None;
        }
        let rows = &self.damage.rows;
        while self.next_row < rows.len() && rows[self.next_row] <= self.since {
            self.next_row += 1;
        }
        if self.next_row == rows.len() {
            self.rows_done = true;
            return None;
        }
        let start = self.next_row;
        while self.next_row < rows.len() && rows[self.next_row] > self.since {
            self.next_row += 1;
        }
        Some(DamageRect {
            x: self.damage.padding,
            y: self.damage.padding + start as u32 * self.damage.cell_height,
            width: self.damage.width - self.damage.padding * 2,
            height: (self.next_row - start) as u32 * self.damage.cell_height,
        })
    }
}

impl GpuRenderer {
    /// Changes whenever an update draws into the output texture. A host can skip
    /// presentation while this value stays the same.
    pub fn output_revision(&self) -> u64 {
        self.presentation_damage.revision
    }

    /// Encode only changed rows into a persistent RGBA/BGRA Unorm or sRGB target.
    ///
    /// First use, source replacement, resize and full invalidation copy every
    /// pixel, including padding. RGBA targets with COPY_DST use GPU copies;
    /// other targets require RENDER_ATTACHMENT and use scissored draws.
    ///
    /// Commit the returned receipt immediately after queue submission. Dropping
    /// it preserves pending damage. If terminal commands are abandoned too, call
    /// `GpuRenderer::invalidate` before the next update, as with `encode`.
    pub fn encode_present_damage(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        target: &PresentationTarget,
    ) -> Result<PresentationReceipt> {
        let mut state = target.state.borrow_mut();
        let since = state
            .stamp
            .as_ref()
            .filter(|stamp| Rc::ptr_eq(&stamp.source, &self.presentation_damage.identity))
            .map(|stamp| stamp.revision);
        let regions =
            self.presentation_damage
                .regions(since, self.texture.width(), self.texture.height());
        let mut stats = PresentationDamageStats {
            full: regions.full.is_some(),
            ..Default::default()
        };
        for region in regions.clone() {
            stats.regions += 1;
            stats.pixels += u64::from(region.width) * u64::from(region.height);
        }
        self.encode_present_regions(encoder, &target.texture, regions)?;
        state.sequence += 1;
        Ok(PresentationReceipt {
            state: target.state.clone(),
            invalidation: state.invalidation,
            sequence: state.sequence,
            stamp: Stamp {
                source: self.presentation_damage.identity.clone(),
                revision: self.presentation_damage.revision,
            },
            stats,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{native_device, target};
    use super::*;
    use crate::{Session, SessionOptions};

    fn present(
        renderer: &GpuRenderer,
        target: &PresentationTarget,
    ) -> Result<PresentationDamageStats> {
        let mut encoder = renderer.device.create_command_encoder(&Default::default());
        let receipt = renderer.encode_present_damage(&mut encoder, target)?;
        let stats = receipt.stats();
        renderer.queue.submit([encoder.finish()]);
        receipt.commit();
        Ok(stats)
    }

    fn assert_pixels(renderer: &GpuRenderer, target: &PresentationTarget) -> Result<()> {
        let mut readback = Readback::new(
            &renderer.device,
            renderer.texture.width(),
            renderer.texture.height(),
        )?;
        let expected = readback.read(&renderer.device, &renderer.queue, &renderer.texture)?;
        let actual = readback.read(&renderer.device, &renderer.queue, target.texture())?;
        assert!(
            actual
                .iter()
                .zip(&expected)
                .all(|(a, b)| a.abs_diff(*b) <= 1),
            "damage presentation differs from the retained terminal texture",
        );
        Ok(())
    }

    #[test]
    fn hardware_damage_copies_and_scissors_preserve_pixels_and_pending_updates() -> Result<()> {
        let (device, queue) = native_device()?;
        let resources = GpuResources::new(&device, &queue);
        let options = RenderOptions {
            cell_width: 8,
            cell_height: 16,
            padding: 3,
            show_cursor: false,
            ..Default::default()
        };
        for format in [
            wgpu::TextureFormat::Rgba8UnormSrgb,
            FORMAT,
            wgpu::TextureFormat::Bgra8Unorm,
            wgpu::TextureFormat::Bgra8UnormSrgb,
        ] {
            let usage = wgpu::TextureUsages::COPY_SRC
                | if format.remove_srgb_suffix() == FORMAT {
                    wgpu::TextureUsages::COPY_DST
                } else {
                    wgpu::TextureUsages::RENDER_ATTACHMENT
                };
            let mut session = Session::replay(SessionOptions {
                columns: 8,
                rows: 4,
                cell_width: 8,
                cell_height: 16,
                shell_integration: false,
                ..Default::default()
            })?;
            session.feed(b"\x1b[?25l\x1b[2J")?;
            let mut renderer = resources.renderer(options.clone())?;
            renderer.render(&mut session)?;
            let (width, height) = options.dimensions(8, 4)?;
            let mut output = PresentationTarget::new(target(&device, width, height, format, usage));
            assert_eq!(
                present(&renderer, &output)?,
                PresentationDamageStats {
                    regions: 1,
                    pixels: u64::from(width) * u64::from(height),
                    full: true,
                }
            );
            assert_pixels(&renderer, &output)?;
            renderer.render(&mut session)?;
            assert_eq!(
                present(&renderer, &output)?,
                PresentationDamageStats::default()
            );

            // Damage accumulates across updates until this target is presented.
            session.feed(b"\x1b[1;1H\x1b[41m\x1b[2K")?;
            renderer.render(&mut session)?;
            session.feed(b"\x1b[2;1H\x1b[42m\x1b[2K")?;
            renderer.render(&mut session)?;
            assert_eq!(
                present(&renderer, &output)?,
                PresentationDamageStats {
                    regions: 1,
                    pixels: 8 * 8 * 16 * 2,
                    full: false,
                }
            );
            assert_pixels(&renderer, &output)?;

            session.feed(b"\x1b[4;1H\x1b[44m\x1b[2K")?;
            renderer.render(&mut session)?;
            let mut abandoned = device.create_command_encoder(&Default::default());
            let receipt = renderer.encode_present_damage(&mut abandoned, &output)?;
            let pending = receipt.stats();
            assert!(!pending.full);
            assert!(pending.pixels > 0 && pending.pixels < u64::from(width) * u64::from(height));
            drop(receipt);
            drop(abandoned);
            assert_eq!(present(&renderer, &output)?, pending);
            assert_pixels(&renderer, &output)?;

            // Delayed receipt commits cannot move an established baseline back.
            session.feed(b"\x1b[1;1H\x1b[45m\x1b[2K")?;
            renderer.render(&mut session)?;
            let mut encoder = device.create_command_encoder(&Default::default());
            let older = renderer.encode_present_damage(&mut encoder, &output)?;
            queue.submit([encoder.finish()]);
            session.feed(b"\x1b[3;1H\x1b[46m\x1b[2K")?;
            renderer.render(&mut session)?;
            present(&renderer, &output)?;
            older.commit();
            assert_eq!(
                present(&renderer, &output)?,
                PresentationDamageStats::default()
            );
            assert_pixels(&renderer, &output)?;

            // Target invalidation rejects a previously encoded receipt.
            output.invalidate();
            let mut encoder = device.create_command_encoder(&Default::default());
            let stale = renderer.encode_present_damage(&mut encoder, &output)?;
            queue.submit([encoder.finish()]);
            output.invalidate();
            stale.commit();
            assert!(present(&renderer, &output)?.full);

            // Abandoning terminal commands requires source invalidation too.
            session.feed(b"\x1b[2;1H\x1b[43m\x1b[2K")?;
            let mut abandoned = device.create_command_encoder(&Default::default());
            renderer.encode(&mut session, &mut abandoned)?;
            let receipt = renderer.encode_present_damage(&mut abandoned, &output)?;
            drop(receipt);
            drop(abandoned);
            renderer.invalidate();
            renderer.render(&mut session)?;
            assert!(present(&renderer, &output)?.full);
            assert_pixels(&renderer, &output)?;

            // Replacing either texture must not reuse the previous baseline.
            output.set_texture(target(&device, width, height, format, usage));
            assert!(present(&renderer, &output)?.full);
            assert_pixels(&renderer, &output)?;
            renderer.set_target(target(&device, width, height, FORMAT, TARGET_USAGE))?;
            renderer.render(&mut session)?;
            assert!(present(&renderer, &output)?.full);
            assert_pixels(&renderer, &output)?;

            // Separate renderers can share a native texture but not a damage epoch.
            let mut another = resources.renderer(options.clone())?;
            another.set_target(renderer.native_texture().clone())?;
            another.render(&mut session)?;
            assert!(present(&another, &output)?.full);
            assert!(present(&renderer, &output)?.full);
            assert_pixels(&renderer, &output)?;

            renderer.use_internal_target()?;
            session.resize(10, 3, 8, 16)?;
            renderer.render(&mut session)?;
            let mut encoder = device.create_command_encoder(&Default::default());
            assert!(
                renderer
                    .encode_present_damage(&mut encoder, &output)
                    .is_err()
            );
            let (width, height) = options.dimensions(10, 3)?;
            output.set_texture(target(&device, width, height, format, usage));
            assert!(present(&renderer, &output)?.full);
            assert_pixels(&renderer, &output)?;
        }
        Ok(())
    }
}
