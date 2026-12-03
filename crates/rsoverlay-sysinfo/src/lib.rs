//! System load sampler — CPU, GPU, RAM, VRAM. No kernel driver.
//!
//! The CPU's temperature is deliberately absent: reading it needs a ring-0
//! driver (WinRing0-class), which is a security liability we won't ship.
//! The GPU's comes from its own driver (what Task Manager shows).
//! Everything here comes from documented user-mode APIs:
//!
//! - CPU: `GetSystemTimes` deltas between samples.
//! - RAM: `GlobalMemoryStatusEx`.
//! - GPU: PDH `\GPU Engine(*engtype_3D)\Utilization Percentage`, summed
//!   across instances — the same source Task Manager's 3D graph uses.
//! - VRAM: PDH `\GPU Adapter Memory(*)\Dedicated Usage` (system-wide —
//!   DXGI's QueryVideoMemoryInfo is per-process) over the largest
//!   adapter's dedicated memory from DXGI.
//!
//! One worker thread samples every [`INTERVAL`]; the UI reads snapshots.

pub mod gpu;
#[cfg(windows)]
mod gputemp;

use std::sync::{Arc, Mutex};
use std::time::Duration;

pub const INTERVAL: Duration = Duration::from_secs(1);

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Snapshot {
    /// 0..=100. `None` until two samples exist.
    pub cpu_pct: Option<f32>,
    /// Busiest single logical core, 0..=100. Games like VRChat are often
    /// limited by one main thread long before the average looks high.
    pub cpu_max_core_pct: Option<f32>,
    pub gpu_pct: Option<f32>,
    pub ram_used: u64,
    pub ram_total: u64,
    pub vram_used: Option<u64>,
    pub vram_total: Option<u64>,
    /// GPU temperature, °C.
    pub gpu_temp: Option<f32>,
    /// RSOverlay's own footprint (the "how light are we" numbers).
    pub own: Own,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Own {
    /// % of the *whole machine's* CPU (all cores = 100).
    pub cpu_pct: Option<f32>,
    /// Working set (resident RAM).
    pub ram: u64,
    /// Video memory this process has committed (our textures only).
    pub vram: Option<u64>,
}

/// Own CPU % of the machine from two process-time samples (100 ns
/// ticks) over `wall_s` seconds on `cores` logical CPUs.
pub fn own_cpu_pct(prev_ticks: u64, now_ticks: u64, wall_s: f64, cores: usize) -> Option<f32> {
    let busy = now_ticks.checked_sub(prev_ticks)? as f64 / 1e7;
    (wall_s > 0.0 && cores > 0).then(|| (100.0 * busy / (wall_s * cores as f64)).clamp(0.0, 100.0) as f32)
}

pub struct Sampler {
    snapshot: Arc<Mutex<Snapshot>>,
    stop: Arc<std::sync::atomic::AtomicBool>,
}

impl Sampler {
    pub fn spawn() -> Self {
        let snapshot = Arc::new(Mutex::new(Snapshot::default()));
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (s, st) = (snapshot.clone(), stop.clone());
        if let Err(e) = std::thread::Builder::new().name("rsoverlay-sysinfo".into()).spawn(move || imp::worker(s, st)) {
            tracing::warn!("sysinfo thread failed to start: {e}");
        }
        Self { snapshot, stop }
    }

    pub fn snapshot(&self) -> Snapshot {
        self.snapshot.lock().map(|s| *s).unwrap_or_default()
    }
}

impl Drop for Sampler {
    fn drop(&mut self) {
        self.stop.store(true, std::sync::atomic::Ordering::Relaxed);
    }
}

/// CPU busy % from two `(idle, kernel, user)` samples in 100 ns ticks.
/// Kernel time *includes* idle time on Windows, hence `kernel + user`
/// as the total.
pub fn cpu_pct(prev: (u64, u64, u64), now: (u64, u64, u64)) -> Option<f32> {
    let idle = now.0.checked_sub(prev.0)?;
    let total = now.1.checked_sub(prev.1)? + now.2.checked_sub(prev.2)?;
    if total == 0 {
        return None;
    }
    Some((100.0 * (1.0 - idle as f64 / total as f64)).clamp(0.0, 100.0) as f32)
}

/// Bytes → "12.3 GB" (1024-based, one decimal).
pub fn format_bytes(b: u64) -> String {
    const GB: f64 = (1u64 << 30) as f64;
    const MB: f64 = (1u64 << 20) as f64;
    let b = b as f64;
    if b >= GB {
        format!("{:.1} GB", b / GB)
    } else {
        format!("{:.0} MB", b / MB)
    }
}

#[cfg(windows)]
mod imp {
    use super::{cpu_pct, Snapshot, INTERVAL};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};
    use windows::core::{w, PCWSTR};
    use windows::Win32::Foundation::FILETIME;
    use super::{own_cpu_pct, Own};
    use windows::core::ComInterface;
    use windows::Win32::Graphics::Dxgi::{
        CreateDXGIFactory1, IDXGIAdapter3, IDXGIFactory1, DXGI_ADAPTER_DESC1, DXGI_ADAPTER_FLAG_SOFTWARE,
        DXGI_MEMORY_SEGMENT_GROUP_LOCAL, DXGI_QUERY_VIDEO_MEMORY_INFO,
    };
    use windows::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX};
    use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};
    use windows::Win32::System::Performance::{
        PdhAddEnglishCounterW, PdhCloseQuery, PdhCollectQueryData, PdhGetFormattedCounterArrayW, PdhOpenQueryW,
        PDH_CSTATUS_VALID_DATA, PDH_FMT_COUNTERVALUE_ITEM_W, PDH_FMT_DOUBLE, PDH_MORE_DATA,
    };
    use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    use windows::Win32::System::Threading::GetSystemTimes;

    pub(super) fn worker(shared: Arc<Mutex<Snapshot>>, stop: Arc<AtomicBool>) {
        let pdh = Pdh::open();
        let core_pdh = CorePdh::open();
        let vram_total = largest_dedicated_vram();
        let adapter3 = largest_adapter3();
        let temp = adapter3.as_ref().and_then(|a| {
            let mut d = DXGI_ADAPTER_DESC1::default();
            unsafe { a.GetDesc1(&mut d) }.ok()?;
            crate::gputemp::GpuTemp::open(d.AdapterLuid)
        });
        let cores = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1);
        let mut prev_own = own_ticks();
        let mut prev_wall = std::time::Instant::now();
        let mut prev = system_times();
        // First reading after 250 ms so the card isn't blank for a full
        // interval; steady-state cadence after that.
        let mut wait = std::time::Duration::from_millis(250);
        while !stop.load(Ordering::Relaxed) {
            std::thread::sleep(wait);
            wait = INTERVAL;
            let now = system_times();
            let mut snap = Snapshot {
                cpu_pct: prev.zip(now).and_then(|(p, n)| cpu_pct(p, n)),
                vram_total,
                gpu_temp: temp.as_ref().and_then(|t| t.read()),
                ..Default::default()
            };
            prev = now;
            let mut ms = MEMORYSTATUSEX { dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
            if unsafe { GlobalMemoryStatusEx(&mut ms) }.is_ok() {
                snap.ram_total = ms.ullTotalPhys;
                snap.ram_used = ms.ullTotalPhys - ms.ullAvailPhys;
            }
            if let Some(p) = &pdh {
                if unsafe { PdhCollectQueryData(p.query) } == 0 {
                    snap.gpu_pct = sum_counter(p.gpu).map(|v| v.clamp(0.0, 100.0) as f32);
                    snap.vram_used = sum_counter(p.vram).map(|v| v as u64);
                }
            }
            if let Some(c) = &core_pdh {
                if unsafe { PdhCollectQueryData(c.query) } == 0 {
                    snap.cpu_max_core_pct = max_counter(c.cores).map(|v| v.clamp(0.0, 100.0) as f32);
                }
            }
            // Our own footprint.
            let now_own = own_ticks();
            let wall = prev_wall.elapsed().as_secs_f64();
            prev_wall = std::time::Instant::now();
            snap.own = Own {
                cpu_pct: prev_own.zip(now_own).and_then(|(p, n)| own_cpu_pct(p, n, wall, cores)),
                ram: own_working_set(),
                vram: adapter3.as_ref().and_then(|a| unsafe {
                    let mut info = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
                    a.QueryVideoMemoryInfo(0, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, &mut info).ok()?;
                    Some(info.CurrentUsage)
                }),
            };
            prev_own = now_own;
            if let Ok(mut s) = shared.lock() {
                *s = snap;
            }
        }
    }

    fn own_ticks() -> Option<u64> {
        let (mut c, mut e, mut k, mut u) = (FILETIME::default(), FILETIME::default(), FILETIME::default(), FILETIME::default());
        unsafe { GetProcessTimes(GetCurrentProcess(), &mut c, &mut e, &mut k, &mut u) }.ok()?;
        let t = |f: FILETIME| (u64::from(f.dwHighDateTime) << 32) | u64::from(f.dwLowDateTime);
        Some(t(k) + t(u))
    }

    fn own_working_set() -> u64 {
        let mut pmc = PROCESS_MEMORY_COUNTERS_EX { cb: std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32, ..Default::default() };
        let ok = unsafe {
            GetProcessMemoryInfo(GetCurrentProcess(), &mut pmc as *mut _ as *mut PROCESS_MEMORY_COUNTERS, pmc.cb).is_ok()
        };
        if ok {
            pmc.WorkingSetSize as u64
        } else {
            0
        }
    }

    /// The adapter we render on (largest dedicated VRAM), as IDXGIAdapter3
    /// for per-process video-memory queries.
    fn largest_adapter3() -> Option<IDXGIAdapter3> {
        unsafe {
            let f: IDXGIFactory1 = CreateDXGIFactory1().ok()?;
            let mut best: Option<(usize, IDXGIAdapter3)> = None;
            let mut i = 0;
            while let Ok(a) = f.EnumAdapters1(i) {
                i += 1;
                let mut d = DXGI_ADAPTER_DESC1::default();
                if a.GetDesc1(&mut d).is_err() || d.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0 {
                    continue;
                }
                if best.as_ref().is_none_or(|(m, _)| d.DedicatedVideoMemory > *m) {
                    if let Ok(a3) = a.cast::<IDXGIAdapter3>() {
                        best = Some((d.DedicatedVideoMemory, a3));
                    }
                }
            }
            best.map(|(_, a)| a)
        }
    }

    fn system_times() -> Option<(u64, u64, u64)> {
        let (mut i, mut k, mut u) = (FILETIME::default(), FILETIME::default(), FILETIME::default());
        unsafe { GetSystemTimes(Some(&mut i), Some(&mut k), Some(&mut u)) }.ok()?;
        let t = |f: FILETIME| (u64::from(f.dwHighDateTime) << 32) | u64::from(f.dwLowDateTime);
        Some((t(i), t(k), t(u)))
    }

    struct Pdh {
        query: isize,
        gpu: isize,
        vram: isize,
    }

    impl Pdh {
        fn open() -> Option<Self> {
            unsafe {
                let mut query = 0isize;
                if PdhOpenQueryW(PCWSTR::null(), 0, &mut query) != 0 {
                    return None;
                }
                let add = |path: PCWSTR| {
                    let mut c = 0isize;
                    (PdhAddEnglishCounterW(query, path, 0, &mut c) == 0).then_some(c)
                };
                let gpu = add(w!("\\GPU Engine(*engtype_3D)\\Utilization Percentage"));
                let vram = add(w!("\\GPU Adapter Memory(*)\\Dedicated Usage"));
                let (Some(gpu), Some(vram)) = (gpu, vram) else {
                    tracing::info!("sysinfo: GPU PDH counters unavailable; GPU/VRAM hidden");
                    PdhCloseQuery(query);
                    return None;
                };
                // Rate counters need a baseline sample before the first read.
                PdhCollectQueryData(query);
                Some(Self { query, gpu, vram })
            }
        }
    }

    /// Per-core CPU load, in its own query so a missing GPU counter can't
    /// take it down (and vice versa).
    struct CorePdh {
        query: isize,
        cores: isize,
    }

    impl CorePdh {
        fn open() -> Option<Self> {
            unsafe {
                let mut query = 0isize;
                if PdhOpenQueryW(PCWSTR::null(), 0, &mut query) != 0 {
                    return None;
                }
                // "Processor Information" covers every processor group
                // (the plain "Processor" object stops at 64 cores).
                let mut cores = 0isize;
                if PdhAddEnglishCounterW(query, w!("\\Processor Information(*)\\% Processor Time"), 0, &mut cores) != 0 {
                    tracing::info!("sysinfo: per-core CPU counter unavailable");
                    PdhCloseQuery(query);
                    return None;
                }
                PdhCollectQueryData(query);
                Some(Self { query, cores })
            }
        }
    }

    impl Drop for CorePdh {
        fn drop(&mut self) {
            unsafe {
                PdhCloseQuery(self.query);
            }
        }
    }

    /// Largest wildcard instance of a counter. For per-core load the
    /// "_Total" instances are averages, so they never exceed the busiest
    /// core and can stay in.
    fn max_counter(counter: isize) -> Option<f64> {
        fold_counter(counter, f64::NEG_INFINITY, f64::max).filter(|v| v.is_finite())
    }

    impl Drop for Pdh {
        fn drop(&mut self) {
            unsafe {
                PdhCloseQuery(self.query);
            }
        }
    }

    /// Sum every wildcard instance of a counter.
    fn sum_counter(counter: isize) -> Option<f64> {
        fold_counter(counter, 0.0, |a, b| a + b)
    }

    /// Fold every valid wildcard instance of a counter (two-call
    /// size/fill). O(instances).
    fn fold_counter(counter: isize, init: f64, f: impl Fn(f64, f64) -> f64) -> Option<f64> {
        unsafe {
            let (mut bytes, mut count) = (0u32, 0u32);
            if PdhGetFormattedCounterArrayW(counter, PDH_FMT_DOUBLE, &mut bytes, &mut count, None) != PDH_MORE_DATA {
                return None;
            }
            // u64-aligned backing store: items hold f64s, and PDH packs
            // the instance-name strings after the item array.
            let mut buf = vec![0u64; (bytes as usize).div_ceil(8)];
            let items = buf.as_mut_ptr() as *mut PDH_FMT_COUNTERVALUE_ITEM_W;
            if PdhGetFormattedCounterArrayW(counter, PDH_FMT_DOUBLE, &mut bytes, &mut count, Some(items)) != 0 {
                return None;
            }
            // SAFETY: PDH wrote `count` items at the start of `buf`, which
            // is u64-aligned and `bytes` long (checked by the fill call).
            let items = std::slice::from_raw_parts(items, count as usize);
            Some(
                items
                    .iter()
                    .filter(|it| it.FmtValue.CStatus == PDH_CSTATUS_VALID_DATA)
                    .map(|it| it.FmtValue.Anonymous.doubleValue)
                    .fold(init, f),
            )
        }
    }

    /// Dedicated VRAM of the biggest hardware adapter (the one games run
    /// on in every hybrid-graphics setup we care about).
    fn largest_dedicated_vram() -> Option<u64> {
        unsafe {
            let f: IDXGIFactory1 = CreateDXGIFactory1().ok()?;
            let mut best = None;
            let mut i = 0;
            while let Ok(a) = f.EnumAdapters1(i) {
                i += 1;
                let mut d = DXGI_ADAPTER_DESC1::default();
                if a.GetDesc1(&mut d).is_err() || d.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0 {
                    continue;
                }
                best = best.max(Some(d.DedicatedVideoMemory as u64));
            }
            best.filter(|&b| b > 0)
        }
    }
}

