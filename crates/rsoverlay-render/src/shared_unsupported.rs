//! Linux counterpart of the zero-copy desktop mirror (`shared.rs`, which
//! opens a D3D11 NT handle on the DX12 device). There is no shared handle
//! to open here: `open` always fails. Desktop capture on Linux (PipeWire
//! frames in shared memory) goes through [`SharedMirror::new_uploaded`]
//! and [`SharedMirror::upload`] instead: an ordinary texture the capture
//! thread's newest frame is copied into.

use anyhow::{bail, Result};
use std::ffi::c_void;

/// The DXGI adapter LUID the device is on: no such thing on Linux.
pub fn wgpu_adapter_luid(_gpu: &crate::GpuCtx) -> Option<(u32, i32)> {
    None
}

pub struct SharedMirror {
    pub texture: wgpu::Texture,
    pub view: wgpu::TextureView,
    /// The same texture as plain (non-sRGB) BGRA for drawing into: the
    /// GPU capture path writes frame bytes through it untouched, like
    /// [`Self::upload`] does.
    pub raw_view: wgpu::TextureView,
    pub width: u32,
    pub height: u32,
}

impl SharedMirror {
    /// # Safety
    /// Never succeeds here, so there is nothing to uphold.
    pub unsafe fn open(_gpu: &crate::GpuCtx, _handle: *mut c_void, _width: u32, _height: u32) -> Result<Self> {
        bail!("Desktop and window capture isn't available on Linux yet")
    }

    /// A texture of `width` x `height` the app fills with
    /// [`Self::upload`] (same format as the shared one on Windows).
    pub fn new_uploaded(gpu: &crate::GpuCtx, width: u32, height: u32) -> Self {
        let texture = gpu.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("capture-upload"),
            size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Bgra8UnormSrgb,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::COPY_SRC | wgpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[wgpu::TextureFormat::Bgra8Unorm],
        });
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        let raw_view = texture.create_view(&wgpu::TextureViewDescriptor { format: Some(wgpu::TextureFormat::Bgra8Unorm), ..Default::default() });
        Self { texture, view, raw_view, width, height }
    }

    /// Copy a tightly packed BGRA frame of `frame_w` x `frame_h` into the top-left of
    /// the texture; what doesn't fit is dropped.
    pub fn upload(&self, gpu: &crate::GpuCtx, bgra: &[u8], frame_w: u32, frame_h: u32) {
        let (w, h) = (frame_w.min(self.width), frame_h.min(self.height));
        if w == 0 || h == 0 || bgra.len() < (frame_w as usize * 4) * frame_h as usize {
            return;
        }
        gpu.queue.write_texture(
            wgpu::ImageCopyTexture { texture: &self.texture, mip_level: 0, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
            bgra,
            wgpu::ImageDataLayout { offset: 0, bytes_per_row: Some(frame_w * 4), rows_per_image: Some(frame_h) },
            wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
        );
    }

    pub fn acquire_read(&self, _timeout_ms: u32) -> Result<ReadLease<'_>> {
        Ok(ReadLease(self))
    }
}

pub struct ReadLease<'a>(#[allow(dead_code)] &'a SharedMirror);
