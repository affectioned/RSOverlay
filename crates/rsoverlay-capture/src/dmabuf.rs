//! The pure half of zero-copy capture on Linux: which DMA-BUF formats and
//! modifiers the GPU can import, how the capture path is chosen, and what
//! it is called in logs and the self-test.
//!
//! PipeWire can hand over screen frames as DMA-BUFs (GPU memory the
//! compositor rendered into) instead of copying them into shared memory.
//! RSOverlay imports those into its own Vulkan device and draws them into
//! the panel texture on the GPU: no CPU copy. For that, the stream has to
//! be offered only the (format, modifier) pairs the GPU can sample; the
//! Vulkan side (`rsoverlay-app/src/dmabuf_import.rs`) asks the driver and
//! feeds the answers through the functions here. Nothing in this file
//! touches Vulkan or PipeWire, so it is tested everywhere.

use crate::frames::PixelFormat;

/// `DRM_FORMAT_MOD_LINEAR`: rows in order, no tiling.
pub const DRM_FORMAT_MOD_LINEAR: u64 = 0;
/// `DRM_FORMAT_MOD_INVALID`: "the producer didn't say" (an implicit
/// modifier). Vulkan can't import such a buffer.
pub const DRM_FORMAT_MOD_INVALID: u64 = 0x00ff_ffff_ffff_ffff;

/// Formats in the order they are offered to PipeWire (the stream picks the
/// first the producer supports).
pub const FORMATS: [PixelFormat; 4] = [PixelFormat::Bgrx, PixelFormat::Bgra, PixelFormat::Rgbx, PixelFormat::Rgba];

const fn fourcc(a: u8, b: u8, c: u8, d: u8) -> u32 {
    (a as u32) | (b as u32) << 8 | (c as u32) << 16 | (d as u32) << 24
}

pub const DRM_FORMAT_XRGB8888: u32 = fourcc(b'X', b'R', b'2', b'4');
pub const DRM_FORMAT_ARGB8888: u32 = fourcc(b'A', b'R', b'2', b'4');
pub const DRM_FORMAT_XBGR8888: u32 = fourcc(b'X', b'B', b'2', b'4');
pub const DRM_FORMAT_ABGR8888: u32 = fourcc(b'A', b'B', b'2', b'4');

/// The DRM fourcc of a PipeWire pixel layout. PipeWire names the bytes in
/// memory order (BGRx = B, G, R, padding), DRM names the little-endian
/// 32-bit word (XRGB8888): the same layout.
pub fn drm_fourcc(f: PixelFormat) -> u32 {
    match f {
        PixelFormat::Bgrx => DRM_FORMAT_XRGB8888,
        PixelFormat::Bgra => DRM_FORMAT_ARGB8888,
        PixelFormat::Rgbx => DRM_FORMAT_XBGR8888,
        PixelFormat::Rgba => DRM_FORMAT_ABGR8888,
    }
}

pub fn from_drm_fourcc(code: u32) -> Option<PixelFormat> {
    FORMATS.into_iter().find(|f| drm_fourcc(*f) == code)
}

/// `VkFormat` raw values the imported image is created with
/// (`VK_FORMAT_B8G8R8A8_UNORM` = 44, `VK_FORMAT_R8G8B8A8_UNORM` = 37).
/// UNORM, not sRGB: the bytes are copied through untouched, exactly as the
/// shared-memory path does.
pub fn vk_format_raw(f: PixelFormat) -> i32 {
    match f {
        PixelFormat::Bgrx | PixelFormat::Bgra => 44,
        PixelFormat::Rgbx | PixelFormat::Rgba => 37,
    }
}

/// The fourth byte is padding, not alpha: the copy writes 1.0 there.
pub fn is_opaque(f: PixelFormat) -> bool {
    matches!(f, PixelFormat::Bgrx | PixelFormat::Rgbx)
}

/// What a Vulkan driver says about one DRM format modifier of a format.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct ModifierProps {
    pub modifier: u64,
    /// `drmFormatModifierPlaneCount`: memory planes of an image.
    pub planes: u32,
    /// The tiling features include sampling.
    pub sampled: bool,
    /// A 2D image of that modifier can be imported from a DMA-BUF.
    pub importable: bool,
}

