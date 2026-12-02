//! Zero-copy capture on Linux: DMA-BUF frames from PipeWire imported into
//! the Vulkan device and drawn into the mirror's texture on the GPU.
//!
//! `gpu_vulkan::open` enables VK_KHR_external_memory_fd,
//! VK_EXT_external_memory_dma_buf and VK_EXT_image_drm_format_modifier
//! when the driver has them (and records that in [`ENABLED`]). From that:
//!
//! 1. [`caps`] asks the driver, per pixel layout, which DRM format
//!    modifiers it can sample and import; the capture offers the
//!    compositor exactly those (`rsoverlay_capture::dmabuf` decides what
//!    is worth offering).
//! 2. Each frame the compositor sends as a DMA-BUF is imported as a
//!    `VkImage` (explicit modifier, offset and stride), wrapped for wgpu,
//!    and drawn 1:1 into the mirror texture by a one-triangle pass. The
//!    image is dropped after the draw: wgpu keeps it alive until the GPU
//!    is done with it, then the guard frees the image and memory. A fresh
//!    import per frame also means a fresh layout transition, which is what
//!    makes the driver re-read memory another process just wrote.
//! 3. Waiting for the compositor to finish drawing the frame (implicit
//!    sync) is the capture thread's job: it polls the DMA-BUF before
//!    handing it over.
//!
//! Needs a driver and a compositor that do DMA-BUF; nothing here has run
//! without them. Any failure comes back as an error, and a run of them
//! makes the mirror switch the stream to shared memory.

use anyhow::{anyhow, bail, Context, Result};
use ash::vk;
use rsoverlay_capture::dmabuf::{self, DmaCaps, ModifierProps};
use rsoverlay_capture::frames::{DmaFrame, PixelFormat};
use rsoverlay_render::GpuCtx;
use std::ffi::CStr;
use std::os::fd::{AsRawFd, FromRawFd, IntoRawFd, OwnedFd};
use std::sync::atomic::{AtomicBool, Ordering};
use wgpu_hal::api::Vulkan;

/// Set by `gpu_vulkan::open` when the device was created with the DMA-BUF
/// import extensions.
pub static ENABLED: AtomicBool = AtomicBool::new(false);

/// What the open device can import, or `None` when it wasn't opened with
/// the extensions (or has nothing importable).
pub fn caps(gpu: &GpuCtx) -> Option<DmaCaps> {
    if !ENABLED.load(Ordering::Acquire) {
        return None;
    }
    // SAFETY: reads handles from the hal device; nothing is destroyed.
    let found = unsafe {
        gpu.device.as_hal::<Vulkan, _, _>(|d| d.map(|d| (d.shared_instance().raw_instance().clone(), d.raw_physical_device())))
    }
    .flatten()?;
    // SAFETY: a live instance and a physical device of it.
    let caps = unsafe { query_caps(&found.0, found.1) };
    tracing::info!("DMA-BUF import: {}", if caps.is_empty() { "no importable format".to_string() } else { caps.describe().replace('\n', "; ") });
    (!caps.is_empty()).then_some(caps)
}

/// Per pixel layout, the modifiers the driver can sample and import.
///
/// # Safety
/// `phd` belongs to `inst`.
pub unsafe fn query_caps(inst: &ash::Instance, phd: vk::PhysicalDevice) -> DmaCaps {
    let mut by_vk: Vec<(i32, Vec<u64>)> = Vec::new();
    let mut formats = Vec::new();
    for f in dmabuf::FORMATS {
        let raw = dmabuf::vk_format_raw(f);
        // BGRx and BGRA are the same Vulkan format; ask once.
        let mods = match by_vk.iter().find(|(r, _)| *r == raw) {
            Some((_, m)) => m.clone(),
            None => {
                let m = dmabuf::select_modifiers(&modifier_props(inst, phd, vk::Format::from_raw(raw)));
                by_vk.push((raw, m.clone()));
                m
            }
        };
        formats.push((f, mods));
    }
    DmaCaps::new(formats)
}

