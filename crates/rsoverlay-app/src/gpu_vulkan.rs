//! wgpu on Vulkan for SteamVR on Linux.
//!
//! SteamVR copies the dashboard image on *our* device and queue, so the
//! `VkInstance` / `VkDevice` must have the extensions it asks for
//! (`IVRCompositor::GetVulkan{Instance,Device}ExtensionsRequired`:
//! external memory / semaphores). wgpu 0.19 can't be told to enable extra
//! ones, so the instance, device and queue are made here with ash, the way
//! wgpu-hal's own `open` does, then handed to wgpu (`*_from_hal`).
//!
//! Needs real hardware to prove; nothing here runs without a Vulkan
//! driver and SteamVR. (From the sibling RSPlayspace / RSFaceTracking
//! repos, same owner, MIT.)

use anyhow::{anyhow, bail, Context, Result};
use ash::vk;
use rsoverlay_openvr::{OpenVr, VulkanImage};
use rsoverlay_render::GpuCtx;
use std::sync::Arc;
use std::ffi::{c_void, CStr, CString};
use wgpu_hal::api::Vulkan;

/// Leak a name so it can live as the `&'static CStr` wgpu-hal wants (a few
/// short strings, once per run).
fn leak(name: &str) -> Option<&'static CStr> {
    CString::new(name)
        .ok()
        .map(|c| &*Box::leak(c.into_boxed_c_str()))
}

/// `extra` entries not already in `have`, as static names; the ones
/// `available` doesn't offer come back separately.
fn merge_extensions(
    have: &mut Vec<&'static CStr>,
    extra: &[String],
    available: impl Fn(&CStr) -> bool,
) -> Vec<String> {
    let mut missing = Vec::new();
    for e in extra {
        let Some(c) = leak(e) else { continue };
        if have.contains(&c) {
            continue;
        }
        if available(c) {
            have.push(c);
        } else {
            missing.push(e.clone());
        }
    }
    missing
}