/// Linux: CPU, RAM and our own footprint from `/proc`; the GPU's load and
/// video memory from amdgpu's sysfs files or NVML (see `gpu.rs`).
#[cfg(not(windows))]
mod imp {
    use super::{cpu_pct, own_cpu_pct, proc, Own, Snapshot, INTERVAL};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};

    pub(super) fn worker(shared: Arc<Mutex<Snapshot>>, stop: Arc<AtomicBool>) {
        let cores = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1);
        let read = |p: &str| std::fs::read_to_string(p).ok();
        let mut prev = read("/proc/stat").and_then(|t| proc::cpu_times(&t));
        let mut prev_own = read("/proc/self/stat").and_then(|t| proc::own_ticks(&t));
        let mut prev_wall = std::time::Instant::now();
        let mut wait = std::time::Duration::from_millis(250);
        #[cfg(target_os = "linux")]
        let gpu = crate::gpu::Gpu::new();
        while !stop.load(Ordering::Relaxed) {
            std::thread::sleep(wait);
            wait = INTERVAL;
            let stat = read("/proc/stat");
            let now = stat.as_deref().and_then(proc::cpu_times);
            let mut snap = Snapshot { cpu_pct: prev.zip(now).and_then(|(p, n)| cpu_pct(p, n)), ..Default::default() };
            prev = now;
            if let Some((used, total)) = read("/proc/meminfo").and_then(|t| proc::memory(&t)) {
                snap.ram_used = used;
                snap.ram_total = total;
            }
            let now_own = read("/proc/self/stat").and_then(|t| proc::own_ticks(&t));
            let wall = prev_wall.elapsed().as_secs_f64();
            prev_wall = std::time::Instant::now();
            snap.own = Own {
                cpu_pct: prev_own.zip(now_own).and_then(|(p, n)| own_cpu_pct(p, n, wall, cores)),
                ram: read("/proc/self/statm").and_then(|t| proc::resident_bytes(&t)).unwrap_or(0),
                vram: None,
            };
            prev_own = now_own;
            #[cfg(target_os = "linux")]
            if let Some(g) = gpu.read() {
                snap.gpu_pct = g.busy_pct;
                snap.vram_used = g.vram_used;
                snap.vram_total = g.vram_total;
                snap.gpu_temp = g.temp;
            }
            if let Ok(mut s) = shared.lock() {
                *s = snap;
            }
        }
    }
}