unsafe fn modifier_props(inst: &ash::Instance, phd: vk::PhysicalDevice, format: vk::Format) -> Vec<ModifierProps> {
    // Two calls: how many modifiers, then their properties.
    let mut list = vk::DrmFormatModifierPropertiesListEXT::default();
    let mut p2 = vk::FormatProperties2::builder().push_next(&mut list);
    inst.get_physical_device_format_properties2(phd, format, &mut p2);
    let n = list.drm_format_modifier_count as usize;
    if n == 0 {
        return Vec::new();
    }
    let mut mods = vec![vk::DrmFormatModifierPropertiesEXT::default(); n];
    let mut list = vk::DrmFormatModifierPropertiesListEXT { drm_format_modifier_count: n as u32, p_drm_format_modifier_properties: mods.as_mut_ptr(), ..Default::default() };
    let mut p2 = vk::FormatProperties2::builder().push_next(&mut list);
    inst.get_physical_device_format_properties2(phd, format, &mut p2);
    let got = (list.drm_format_modifier_count as usize).min(n);
    mods[..got]
        .iter()
        .map(|m| {
            let sampled = m.drm_format_modifier_tiling_features.contains(vk::FormatFeatureFlags::SAMPLED_IMAGE);
            ModifierProps {
                modifier: m.drm_format_modifier,
                planes: m.drm_format_modifier_plane_count,
                sampled,
                importable: sampled && importable(inst, phd, format, m.drm_format_modifier),
            }
        })
        .collect()
}

/// Can a 2D sampled image of this modifier be imported from a DMA-BUF?
unsafe fn importable(inst: &ash::Instance, phd: vk::PhysicalDevice, format: vk::Format, modifier: u64) -> bool {
    let mut ext = vk::PhysicalDeviceExternalImageFormatInfo::builder().handle_type(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT);
    let mut mod_info = vk::PhysicalDeviceImageDrmFormatModifierInfoEXT::builder().drm_format_modifier(modifier).sharing_mode(vk::SharingMode::EXCLUSIVE);
    let info = vk::PhysicalDeviceImageFormatInfo2::builder()
        .format(format)
        .ty(vk::ImageType::TYPE_2D)
        .tiling(vk::ImageTiling::DRM_FORMAT_MODIFIER_EXT)
        .usage(vk::ImageUsageFlags::SAMPLED)
        .push_next(&mut ext)
        .push_next(&mut mod_info);
    let mut ext_out = vk::ExternalImageFormatProperties::default();
    let mut out = vk::ImageFormatProperties2::builder().push_next(&mut ext_out);
    if inst.get_physical_device_image_format_properties2(phd, &info, &mut out).is_err() {
        return false;
    }
    ext_out.external_memory_properties.external_memory_features.contains(vk::ExternalMemoryFeatureFlags::IMPORTABLE)
}

/// Frees an imported image and its memory when wgpu is done with it.
struct ImportGuard {
    device: ash::Device,
    image: vk::Image,
    memory: vk::DeviceMemory,
}

impl Drop for ImportGuard {
    fn drop(&mut self) {
        // SAFETY: wgpu drops its texture (and so this guard) only after
        // the GPU work using it, and before the device.
        unsafe {
            self.device.destroy_image(self.image, None);
            self.device.free_memory(self.memory, None);
        }
    }
}

fn wgpu_format(f: PixelFormat) -> wgpu::TextureFormat {
    match dmabuf::vk_format_raw(f) {
        44 => wgpu::TextureFormat::Bgra8Unorm,
        _ => wgpu::TextureFormat::Rgba8Unorm,
    }
}

