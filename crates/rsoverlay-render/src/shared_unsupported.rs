//! Linux stand-in for the zero-copy desktop mirror (`shared.rs`, which
//! opens a D3D11 NT handle on the DX12 device). Capture isn't available
//! on Linux yet, so nothing ever opens one: `open` always fails.

use anyhow::{bail, Result};
use std::ffi::c_void;

/// The DXGI adapter LUID the device is on: no such thing on Linux.
pub fn wgpu_adapter_luid(_gpu: &crate::GpuCtx) -> Option<(u32, i32)> {
    None
}

pub struct SharedMirror {
    pub texture: wgpu::Texture,
    pub view: wgpu::TextureView,
    pub width: u32,
    pub height: u32,
}

impl SharedMirror {
    /// # Safety
    /// Never succeeds here, so there is nothing to uphold.
    pub unsafe fn open(_gpu: &crate::GpuCtx, _handle: *mut c_void, _width: u32, _height: u32) -> Result<Self> {
        bail!("Desktop and window capture isn't available on Linux yet")
    }

    pub fn acquire_read(&self, _timeout_ms: u32) -> Result<ReadLease<'_>> {
        Ok(ReadLease(self))
    }
}

pub struct ReadLease<'a>(#[allow(dead_code)] &'a SharedMirror);