/// Parsers for the `/proc` files the Linux sampler reads. Pure, so they
/// are tested on every platform.
#[cfg_attr(windows, allow(dead_code))]
mod proc {
    /// Kernel clock ticks per second (`USER_HZ`: 100 on every Linux
    /// that matters).
    const USER_HZ: u64 = 100;

    /// `(idle, kernel, user)` of the whole machine from `/proc/stat`'s
    /// first line, in the shape [`super::cpu_pct`] wants (kernel includes
    /// idle): idle = idle + iowait, kernel = system + idle + iowait + irq
    /// + softirq, user = user + nice.
    pub fn cpu_times(stat: &str) -> Option<(u64, u64, u64)> {
        let line = stat.lines().next()?.strip_prefix("cpu ")?;
        let f: Vec<u64> = line.split_whitespace().map(|n| n.parse().ok()).collect::<Option<_>>()?;
        let at = |i: usize| f.get(i).copied().unwrap_or(0);
        let (user, nice, system, idle, iowait, irq, softirq) = (at(0), at(1), at(2), at(3), at(4), at(5), at(6));
        Some((idle + iowait, system + idle + iowait + irq + softirq, user + nice))
    }

    /// `(used, total)` bytes from `/proc/meminfo` (used = total - available).
    pub fn memory(meminfo: &str) -> Option<(u64, u64)> {
        let kb = |key: &str| -> Option<u64> {
            let rest = meminfo.lines().find_map(|l| l.strip_prefix(key))?;
            rest.trim().strip_suffix("kB")?.trim().parse::<u64>().ok().map(|k| k * 1024)
        };
        let (total, avail) = (kb("MemTotal:")?, kb("MemAvailable:")?);
        Some((total.saturating_sub(avail), total))
    }