/// Import `frame`'s buffer as an image of `device`.
///
/// # Safety
/// `d` is the live Vulkan device wgpu runs on, opened with the DMA-BUF
/// extensions.
unsafe fn import_raw(d: &wgpu_hal::vulkan::Device, frame: &DmaFrame, fd: OwnedFd) -> Result<ImportGuard> {
    let dev = d.raw_device();
    let inst = d.shared_instance().raw_instance();
    let phd = d.raw_physical_device();
    let format = vk::Format::from_raw(dmabuf::vk_format_raw(frame.format));

    let layouts = [vk::SubresourceLayout { offset: u64::from(frame.offset), size: 0, row_pitch: u64::from(frame.stride), array_pitch: 0, depth_pitch: 0 }];
    let mut explicit = vk::ImageDrmFormatModifierExplicitCreateInfoEXT::builder().drm_format_modifier(frame.modifier).plane_layouts(&layouts);
    let mut external = vk::ExternalMemoryImageCreateInfo::builder().handle_types(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT);
    let info = vk::ImageCreateInfo::builder()
        .push_next(&mut external)
        .push_next(&mut explicit)
        .image_type(vk::ImageType::TYPE_2D)
        .format(format)
        .extent(vk::Extent3D { width: frame.width, height: frame.height, depth: 1 })
        .mip_levels(1)
        .array_layers(1)
        .samples(vk::SampleCountFlags::TYPE_1)
        .tiling(vk::ImageTiling::DRM_FORMAT_MODIFIER_EXT)
        .usage(vk::ImageUsageFlags::SAMPLED)
        .sharing_mode(vk::SharingMode::EXCLUSIVE)
        .initial_layout(vk::ImageLayout::UNDEFINED);
    let image = dev.create_image(&info, None).context("vkCreateImage for the DMA-BUF")?;

    let fd_ext = ash::extensions::khr::ExternalMemoryFd::new(inst, dev);
    let setup = (|| -> Result<(u32, vk::DeviceSize)> {
        let fd_props = fd_ext.get_memory_fd_properties(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT, fd.as_raw_fd()).context("vkGetMemoryFdPropertiesKHR")?;
        let req = dev.get_image_memory_requirements(image);
        let usable = req.memory_type_bits & fd_props.memory_type_bits;
        let mem = inst.get_physical_device_memory_properties(phd);
        let types = &mem.memory_types[..mem.memory_type_count as usize];
        // Device-local memory first.
        let pick = (0..types.len() as u32)
            .filter(|i| usable & (1 << i) != 0)
            .min_by_key(|i| !types[*i as usize].property_flags.contains(vk::MemoryPropertyFlags::DEVICE_LOCAL));
        Ok((pick.ok_or_else(|| anyhow!("no memory type fits this DMA-BUF"))?, req.size))
    })();
    let (type_index, size) = match setup {
        Ok(v) => v,
        Err(e) => {
            dev.destroy_image(image, None);
            return Err(e);
        }
    };

    // The driver owns the descriptor once the allocation succeeds.
    let raw_fd = fd.into_raw_fd();
    let mut import = vk::ImportMemoryFdInfoKHR::builder().handle_type(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT).fd(raw_fd);
    let mut dedicated = vk::MemoryDedicatedAllocateInfo::builder().image(image);
    let alloc = vk::MemoryAllocateInfo::builder().allocation_size(size).memory_type_index(type_index).push_next(&mut import).push_next(&mut dedicated);
    let memory = match dev.allocate_memory(&alloc, None) {
        Ok(m) => m,
        Err(e) => {
            drop(OwnedFd::from_raw_fd(raw_fd));
            dev.destroy_image(image, None);
            return Err(anyhow!("vkAllocateMemory importing the DMA-BUF: {e}"));
        }
    };
    if let Err(e) = dev.bind_image_memory(image, memory, 0) {
        dev.destroy_image(image, None);
        dev.free_memory(memory, None);
        return Err(anyhow!("vkBindImageMemory: {e}"));
    }
    Ok(ImportGuard { device: dev.clone(), image, memory })
}

/// Import a frame as a wgpu texture (sampled only).
fn import(gpu: &GpuCtx, frame: &DmaFrame, fd: OwnedFd) -> Result<wgpu::Texture> {
    // SAFETY: `import_raw`'s contract: this is wgpu's own Vulkan device.
    let guard = unsafe { gpu.device.as_hal::<Vulkan, _, _>(|d| d.map(|d| import_raw(d, frame, fd))) }
        .flatten()
        .ok_or_else(|| anyhow!("wgpu isn't on Vulkan"))??;
    let image = guard.image;
    let format = wgpu_format(frame.format);
    let size = wgpu::Extent3d { width: frame.width, height: frame.height, depth_or_array_layers: 1 };
    let hal_desc = wgpu_hal::TextureDescriptor {
        label: Some("capture-dmabuf"),
        size,
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu_hal::TextureUses::RESOURCE,
        memory_flags: wgpu_hal::MemoryFlags::empty(),
        view_formats: Vec::new(),
    };
    // SAFETY: `image` was created for exactly this description; the guard
    // destroys it (and its memory) when wgpu drops the texture.
    let hal_tex = unsafe { wgpu_hal::vulkan::Device::texture_from_raw(image, &hal_desc, Some(Box::new(guard))) };
    // SAFETY: the hal texture belongs to this device and matches `desc`.
    Ok(unsafe {
        gpu.device.create_texture_from_hal::<Vulkan>(
            hal_tex,
            &wgpu::TextureDescriptor {
                label: Some("capture-dmabuf"),
                size,
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format,
                usage: wgpu::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            },
        )
    })
}

