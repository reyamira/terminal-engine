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