/// A wgpu device on the GPU the headset is attached to, with SteamVR's
/// extensions enabled.
pub fn open(vr: &OpenVr) -> Result<GpuCtx> {
    let comp = vr.compositor().context("IVRCompositor")?;
    let system = vr.system().context("IVRSystem")?;
    let flags = wgpu::InstanceFlags::empty().with_env();

    // ── Instance
    // SAFETY: loads the system's Vulkan loader.
    let entry = unsafe { ash::Entry::load() }.context("no Vulkan loader (libvulkan.so.1)")?;
    let api_version = entry
        .try_enumerate_instance_version()
        .ok()
        .flatten()
        .unwrap_or(vk::API_VERSION_1_0);
    let mut inst_exts = wgpu_hal::vulkan::Instance::desired_extensions(&entry, api_version, flags)
        .map_err(|e| anyhow!("Vulkan instance extensions: {e}"))?;
    let offered: Vec<vk::ExtensionProperties> = entry
        .enumerate_instance_extension_properties(None)
        .context("listing Vulkan instance extensions")?;
    let want = comp.vulkan_instance_extensions();
    tracing::info!("SteamVR wants instance extensions: {want:?}");
    let missing = merge_extensions(&mut inst_exts, &want, |n| {
        offered
            .iter()
            .any(|o| unsafe { CStr::from_ptr(o.extension_name.as_ptr()) } == n)
    });
    if !missing.is_empty() {
        bail!("the Vulkan driver lacks instance extensions SteamVR needs: {missing:?}");
    }
    let app_name = CString::new("RSOverlay")?;
    let engine = c"wgpu-hal";
    let app_info = vk::ApplicationInfo::builder()
        .application_name(&app_name)
        .application_version(1)
        .engine_name(engine)
        .engine_version(2)
        // As wgpu-hal does: 1.0 unless the loader knows 1.1+.
        .api_version(if api_version < vk::API_VERSION_1_1 {
            vk::API_VERSION_1_0
        } else {
            vk::API_VERSION_1_3
        });
    let names: Vec<*const std::os::raw::c_char> = inst_exts.iter().map(|e| e.as_ptr()).collect();
    let info = vk::InstanceCreateInfo::builder()
        .application_info(&app_info)
        .enabled_extension_names(&names);
    // SAFETY: valid create info; the names are 'static.
    let raw_instance = unsafe { entry.create_instance(&info, None) }.context("vkCreateInstance")?;
    // SAFETY: the instance was made from `entry` with exactly `inst_exts`
    // (a superset of desired_extensions) and `flags`; `Some` guard makes
    // wgpu-hal destroy it.
    let hal_instance = unsafe {
        wgpu_hal::vulkan::Instance::from_raw(
            entry,
            raw_instance.clone(),
            api_version,
            0,
            None,
            inst_exts,
            flags,
            false,
            Some(Box::new(())),
        )
    }
    .map_err(|e| anyhow!("wrapping the Vulkan instance: {e}"))?;

    // ── Physical device: the one SteamVR says the headset is on.
    // SAFETY: plain enumeration on a live instance.
    let phds =
        unsafe { raw_instance.enumerate_physical_devices() }.context("listing Vulkan devices")?;
    use ash::vk::Handle;
    // SAFETY: `raw_instance` is live.
    let wanted =
        unsafe { system.vulkan_output_device(raw_instance.handle().as_raw() as *mut c_void) }
            .map(vk::PhysicalDevice::from_raw)
            .filter(|p| phds.contains(p));
    let phd = match wanted {
        Some(p) => p,
        None => {
            tracing::warn!("SteamVR didn't name the headset's GPU; taking the first discrete one");
            // SAFETY: handles from enumerate_physical_devices.
            phds.iter()
                .copied()
                .find(|p| {
                    unsafe { raw_instance.get_physical_device_properties(*p) }.device_type
                        == vk::PhysicalDeviceType::DISCRETE_GPU
                })
                .or_else(|| phds.first().copied())
                .ok_or_else(|| anyhow!("no Vulkan GPU"))?
        }
    };
    let exposed = hal_instance
        .expose_adapter(phd)
        .ok_or_else(|| anyhow!("wgpu can't use this Vulkan GPU"))?;
    tracing::info!(
        "Vulkan GPU: {} ({:?})",
        exposed.info.name,
        exposed.info.device_type
    );

    // ── Device
    let features = wgpu::Features::empty();
    let mut dev_exts = exposed.adapter.required_device_extensions(features);
    // SAFETY: `phd` came from this live instance.
    let want = unsafe { comp.vulkan_device_extensions(phd.as_raw() as *mut c_void) };
    tracing::info!("SteamVR wants device extensions: {want:?}");
    let caps = exposed.adapter.physical_device_capabilities();
    let missing = merge_extensions(&mut dev_exts, &want, |n| caps.supports_extension(n));
    if !missing.is_empty() {
        bail!("the Vulkan driver lacks device extensions SteamVR needs: {missing:?}");
    }
    // Zero-copy capture: DMA-BUF import. Only when the GPU has all of it
    // (and Vulkan 1.1); otherwise screens come through shared memory.
    // SAFETY: `phd` came from this live instance.
    let api = unsafe { raw_instance.get_physical_device_properties(phd) }.api_version;
    let dma = if api >= vk::API_VERSION_1_1 {
        rsoverlay_capture::dmabuf::device_extensions_to_enable(|n| CString::new(n).is_ok_and(|c| caps.supports_extension(&c)))
    } else {
        None
    };
    let dma_on = match dma {
        Some(names) => {
            let names: Vec<String> = names.into_iter().map(str::to_owned).collect();
            let missing = merge_extensions(&mut dev_exts, &names, |n| caps.supports_extension(n));
            if !missing.is_empty() {
                tracing::warn!("DMA-BUF import: driver lacks {missing:?}");
            }
            missing.is_empty()
        }
        None => {
            tracing::info!("DMA-BUF import: not available on this GPU, screens use shared memory");
            false
        }
    };
    crate::dmabuf_import::ENABLED.store(dma_on, std::sync::atomic::Ordering::Release);
    let mut phd_features = exposed
        .adapter
        .physical_device_features(&dev_exts, features);
    // A graphics queue family (wgpu itself takes family 0).
    // SAFETY: valid physical device.
    let family = unsafe { raw_instance.get_physical_device_queue_family_properties(phd) }
        .iter()
        .position(|f| f.queue_flags.contains(vk::QueueFlags::GRAPHICS))
        .ok_or_else(|| anyhow!("no graphics queue on this GPU"))? as u32;
    let queue_info = vk::DeviceQueueCreateInfo::builder()
        .queue_family_index(family)
        .queue_priorities(&[1.0])
        .build();
    let infos = [queue_info];
    let dev_names: Vec<*const std::os::raw::c_char> = dev_exts.iter().map(|e| e.as_ptr()).collect();
    let pre = vk::DeviceCreateInfo::builder()
        .queue_create_infos(&infos)
        .enabled_extension_names(&dev_names);
    let create = phd_features.add_to_device_create_builder(pre).build();
    // SAFETY: valid create info; extension names are 'static.
    let raw_device =
        unsafe { raw_instance.create_device(phd, &create, None) }.context("vkCreateDevice")?;
    // SAFETY: the device was made from this adapter with its required
    // extensions (plus SteamVR's), `physical_device_features` and `family`.
    let open_device = unsafe {
        exposed
            .adapter
            .device_from_raw(raw_device, true, &dev_exts, features, family, 0)
    }
    .map_err(|e| anyhow!("wrapping the Vulkan device: {e:?}"))?;

    // ── Into wgpu
    // SAFETY: everything above was created from `hal_instance`.
    let instance = unsafe { wgpu::Instance::from_hal::<Vulkan>(hal_instance) };
    let adapter = unsafe { instance.create_adapter_from_hal::<Vulkan>(exposed) };
    let (device, queue) = unsafe {
        adapter.create_device_from_hal::<Vulkan>(
            open_device,
            &wgpu::DeviceDescriptor {
                label: Some("rsoverlay-device"),
                required_features: features,
                required_limits: wgpu::Limits::default(),
            },
            None,
        )
    }
    .context("creating the wgpu device")?;
    Ok(GpuCtx {
        instance: Arc::new(instance),
        adapter: Arc::new(adapter),
        device: Arc::new(device),
        queue: Arc::new(queue),
    })
}

