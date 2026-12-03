//! GPU load and video memory on Linux, without a vendor SDK.
//!
//! AMD: the amdgpu driver's sysfs files (`gpu_busy_percent`,
//! `mem_info_vram_used` / `_total`) under `/sys/class/drm/card*/device`.
//! NVIDIA: NVML (`libnvidia-ml.so.1`, shipped with the driver), opened
//! with `dlopen` at run time so RSOverlay has no link-time dependency on
//! it. Intel and anything else report nothing (no stable interface for
//! the load), and the chips stay hidden, as on a Windows PC without the
//! counters.
//!
//! The file parsing and the card choice are pure and tested everywhere.

/// What one card reports; any part can be missing.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Reading {
    pub busy_pct: Option<f32>,
    pub vram_used: Option<u64>,
    pub vram_total: Option<u64>,
    /// °C.
    pub temp: Option<f32>,
}

/// `0x1002` style PCI ids and plain numbers from sysfs files.
#[cfg_attr(windows, allow(dead_code))]
pub fn parse_u64(s: &str) -> Option<u64> {
    let t = s.trim();
    match t.strip_prefix("0x") {
        Some(hex) => u64::from_str_radix(hex, 16).ok(),
        None => t.parse().ok(),
    }
}

/// AMD's PCI vendor id.
#[cfg_attr(windows, allow(dead_code))]
pub const VENDOR_AMD: u64 = 0x1002;

/// Among AMD cards' readings, the one to show: the discrete card (most
/// video memory), not the integrated one that also sits in the machine.
#[cfg_attr(windows, allow(dead_code))]
pub fn pick(readings: &[Reading]) -> Option<Reading> {
    readings.iter().filter(|r| r.busy_pct.is_some()).max_by_key(|r| r.vram_total.unwrap_or(0)).copied()
}

#[cfg(target_os = "linux")]
pub use linux::Gpu;

#[cfg(target_os = "linux")]
mod linux {
    use super::*;
    use std::ffi::{c_char, c_int, c_uint, c_void, CString};
    use std::path::{Path, PathBuf};

    pub struct Gpu {
        amd: Vec<PathBuf>,
        nvml: Option<Nvml>,
    }

    impl Default for Gpu {
        fn default() -> Self {
            Self::new()
        }
    }

    impl Gpu {
        pub fn new() -> Self {
            let mut amd = Vec::new();
            if let Ok(dir) = std::fs::read_dir("/sys/class/drm") {
                for e in dir.flatten() {
                    let name = e.file_name().to_string_lossy().into_owned();
                    // "card0", not "card0-DP-1" (a connector).
                    if !name.starts_with("card") || name[4..].chars().any(|c| !c.is_ascii_digit()) {
                        continue;
                    }
                    let dev = e.path().join("device");
                    let is_amd = std::fs::read_to_string(dev.join("vendor")).ok().and_then(|v| parse_u64(&v)) == Some(VENDOR_AMD);
                    if is_amd && dev.join("gpu_busy_percent").exists() {
                        amd.push(dev);
                    }
                }
            }
            let nvml = Nvml::open();
            tracing::info!("sysinfo: GPU stats from {} AMD card(s){}", amd.len(), if nvml.is_some() { " and NVML" } else { "" });
            Self { amd, nvml }
        }

        /// The card's numbers now: NVIDIA first (NVML), else AMD.
        pub fn read(&self) -> Option<Reading> {
            if let Some(r) = self.nvml.as_ref().and_then(Nvml::read) {
                return Some(r);
            }
            let rd = |dev: &Path, f: &str| std::fs::read_to_string(dev.join(f)).ok().and_then(|s| parse_u64(&s));
            let all: Vec<Reading> = self
                .amd
                .iter()
                .map(|d| Reading {
                    busy_pct: rd(d, "gpu_busy_percent").map(|p| p.min(100) as f32),
                    vram_used: rd(d, "mem_info_vram_used"),
                    vram_total: rd(d, "mem_info_vram_total"),
                    temp: amd_temp(d),
                })
                .collect();
            pick(&all)
        }
    }

    /// The edge temperature from the card's hwmon folder (millidegrees).
    fn amd_temp(dev: &Path) -> Option<f32> {
        let mon = std::fs::read_dir(dev.join("hwmon")).ok()?.flatten().next()?.path();
        let t = parse_u64(&std::fs::read_to_string(mon.join("temp1_input")).ok()?)?;
        Some(t as f32 / 1000.0)
    }