/// The modifiers worth offering, best first.
///
/// Single-plane only: a buffer with more planes (AMD DCC, Intel CCS
/// compression metadata) arrives as several PipeWire data blocks, which
/// the importer doesn't take. Tiled layouts go before `LINEAR` (the GPU
/// writes and reads them faster), and the order the driver gave is kept
/// within each group.
pub fn select_modifiers(props: &[ModifierProps]) -> Vec<u64> {
    let mut out: Vec<u64> = Vec::new();
    for p in props {
        if p.planes == 1 && p.sampled && p.importable && p.modifier != DRM_FORMAT_MOD_INVALID && !out.contains(&p.modifier) {
            out.push(p.modifier);
        }
    }
    out.sort_by_key(|m| *m == DRM_FORMAT_MOD_LINEAR); // stable: tiled first
    out
}

/// What the GPU can import: per pixel layout, the modifiers to offer.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DmaCaps {
    pub formats: Vec<(PixelFormat, Vec<u64>)>,
}

impl DmaCaps {
    /// Keeps only the formats that have at least one modifier, in
    /// [`FORMATS`] order.
    pub fn new(mut formats: Vec<(PixelFormat, Vec<u64>)>) -> Self {
        formats.retain(|(_, m)| !m.is_empty());
        formats.sort_by_key(|(f, _)| FORMATS.iter().position(|x| x == f).unwrap_or(usize::MAX));
        Self { formats }
    }

    pub fn is_empty(&self) -> bool {
        self.formats.is_empty()
    }

    pub fn modifiers(&self, f: PixelFormat) -> &[u64] {
        self.formats.iter().find(|(x, _)| *x == f).map(|(_, m)| m.as_slice()).unwrap_or(&[])
    }

    /// Can a buffer of this format and modifier be imported?
    pub fn accepts(&self, f: PixelFormat, modifier: u64) -> bool {
        self.modifiers(f).contains(&modifier)
    }

    /// One line per format for the self-test.
    pub fn describe(&self) -> String {
        let mut s = String::new();
        for (f, mods) in &self.formats {
            let list: Vec<String> = mods.iter().map(|m| format!("{m:#x}")).collect();
            s.push_str(&format!("{f:?} (drm {:#010x}): {} modifiers [{}]\n", drm_fourcc(*f), mods.len(), list.join(", ")));
        }
        s
    }
}

/// The device extensions importing a DMA-BUF needs, none optional.
pub const REQUIRED_DEVICE_EXTENSIONS: [&str; 3] = ["VK_KHR_external_memory_fd", "VK_EXT_external_memory_dma_buf", "VK_EXT_image_drm_format_modifier"];
/// Enabled when the driver has them: the modifier extension depends on
/// `image_format_list` before Vulkan 1.2 (everything else it needs is core
/// in the 1.1 the importer requires).
pub const SUPPORTING_DEVICE_EXTENSIONS: [&str; 2] = ["VK_KHR_external_memory", "VK_KHR_image_format_list"];

/// The extensions to enable on top of SteamVR's for DMA-BUF import, or
/// `None` (and nothing is enabled, the shared-memory path is used) when
/// any required one is missing.
pub fn device_extensions_to_enable(supported: impl Fn(&str) -> bool) -> Option<Vec<&'static str>> {
    if !REQUIRED_DEVICE_EXTENSIONS.iter().all(|e| supported(e)) {
        return None;
    }
    Some(REQUIRED_DEVICE_EXTENSIONS.into_iter().chain(SUPPORTING_DEVICE_EXTENSIONS.into_iter().filter(|e| supported(e))).collect())
}

/// How frames reach the panel.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum CapturePath {
    /// DMA-BUF imported into Vulkan and drawn on the GPU: no CPU copy.
    DmaBuf,
    /// Shared-memory frames, one CPU copy and an upload.
    Shm(ShmWhy),
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum ShmWhy {
    /// `RSOVERLAY_CAPTURE=shm` in the environment.
    Forced,
    /// The Vulkan device wasn't opened with the DMA-BUF extensions (a
    /// driver without them, or no SteamVR device: the desktop preview).
    NoGpuSupport,
    /// The driver lists no importable format and modifier.
    NoModifiers,
    /// This build has no PipeWire.
    NoPipewire,
    /// The compositor offered no DMA-BUF we can take; it sends memory.
    ProducerSendsMemory,
    /// Importing frames failed repeatedly; switched off for this stream.
    ImportFailed,
}