const SHADER: &str = r#"
struct Params { opaque: u32, a: u32, b: u32, c: u32 };
@group(0) @binding(0) var src: texture_2d<f32>;
@group(0) @binding(1) var<uniform> params: Params;

// One triangle covering the target.
@vertex
fn vs(@builtin(vertex_index) i: u32) -> @builtin(position) vec4<f32> {
    let uv = vec2<f32>(f32((i << 1u) & 2u), f32(i & 2u));
    return vec4<f32>(uv.x * 2.0 - 1.0, 1.0 - uv.y * 2.0, 0.0, 1.0);
}

// Texel for texel: the target pixel (x, y) is the frame's (x, y). The
// image's channels already are in logical order whatever the memory
// layout (the Vulkan format says which byte is red).
@fragment
fn fs(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    var c = textureLoad(src, vec2<i32>(pos.xy), 0);
    if (params.opaque != 0u) {
        c.a = 1.0;
    }
    return c;
}
"#;

/// Draws imported frames into a mirror texture.
pub struct DmaBlit {
    pipeline: wgpu::RenderPipeline,
    layout: wgpu::BindGroupLayout,
    params: wgpu::Buffer,
}

impl DmaBlit {
    pub fn new(gpu: &GpuCtx) -> Self {
        let module = gpu.device.create_shader_module(wgpu::ShaderModuleDescriptor { label: Some("capture-dmabuf"), source: wgpu::ShaderSource::Wgsl(SHADER.into()) });
        let layout = gpu.device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("capture-dmabuf"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture { sample_type: wgpu::TextureSampleType::Float { filterable: false }, view_dimension: wgpu::TextureViewDimension::D2, multisampled: false },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: None },
                    count: None,
                },
            ],
        });
        let pipeline_layout = gpu.device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor { label: Some("capture-dmabuf"), bind_group_layouts: &[&layout], push_constant_ranges: &[] });
        let pipeline = gpu.device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("capture-dmabuf"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState { module: &module, entry_point: "vs", buffers: &[] },
            fragment: Some(wgpu::FragmentState {
                module: &module,
                entry_point: "fs",
                targets: &[Some(wgpu::ColorTargetState { format: wgpu::TextureFormat::Bgra8Unorm, blend: None, write_mask: wgpu::ColorWrites::ALL })],
            }),
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview: None,
        });
        let params = gpu.device.create_buffer(&wgpu::BufferDescriptor { label: Some("capture-dmabuf"), size: 16, usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST, mapped_at_creation: false });
        Self { pipeline, layout, params }
    }

    /// Import `frame` and draw it into the top-left of `target` (a view of
    /// a `target_size` texture, plain BGRA). What doesn't fit is cut.
    pub fn draw(&self, gpu: &GpuCtx, frame: DmaFrame, target: &wgpu::TextureView, target_size: (u32, u32)) -> Result<()> {
        if !dmabuf::plane_is_sane(frame.width, frame.height, frame.stride) {
            bail!("a {}x{} frame with a {} byte stride", frame.width, frame.height, frame.stride);
        }
        let (w, h) = (frame.width.min(target_size.0), frame.height.min(target_size.1));
        let fd = frame.fd.try_clone().context("duplicating the DMA-BUF descriptor")?;
        let tex = import(gpu, &frame, fd)?;
        let view = tex.create_view(&wgpu::TextureViewDescriptor::default());
        let opaque = u32::from(dmabuf::is_opaque(frame.format));
        gpu.queue.write_buffer(&self.params, 0, &[opaque.to_ne_bytes(), [0; 4], [0; 4], [0; 4]].concat());
        let bind = gpu.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("capture-dmabuf"),
            layout: &self.layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&view) },
                wgpu::BindGroupEntry { binding: 1, resource: self.params.as_entire_binding() },
            ],
        });
        let mut enc = gpu.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("capture-dmabuf") });
        {
            let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("capture-dmabuf"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: target,
                    resolve_target: None,
                    // Keep what's outside the frame (a window that shrank).
                    ops: wgpu::Operations { load: wgpu::LoadOp::Load, store: wgpu::StoreOp::Store },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
            });
            pass.set_pipeline(&self.pipeline);
            pass.set_bind_group(0, &bind, &[]);
            pass.set_viewport(0.0, 0.0, w as f32, h as f32, 0.0, 1.0);
            pass.set_scissor_rect(0, 0, w, h);
            pass.draw(0..3, 0..1);
        }
        gpu.queue.submit(Some(enc.finish()));
        Ok(())
    }
}