    // --- NVML through dlopen ------------------------------------------------

    #[repr(C)]
    struct Utilization {
        gpu: c_uint,
        memory: c_uint,
    }

    #[repr(C)]
    struct MemoryInfo {
        total: u64,
        free: u64,
        used: u64,
    }

    type InitFn = unsafe extern "C" fn() -> c_int;
    type HandleFn = unsafe extern "C" fn(c_uint, *mut *mut c_void) -> c_int;
    type UtilFn = unsafe extern "C" fn(*mut c_void, *mut Utilization) -> c_int;
    type MemFn = unsafe extern "C" fn(*mut c_void, *mut MemoryInfo) -> c_int;

    type TempFn = unsafe extern "C" fn(*mut c_void, c_int, *mut c_uint) -> c_int;

    struct Nvml {
        device: *mut c_void,
        util: UtilFn,
        mem: MemFn,
        temp: Option<TempFn>,
    }

    // The handle is only used from the sampler thread that owns the `Gpu`.
    unsafe impl Send for Nvml {}

    impl Nvml {
        fn open() -> Option<Self> {
            // SAFETY: plain dlopen / dlsym of the documented NVML entry
            // points; the library is never unloaded, so the function
            // pointers stay valid. Signatures are NVML's C API.
            unsafe {
                let lib = ["libnvidia-ml.so.1", "libnvidia-ml.so"].iter().find_map(|n| {
                    let c = CString::new(*n).ok()?;
                    let h = libc::dlopen(c.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL);
                    (!h.is_null()).then_some(h)
                })?;
                let sym = |name: &str| -> Option<*mut c_void> {
                    let c = CString::new(name).ok()?;
                    let p = libc::dlsym(lib, c.as_ptr() as *const c_char);
                    (!p.is_null()).then_some(p)
                };
                let init: InitFn = std::mem::transmute(sym("nvmlInit_v2")?);
                let handle: HandleFn = std::mem::transmute(sym("nvmlDeviceGetHandleByIndex_v2")?);
                let util: UtilFn = std::mem::transmute(sym("nvmlDeviceGetUtilizationRates")?);
                let mem: MemFn = std::mem::transmute(sym("nvmlDeviceGetMemoryInfo")?);
                let temp = sym("nvmlDeviceGetTemperature").map(|p| std::mem::transmute::<*mut c_void, TempFn>(p));
                if init() != 0 {
                    return None;
                }
                let mut device = std::ptr::null_mut();
                if handle(0, &mut device) != 0 || device.is_null() {
                    return None;
                }
                Some(Self { device, util, mem, temp })
            }
        }

        fn read(&self) -> Option<Reading> {
            // SAFETY: `device` came from NVML and the out-structs match
            // its C layout.
            unsafe {
                let mut u = Utilization { gpu: 0, memory: 0 };
                if (self.util)(self.device, &mut u) != 0 {
                    return None;
                }
                let mut m = MemoryInfo { total: 0, free: 0, used: 0 };
                let have_mem = (self.mem)(self.device, &mut m) == 0;
                // Sensor 0: the GPU itself.
                let mut t: c_uint = 0;
                let temp = self.temp.filter(|f| f(self.device, 0, &mut t) == 0).map(|_| t as f32);
                Some(Reading { busy_pct: Some(u.gpu.min(100) as f32), vram_used: have_mem.then_some(m.used), vram_total: have_mem.then_some(m.total), temp })
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sysfs_numbers_parse() {
        assert_eq!(parse_u64("0x1002\n"), Some(VENDOR_AMD));
        assert_eq!(parse_u64("42\n"), Some(42));
        assert_eq!(parse_u64("17163091968"), Some(17_163_091_968));
        assert_eq!(parse_u64("n/a"), None);
    }

    #[test]
    fn the_discrete_card_wins_over_the_integrated_one() {
        let igpu = Reading { busy_pct: Some(3.0), vram_used: Some(1 << 28), vram_total: Some(512 << 20), temp: None };
        let dgpu = Reading { busy_pct: Some(60.0), vram_used: Some(8 << 30), vram_total: Some(16 << 30), temp: None };
        assert_eq!(pick(&[igpu, dgpu]), Some(dgpu));
        assert_eq!(pick(&[]), None);
        assert_eq!(pick(&[Reading::default()]), None);
    }
}