impl CapturePath {
    /// The line the log and the self-test show.
    pub fn describe(self) -> String {
        match self {
            Self::DmaBuf => "DMA-BUF import (zero-copy, on the GPU)".into(),
            Self::Shm(why) => format!(
                "shared memory (one CPU copy per frame): {}",
                match why {
                    ShmWhy::Forced => "RSOVERLAY_CAPTURE=shm is set",
                    ShmWhy::NoGpuSupport => "the Vulkan device has no DMA-BUF import",
                    ShmWhy::NoModifiers => "the driver lists no importable DMA-BUF format",
                    ShmWhy::NoPipewire => "this build has no PipeWire",
                    ShmWhy::ProducerSendsMemory => "the compositor sends memory buffers",
                    ShmWhy::ImportFailed => "DMA-BUF import failed",
                }
            ),
        }
    }
}

/// Before the stream starts: may DMA-BUFs be asked for? `Err` carries why
/// not (the stream then offers shared memory only). `forced` is the
/// `RSOVERLAY_CAPTURE` value.
pub fn plan(forced: Option<&str>, caps: Option<&DmaCaps>) -> Result<(), ShmWhy> {
    if forced.is_some_and(|v| v.eq_ignore_ascii_case("shm")) {
        return Err(ShmWhy::Forced);
    }
    match caps {
        None => Err(ShmWhy::NoGpuSupport),
        Some(c) if c.is_empty() => Err(ShmWhy::NoModifiers),
        Some(_) => Ok(()),
    }
}

/// A run of failed DMA-BUF imports ends the attempt: a driver that can't
/// import what the compositor sends never will.
#[derive(Default, Debug)]
pub struct ImportFailures {
    run: u32,
}

impl ImportFailures {
    pub const LIMIT: u32 = 3;

    /// Record an import; `true` when the DMA-BUF path should be given up.
    pub fn record(&mut self, ok: bool) -> bool {
        if ok {
            self.run = 0;
            false
        } else {
            self.run += 1;
            self.run >= Self::LIMIT
        }
    }
}

