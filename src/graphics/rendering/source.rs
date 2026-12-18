use super::RgbaImage;
use crate::{Result, Session, View, headless};

/// Borrow a session or an independent view for one render. Both also convert
/// directly from `&mut Session` and `&mut View` in the rendering methods.
pub enum RenderSource<'a> {
    Session(&'a mut Session),
    View(&'a mut View),
}

impl<'a> From<&'a mut Session> for RenderSource<'a> {
    fn from(session: &'a mut Session) -> Self {
        Self::Session(session)
    }
}

impl<'a> From<&'a mut View> for RenderSource<'a> {
    fn from(view: &'a mut View) -> Self {
        Self::View(view)
    }
}

impl RenderSource<'_> {
    pub(super) fn render_cpu(&mut self, target: &mut headless::Target) -> Result<RgbaImage> {
        match self {
            Self::Session(session) => target.render_session(session)?,
            Self::View(view) => target.render_view(view)?,
        };
        Ok(RgbaImage::from_cpu(target.snapshot()))
    }

    #[cfg(feature = "render-gpu")]
    pub(super) fn portable(&mut self) -> crate::wgpu_renderer::Source<'_> {
        match self {
            Self::Session(session) => crate::wgpu_renderer::Source::Session(session),
            Self::View(view) => crate::wgpu_renderer::Source::View(view),
        }
    }

    #[cfg(feature = "native-offscreen")]
    pub(super) fn id(&self) -> crate::SessionId {
        match self {
            Self::Session(session) => session.id(),
            Self::View(view) => view.id(),
        }
    }

    #[cfg(feature = "native-offscreen")]
    pub(super) fn render_gpu<'g>(
        &mut self,
        gpu: &'g mut crate::NativeGpuRenderer,
    ) -> Result<Option<crate::GpuFrame<'g>>> {
        match self {
            Self::Session(session) => session.render_gpu(gpu),
            Self::View(view) => view.render_gpu(gpu),
        }
    }
}
