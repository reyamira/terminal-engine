//! Browser terminals, backed by the pinned Ghostty VT library.
//!
//! The default build is small: live terminals, replay and packed frames. The
//! `webgpu` build runs live terminals on the native engine session, and adds its
//! WGPU renderer. Both expose the same `LiveTerminal`.
mod browser_key;
#[cfg(feature = "webgpu")]
mod gpu;
#[cfg(not(feature = "webgpu"))]
mod images;
#[cfg(not(feature = "webgpu"))]
mod input;
mod live;
mod packed;
#[cfg(not(feature = "webgpu"))]
mod recording;
#[cfg(not(feature = "webgpu"))]
mod replay;
mod state;
#[cfg_attr(feature = "webgpu", path = "session.rs")]
mod terminal;