/// The geometry of an imported plane: a row must fit in its stride, or
/// the driver would read across rows.
pub fn plane_is_sane(width: u32, height: u32, stride: u32) -> bool {
    width > 0 && height > 0 && stride >= width.saturating_mul(4)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(modifier: u64, planes: u32, sampled: bool, importable: bool) -> ModifierProps {
        ModifierProps { modifier, planes, sampled, importable }
    }

    #[test]
    fn fourcc_codes_match_drm_fourcc_h() {
        // 'XR24' etc. as <drm_fourcc.h> spells them.
        assert_eq!(DRM_FORMAT_XRGB8888, 0x3432_5258);
        assert_eq!(DRM_FORMAT_ARGB8888, 0x3432_5241);
        assert_eq!(DRM_FORMAT_XBGR8888, 0x3432_4258);
        assert_eq!(DRM_FORMAT_ABGR8888, 0x3432_4241);
    }

    #[test]
    fn pixel_formats_and_fourccs_round_trip() {
        for f in FORMATS {
            assert_eq!(from_drm_fourcc(drm_fourcc(f)), Some(f));
        }
        assert_eq!(from_drm_fourcc(0), None);
        // NV12 ('NV12') isn't ours.
        assert_eq!(from_drm_fourcc(fourcc(b'N', b'V', b'1', b'2')), None);
    }

    #[test]
    fn vulkan_formats_follow_byte_order() {
        assert_eq!(vk_format_raw(PixelFormat::Bgrx), 44);
        assert_eq!(vk_format_raw(PixelFormat::Bgra), 44);
        assert_eq!(vk_format_raw(PixelFormat::Rgbx), 37);
        assert_eq!(vk_format_raw(PixelFormat::Rgba), 37);
        // Alpha is padding exactly for the "x" ones.
        assert!(is_opaque(PixelFormat::Bgrx) && is_opaque(PixelFormat::Rgbx) && !is_opaque(PixelFormat::Bgra));
    }

    #[test]
    fn modifier_selection_filters_and_orders() {
        let props = [
            p(DRM_FORMAT_MOD_LINEAR, 1, true, true),
            p(0x0100_0000_0000_0001, 1, true, true),
            p(0x0100_0000_0000_0002, 2, true, true),  // compression plane: no
            p(0x0100_0000_0000_0003, 1, false, true), // can't be sampled: no
            p(0x0100_0000_0000_0004, 1, true, false), // can't be imported: no
            p(DRM_FORMAT_MOD_INVALID, 1, true, true), // implicit: no
            p(0x0100_0000_0000_0005, 1, true, true),
            p(0x0100_0000_0000_0001, 1, true, true), // duplicate
        ];
        // Tiled ones first in the driver's order, linear last.
        assert_eq!(select_modifiers(&props), vec![0x0100_0000_0000_0001, 0x0100_0000_0000_0005, DRM_FORMAT_MOD_LINEAR]);
        assert!(select_modifiers(&[]).is_empty());
    }

    #[test]
    fn caps_keep_only_formats_with_modifiers_in_offer_order() {
        let caps = DmaCaps::new(vec![(PixelFormat::Rgba, vec![0]), (PixelFormat::Bgrx, vec![5, 0]), (PixelFormat::Bgra, vec![])]);
        let order: Vec<PixelFormat> = caps.formats.iter().map(|(f, _)| *f).collect();
        assert_eq!(order, vec![PixelFormat::Bgrx, PixelFormat::Rgba]);
        assert!(caps.accepts(PixelFormat::Bgrx, 5));
        assert!(!caps.accepts(PixelFormat::Bgrx, 6));
        assert!(!caps.accepts(PixelFormat::Bgra, 0));
        assert!(DmaCaps::new(vec![(PixelFormat::Bgrx, vec![])]).is_empty());
        assert!(caps.describe().contains("Bgrx"));
    }

    #[test]
    fn extensions_need_all_three_core_ones() {
        let all = |n: &str| n.starts_with("VK_");
        let got = device_extensions_to_enable(all).unwrap();
        assert_eq!(got.len(), 5);
        assert_eq!(&got[..3], &REQUIRED_DEVICE_EXTENSIONS);
        // Supporting ones are optional...
        let few = |n: &str| REQUIRED_DEVICE_EXTENSIONS.contains(&n);
        assert_eq!(device_extensions_to_enable(few).unwrap().len(), 3);
        // ...the required ones are not.
        let missing = |n: &str| n != "VK_EXT_image_drm_format_modifier";
        assert_eq!(device_extensions_to_enable(missing), None);
        assert_eq!(device_extensions_to_enable(|_| false), None);
    }

    #[test]
    fn path_decision() {
        let caps = DmaCaps::new(vec![(PixelFormat::Bgrx, vec![0])]);
        assert_eq!(plan(None, Some(&caps)), Ok(()));
        assert_eq!(plan(Some("dmabuf"), Some(&caps)), Ok(()));
        assert_eq!(plan(Some("SHM"), Some(&caps)), Err(ShmWhy::Forced));
        assert_eq!(plan(None, None), Err(ShmWhy::NoGpuSupport));
        assert_eq!(plan(None, Some(&DmaCaps::default())), Err(ShmWhy::NoModifiers));
        // Forcing wins over everything.
        assert_eq!(plan(Some("shm"), None), Err(ShmWhy::Forced));
    }

    #[test]
    fn three_failures_in_a_row_give_up_one_success_resets() {
        let mut f = ImportFailures::default();
        assert!(!f.record(false));
        assert!(!f.record(false));
        assert!(!f.record(true));
        assert!(!f.record(false));
        assert!(!f.record(false));
        assert!(f.record(false));
    }

    #[test]
    fn path_names_say_why() {
        assert!(CapturePath::DmaBuf.describe().contains("zero-copy"));
        let s = CapturePath::Shm(ShmWhy::ImportFailed).describe();
        assert!(s.contains("shared memory") && s.contains("import failed"));
    }

    #[test]
    fn planes_must_fit_their_frame() {
        assert!(plane_is_sane(1920, 1080, 7680));
        assert!(!plane_is_sane(1920, 1080, 100)); // stride shorter than a row
        assert!(!plane_is_sane(0, 1080, 7680));
    }
}
