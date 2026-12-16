//! Optional consumers of terminal content and events.
#[cfg(feature = "accessibility")]
pub mod accessibility;
#[cfg(feature = "recognition")]
pub mod recognition;
#[cfg(feature = "recording")]
pub mod recording;