/// `--linux-selftest`: what each Vulkan GPU offers for DMA-BUF import, and
/// the capture path that follows. Creates (and destroys) a throwaway
/// Vulkan instance; no SteamVR needed.
pub fn selftest_report() -> String {
    use std::fmt::Write;
    let mut out = String::new();
    // SAFETY: loads the system's Vulkan loader.
    let entry = match unsafe { ash::Entry::load() } {
        Ok(e) => e,
        Err(e) => return format!("no Vulkan loader (libvulkan.so.1): {e}\n"),
    };
    let api = if entry.try_enumerate_instance_version().ok().flatten().is_some_and(|v| v >= vk::API_VERSION_1_1) { vk::API_VERSION_1_1 } else { vk::API_VERSION_1_0 };
    let app = vk::ApplicationInfo::builder().application_name(c"RSOverlay selftest").api_version(api);
    // SAFETY: valid create info; destroyed below.
    let inst = match unsafe { entry.create_instance(&vk::InstanceCreateInfo::builder().application_info(&app), None) } {
        Ok(i) => i,
        Err(e) => return format!("couldn't create a Vulkan instance: {e}\n"),
    };
    // SAFETY: handles from this live instance.
    unsafe {
        let gpus = inst.enumerate_physical_devices().unwrap_or_default();
        if gpus.is_empty() {
            let _ = writeln!(out, "no Vulkan GPU");
        }
        let forced = std::env::var("RSOVERLAY_CAPTURE").ok();
        for phd in gpus {
            let props = inst.get_physical_device_properties(phd);
            let name = CStr::from_ptr(props.device_name.as_ptr()).to_string_lossy().into_owned();
            let _ = writeln!(out, "GPU {name} (Vulkan {}.{})", vk::api_version_major(props.api_version), vk::api_version_minor(props.api_version));
            let exts = inst.enumerate_device_extension_properties(phd).unwrap_or_default();
            let has = |n: &str| exts.iter().any(|e| CStr::from_ptr(e.extension_name.as_ptr()).to_bytes() == n.as_bytes());
            let usable = props.api_version >= vk::API_VERSION_1_1;
            let enable = if usable { dmabuf::device_extensions_to_enable(&has) } else { None };
            let caps = match &enable {
                Some(list) => {
                    let _ = writeln!(out, "  device extensions for DMA-BUF import: {}", list.join(", "));
                    Some(query_caps(&inst, phd))
                }
                None => {
                    let missing: Vec<&str> = dmabuf::REQUIRED_DEVICE_EXTENSIONS.iter().copied().filter(|e| !has(e)).collect();
                    let _ = writeln!(out, "  no DMA-BUF import: {}", if usable { format!("missing {}", missing.join(", ")) } else { "needs Vulkan 1.1".into() });
                    None
                }
            };
            if let Some(c) = &caps {
                for line in c.describe().lines() {
                    let _ = writeln!(out, "  {line}");
                }
            }
            let path = match dmabuf::plan(forced.as_deref(), caps.as_ref()) {
                Ok(()) => dmabuf::CapturePath::DmaBuf,
                Err(why) => dmabuf::CapturePath::Shm(why),
            };
            let _ = writeln!(out, "  capture path from here: {}", path.describe());
        }
        inst.destroy_instance(None);
    }
    let _ = writeln!(out, "(the path in use for each shared screen is logged as `capture path for ...` when it opens; the compositor can still answer with memory buffers)");
    out
}
