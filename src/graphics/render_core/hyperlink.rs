//! Opt-in native OSC 8 hover decoration, local to one retained renderer.

use super::{RenderOptions, Source, SourceIdentity};
use crate::Result;
use libghostty_vt::{
    Terminal,
    point::{Coordinate, Point},
    screen::CellWide,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Range {
    columns: u32,
    start: u64,
    end: u64,
}

#[derive(Default)]
pub(crate) struct HyperlinkHover {
    point: Option<(u32, u32)>,
    checked: Option<(SourceIdentity, u64, Option<(u32, u32)>)>,
    range: Option<Range>,
    uri: Vec<u8>,
    scratch: Vec<u8>,
}

impl HyperlinkHover {
    pub(crate) fn set(&mut self, point: Option<(u32, u32)>) -> bool {
        if self.point == point {
            return false;
        }
        self.point = point;
        true
    }

    pub(crate) fn update(
        &mut self,
        source: &mut Source<'_>,
        dirty: &mut [bool],
        options: &RenderOptions,
        budget: &mut usize,
    ) -> Result<()> {
        let identity = source.cache_identity();
        let frame = source.frame()?;
        let (columns, rows, revision) = (frame.columns, frame.rows, frame.revision);
        let key = identity.map(|identity| (identity, revision, self.point));
        if key.is_none() || self.checked != key {
            let previous = self.range;
            let point = self.point.filter(|&(x, y)| x < columns && y < rows);
            let range = if let Some((column, row)) = point {
                source
                    .with_search(|terminal, _, _| {
                        self.resolve(terminal, column, row, columns, rows, options, *budget)
                    })?
                    .flatten()
            } else {
                None
            };
            self.range = range;
            self.checked = key;
            if previous != range {
                for range in previous.into_iter().chain(range) {
                    let first = (range.start / u64::from(range.columns)) as usize;
                    let end = (range.end / u64::from(range.columns) + 1) as usize;
                    let end = end.min(dirty.len());
                    if let Some(rows) = dirty.get_mut(first..end) {
                        rows.fill(true);
                    }
                }
            }
        }
        let bytes = self.uri.len().saturating_add(self.scratch.len());
        options.check_bytes(*budget, bytes)?;
        *budget += bytes;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn resolve(
        &mut self,
        terminal: &Terminal<'_, '_>,
        column: u32,
        row: u32,
        columns: u32,
        rows: u32,
        options: &RenderOptions,
        budget: usize,
    ) -> Result<Option<Range>> {
        let at = |offset: u64| {
            terminal.grid_ref(Point::Viewport(Coordinate {
                x: (offset % u64::from(columns)) as u16,
                y: (offset / u64::from(columns)) as u32,
            }))
        };
        let mut offset = u64::from(row) * u64::from(columns) + u64::from(column);
        if column != 0 && at(offset)?.cell()?.wide()? == CellWide::SpacerTail {
            offset -= 1;
        }
        let grid = at(offset)?;
        let size = match grid.hyperlink_uri(&mut []) {
            Ok(size) => size,
            Err(libghostty_vt::Error::OutOfSpace { required }) => required,
            Err(error) => return Err(error.into()),
        };
        if size == 0 {
            return Ok(None);
        }
        options.check_bytes(budget, size.saturating_mul(2))?;
        self.uri.resize(size, 0);
        self.scratch.resize(size, 0);
        grid.hyperlink_uri(&mut self.uri)?;
        let same = |offset: u64, scratch: &mut [u8]| -> Result<bool> {
            match at(offset)?.hyperlink_uri(scratch) {
                Ok(size) => Ok(size == self.uri.len() && scratch == self.uri),
                Err(libghostty_vt::Error::OutOfSpace { .. }) => Ok(false),
                Err(error) => Err(error.into()),
            }
        };
        let mut start = offset;
        while start != 0 {
            if start % u64::from(columns) == 0 && !at(start - 1)?.row()?.is_wrapped()? {
                break;
            }
            if !same(start - 1, &mut self.scratch)? {
                break;
            }
            start -= 1;
        }
        let mut end = offset;
        let length = u64::from(columns) * u64::from(rows);
        while end + 1 < length {
            if (end + 1) % u64::from(columns) == 0 && !at(end)?.row()?.is_wrapped()? {
                break;
            }
            if !same(end + 1, &mut self.scratch)? {
                break;
            }
            end += 1;
        }
        Ok(Some(Range {
            columns,
            start,
            end,
        }))
    }

    pub(crate) fn contains(&self, column: u32, row: u32, span: u32) -> bool {
        self.range.is_some_and(|range| {
            let start = u64::from(row) * u64::from(range.columns) + u64::from(column);
            let end = start + u64::from(span.saturating_sub(1));
            start <= range.end && end >= range.start
        })
    }
}

macro_rules! hyperlink_controls {
    ($renderer:ty) => {
        impl $renderer {
            /// Underline the native OSC 8 link at a zero-based viewport cell.
            /// `None` disables hover painting, which is the default. Each target
            /// owns its hover point. Captured frames have no native link metadata.
            /// Returns whether the host must request a render. Holds defer paint
            /// until synchronized output releases. No link is opened.
            pub fn set_hyperlink_hover(&mut self, point: Option<(u32, u32)>) -> bool {
                self.scene.hyperlink.set(point)
            }
        }
    };
}

#[cfg(feature = "render-cpu")]
hyperlink_controls!(crate::headless::Target);
#[cfg(feature = "render-gpu")]
hyperlink_controls!(crate::wgpu_renderer::GpuRenderer);

#[cfg(all(test, feature = "render-cpu"))]
mod tests {
    use super::*;
    use crate::{Session, SessionOptions, headless};

    fn linked_session() -> Session {
        let mut session = Session::replay(SessionOptions {
            columns: 6,
            rows: 2,
            shell_integration: false,
            ..Default::default()
        })
        .unwrap();
        session
            .feed(b"\x1b[?25l\x1b]8;;https://one.test\x1b\\   \x1b]8;;\x1b\\\r\n\x1b]8;;https://two.test\x1b\\   \x1b]8;;\x1b\\")
            .unwrap();
        session
    }

    #[test]
    fn hyperlink_hover_cpu_defers_paint_during_sync_and_restores_retained_pixels() {
        let mut session = linked_session();
        let mut view = session.view().unwrap();
        let renderer = headless::Renderer::new(RenderOptions {
            show_cursor: false,
            ..Default::default()
        })
        .unwrap();
        let mut target = renderer.target();
        let baseline = target.render_session(&mut session).unwrap().rgba().to_vec();
        session.feed(b"\x1b[?2026h").unwrap();
        assert!(target.set_hyperlink_hover(Some((1, 0))));
        assert!(!target.set_hyperlink_hover(Some((1, 0))));
        assert_eq!(
            target.render_session(&mut session).unwrap().rgba(),
            baseline
        );
        session.feed(b"\x1b[?2026l").unwrap();
        let hovered = target.render_session(&mut session).unwrap().rgba().to_vec();
        assert_ne!(hovered, baseline);
        let mut fresh = renderer.target();
        fresh.set_hyperlink_hover(Some((1, 0)));
        assert_eq!(fresh.render_session(&mut session).unwrap().rgba(), hovered);
        let mut independent = renderer.target();
        assert_eq!(independent.render_view(&mut view).unwrap().rgba(), baseline);
        for point in [Some((1, 1)), Some((u32::MAX, u32::MAX)), None] {
            target.set_hyperlink_hover(point);
            fresh.set_hyperlink_hover(point);
            fresh.invalidate();
            assert_eq!(
                target.render_session(&mut session).unwrap().rgba(),
                fresh.render_session(&mut session).unwrap().rgba()
            );
        }
        assert_eq!(target.screenshot().unwrap().rgba(), baseline);
    }

    #[cfg(feature = "render-gpu")]
    #[test]
    fn hyperlink_hover_gpu_retained_matches_full_and_cpu_paint() -> Result<()> {
        use crate::wgpu_renderer::{GpuResources, Readback};
        let (device, queue) = crate::wgpu_renderer::tests::native_device()?;
        let resources = GpuResources::new(&device, &queue);
        let options = RenderOptions {
            show_cursor: false,
            ..Default::default()
        };
        let mut session = linked_session();
        let mut view = session.view()?;
        let mut retained = resources.renderer(options.clone())?;
        let mut full = resources.renderer(options.clone())?;
        let cpu = headless::Renderer::new(options.clone())?;
        let mut cpu = cpu.target();
        let (width, height) = options.dimensions(6, 2)?;
        let mut readback = Readback::new(&device, width, height)?;
        retained.render(&mut view)?;
        let baseline = readback.read(&device, &queue, retained.native_texture())?;
        for point in [Some((1, 0)), Some((1, 1)), None] {
            retained.set_hyperlink_hover(point);
            full.set_hyperlink_hover(point);
            cpu.set_hyperlink_hover(point);
            retained.render(&mut view)?;
            let pixels = readback.read(&device, &queue, retained.native_texture())?;
            if point.is_some() {
                assert_ne!(pixels, baseline);
            } else {
                assert_eq!(pixels, baseline);
            }
            full.invalidate();
            full.render(&mut view)?;
            assert_eq!(
                pixels,
                readback.read(&device, &queue, full.native_texture())?
            );
            assert_eq!(pixels, cpu.render_view(&mut view)?.rgba());
        }
        session.feed(b"\x1b[?2026h")?;
        retained.set_hyperlink_hover(Some((1, 0)));
        retained.render(&mut view)?;
        assert_eq!(
            readback.read(&device, &queue, retained.native_texture())?,
            baseline
        );
        session.feed(b"\x1b[?2026l")?;
        retained.render(&mut view)?;
        assert_ne!(
            readback.read(&device, &queue, retained.native_texture())?,
            baseline
        );
        Ok(())
    }
}
