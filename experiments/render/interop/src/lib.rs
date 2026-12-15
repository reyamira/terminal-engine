//! Linux Vulkan DMA-BUF transport for WGPU 30.
//!
//! Export storage is separate from allocator-managed WGPU textures. See
//! [`native::ExportPool`] for the ownership and queue serialization contract.
#![cfg(target_os = "linux")]

pub mod native;
pub mod sync_file;
pub mod vulkan;

pub type Result<T, E = Box<dyn std::error::Error + Send + Sync>> = std::result::Result<T, E>;