    /// Our own CPU time (user + system) from `/proc/self/stat`, in the
    /// 100 ns ticks [`super::own_cpu_pct`] wants. The command name is in
    /// parentheses and may contain spaces, so fields count from the last `)`.
    pub fn own_ticks(stat: &str) -> Option<u64> {
        let after = &stat[stat.rfind(')')? + 1..];
        let f: Vec<&str> = after.split_whitespace().collect();
        // After the name: state is field 3, utime 14, stime 15 (1-based).
        let (utime, stime): (u64, u64) = (f.get(11)?.parse().ok()?, f.get(12)?.parse().ok()?);
        Some((utime + stime) * (10_000_000 / USER_HZ))
    }

    /// Resident set size in bytes from `/proc/self/statm` (pages: 4 KiB).
    pub fn resident_bytes(statm: &str) -> Option<u64> {
        statm.split_whitespace().nth(1)?.parse::<u64>().ok().map(|p| p * 4096)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn proc_files_parse() {
        let stat = "cpu  100 10 50 800 40 5 5 0 0 0
cpu0 1 1 1 1 1 1 1 0 0 0
";
        assert_eq!(proc::cpu_times(stat), Some((840, 900, 110)));
        assert_eq!(proc::cpu_times("intr 1 2 3"), None);
        // Busy share between two samples: (900-840) kernel-without-idle + user.
        assert_eq!(cpu_pct((0, 0, 0), (840, 900, 110)), Some((100.0 * (1.0 - 840.0 / 1010.0)) as f32));

        let mem = "MemTotal:       16000000 kB
MemFree:  1000 kB
MemAvailable:    4000000 kB
";
        assert_eq!(proc::memory(mem), Some((12_000_000 * 1024, 16_000_000 * 1024)));
        assert_eq!(proc::memory("MemTotal: 1 kB"), None);

        // The command name may hold spaces and parentheses.
        let own = "123 (my (odd) app) S 1 123 123 0 -1 4194304 100 0 0 0 250 50 0 0 20 0 8 0 1000 1 2";
        assert_eq!(proc::own_ticks(own), Some(300 * 100_000));
        assert_eq!(proc::own_ticks("garbage"), None);
        assert_eq!(proc::resident_bytes("5000 2500 100 1 0 300 0"), Some(2500 * 4096));
    }

    #[test]
    fn cpu_from_deltas() {
        // 1000 ticks elapsed (kernel 600 incl. idle 250, user 400): busy 75 %.
        assert_eq!(cpu_pct((0, 0, 0), (250, 600, 400)), Some(75.0));
        assert_eq!(cpu_pct((5, 5, 5), (5, 5, 5)), None);
        // Counter went backwards (shouldn't happen) → no reading, no panic.
        assert_eq!(cpu_pct((10, 10, 10), (5, 5, 5)), None);
    }

    #[test]
    fn own_cpu_normalised_to_whole_machine() {
        // 0.1 s of CPU over 1 s wall on 8 cores = 1.25 % of the machine.
        assert!((own_cpu_pct(0, 1_000_000, 1.0, 8).unwrap() - 1.25).abs() < 1e-4);
        assert_eq!(own_cpu_pct(5, 1, 1.0, 8), None);
        assert_eq!(own_cpu_pct(0, 1, 0.0, 8), None);
    }

    #[test]
    fn bytes_format() {
        assert_eq!(format_bytes(512 << 20), "512 MB");
        assert_eq!(format_bytes(16 << 30), "16.0 GB");
        assert_eq!(format_bytes((3 << 30) / 2), "1.5 GB");
    }

    /// `cargo test -p rsoverlay-sysinfo -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn live_snapshot() {
        let s = Sampler::spawn();
        std::thread::sleep(INTERVAL * 2 + Duration::from_millis(300));
        let snap = s.snapshot();
        println!("{snap:#?}");
        assert!(snap.ram_total > 0);
        assert!(snap.cpu_pct.is_some());
        let (avg, max) = (snap.cpu_pct.unwrap(), snap.cpu_max_core_pct.expect("per-core counter"));
        assert!(max + 0.5 >= avg, "busiest core {max} can't be below the average {avg}");
    }
}
