use crate::{
    Error, ErrorKind, Frame, FrameDelta, FrameDeltaCursor, FrameIdentity, ImageResource, Result,
    Session, View,
};

/// A live native observer, or a captured frame without native image storage.
pub enum Source<'a> {
    Session(&'a mut Session),
    View(&'a mut View),
    Frame(&'a Frame),
}

impl Source<'_> {
    pub(crate) fn cursor_activity(&self) -> u64 {
        match self {
            Self::Session(session) => session.gpu_activity,
            Self::View(view) => view.cursor_activity(),
            Self::Frame(frame) => frame.revision,
        }
    }

    pub fn frame(&mut self) -> Result<&Frame> {
        match self {
            Self::Session(session) => session.frame(),
            Self::View(view) => view.frame(),
            Self::Frame(frame) => Ok(frame),
        }
    }

    pub fn with_image<T>(
        &mut self,
        id: u32,
        read: impl FnOnce(ImageResource<'_>) -> T,
    ) -> Result<T> {
        match self {
            Self::Session(session) => session.with_image(id, read),
            Self::View(view) => view.with_image(id, read),
            Self::Frame(_) => Err(Error::new(
                ErrorKind::Unsupported,
                "captured frames have no image resources; render a session or view",
            )),
        }
    }

    pub fn identity(&self) -> Option<FrameIdentity> {
        match self {
            Self::Session(session) => Some(FrameIdentity::Session { id: session.id() }),
            Self::View(view) => Some(FrameIdentity::View {
                id: view.id(),
                source: view.source_id(),
            }),
            Self::Frame(_) => None,
        }
    }

    pub(crate) fn with_search<T>(
        &mut self,
        read: impl FnOnce(
            &libghostty_vt::Terminal<'_, '_>,
            &mut libghostty_vt::search::Search<'_>,
            &mut libghostty_vt::search::MatchBuffer,
        ) -> Result<T>,
    ) -> Result<Option<T>> {
        match self {
            Self::Session(session) => session.with_render_search(read).map(Some),
            Self::View(view) => view.with_render_search(read).map(Some),
            Self::Frame(_) => Ok(None),
        }
    }

    pub(crate) fn synchronized_output(&mut self) -> Result<super::sync::SyncMetadata> {
        match self {
            Self::Session(session) => session.render_sync_metadata(),
            Self::View(view) => view.render_sync_metadata(),
            Self::Frame(frame) => Ok(super::sync::SyncMetadata::detached(
                frame.synchronized_output,
            )),
        }
    }

    pub(crate) fn release_synchronized_output(&mut self) -> Result<()> {
        match self {
            Self::Session(session) => session.release_render_sync(),
            Self::View(view) => view.release_render_sync(),
            Self::Frame(_) => Ok(()),
        }
    }

    pub(super) fn delta(
        &mut self,
        cursor: &mut FrameDeltaCursor,
    ) -> Result<Option<FrameDelta<'_>>> {
        match self {
            Self::Session(session) => session.frame_delta(cursor).map(Some),
            Self::View(view) => view.frame_delta(cursor).map(Some),
            Self::Frame(_) => {
                cursor.reset();
                Ok(None)
            }
        }
    }
}

impl<'a> From<&'a mut Session> for Source<'a> {
    fn from(value: &'a mut Session) -> Self {
        Self::Session(value)
    }
}
impl<'a> From<&'a mut View> for Source<'a> {
    fn from(value: &'a mut View) -> Self {
        Self::View(value)
    }
}
impl<'a> From<&'a Frame> for Source<'a> {
    fn from(value: &'a Frame) -> Self {
        Self::Frame(value)
    }
}