/// The raw Vulkan handles SteamVR wants for `tex` (a texture of `device`).
pub fn image_for_steamvr(
    device: &wgpu::Device,
    tex: &wgpu::Texture,
    size: [u32; 2],
) -> Result<VulkanImage> {
    let mut image = None;
    // SAFETY: only reads the VkImage handle; nothing is destroyed.
    unsafe {
        tex.as_hal::<Vulkan, _>(|t| image = t.map(|t| t.raw_handle()));
    }
    let image = image.ok_or_else(|| anyhow!("the texture isn't a Vulkan image"))?;
    // SAFETY: only reads handles from the hal device.
    let handles = unsafe {
        device.as_hal::<Vulkan, _, _>(|d| {
            d.map(|d| {
                (
                    d.raw_device().handle(),
                    d.raw_physical_device(),
                    d.shared_instance().raw_instance().handle(),
                    d.raw_queue(),
                    d.queue_family_index(),
                )
            })
        })
    }
    .flatten()
    .ok_or_else(|| anyhow!("wgpu isn't on Vulkan"))?;
    use ash::vk::Handle;
    Ok(VulkanImage {
        image: image.as_raw(),
        device: handles.0.as_raw() as *mut c_void,
        physical_device: handles.1.as_raw() as *mut c_void,
        instance: handles.2.as_raw() as *mut c_void,
        queue: handles.3.as_raw() as *mut c_void,
        queue_family_index: handles.4,
        width: size[0],
        height: size[1],
        format: vk::Format::B8G8R8A8_UNORM.as_raw() as u32,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merges_only_new_and_available_extensions() {
        let khr = c"VK_KHR_external_memory";
        let mut have = vec![khr];
        let extra = vec![
            "VK_KHR_external_memory".to_owned(),
            "VK_KHR_external_memory_fd".to_owned(),
            "VK_made_up".to_owned(),
        ];
        let missing = merge_extensions(&mut have, &extra, |n| n.to_bytes().ends_with(b"_fd"));
        assert_eq!(have.len(), 2);
        assert_eq!(have[1].to_str().unwrap(), "VK_KHR_external_memory_fd");
        assert_eq!(missing, vec!["VK_made_up".to_owned()]);
    }
}
