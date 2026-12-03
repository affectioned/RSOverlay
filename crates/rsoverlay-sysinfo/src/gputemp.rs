//! The GPU's temperature on Windows, from the display driver through
//! `D3DKMTQueryAdapterInfo` (user mode, any vendor, what Task Manager
//! reads). Declared here: it's a handful of plain structs.

use windows::Win32::Foundation::LUID;

#[repr(C)]
struct OpenFromLuid {
    luid: LUID,
    adapter: u32,
}

#[repr(C)]
struct QueryAdapterInfo {
    adapter: u32,
    kind: u32,
    data: *mut PerfData,
    size: u32,
}

/// D3DKMT_ADAPTER_PERFDATA.
#[repr(C)]
#[derive(Default)]
struct PerfData {
    physical_adapter: u32,
    memory_frequency: u64,
    max_memory_frequency: u64,
    max_memory_frequency_oc: u64,
    memory_bandwidth: u64,
    pcie_bandwidth: u64,
    fan_rpm: u32,
    power: u32,
    /// Tenths of a degree Celsius.
    temperature: u32,
    power_state_override: u8,
}

const _: () = assert!(std::mem::size_of::<PerfData>() == 64);
const KMTQAITYPE_ADAPTERPERFDATA: u32 = 62;

#[link(name = "gdi32")]
extern "system" {
    fn D3DKMTOpenAdapterFromLuid(a: *mut OpenFromLuid) -> i32;
    fn D3DKMTQueryAdapterInfo(a: *const QueryAdapterInfo) -> i32;
    fn D3DKMTCloseAdapter(a: *const u32) -> i32;
}

pub(crate) struct GpuTemp(u32);

impl GpuTemp {
    pub(crate) fn open(luid: LUID) -> Option<Self> {
        let mut o = OpenFromLuid { luid, adapter: 0 };
        // SAFETY: a valid in/out struct; the handle is closed in Drop.
        (unsafe { D3DKMTOpenAdapterFromLuid(&mut o) } == 0).then_some(Self(o.adapter))
    }

    /// °C; `None` when the driver doesn't say.
    pub(crate) fn read(&self) -> Option<f32> {
        let mut d = PerfData::default();
        let q = QueryAdapterInfo { adapter: self.0, kind: KMTQAITYPE_ADAPTERPERFDATA, data: &mut d, size: std::mem::size_of::<PerfData>() as u32 };
        // SAFETY: `data` points at a PerfData of the stated size.
        let ok = unsafe { D3DKMTQueryAdapterInfo(&q) } == 0;
        let t = d.temperature as f32 / 10.0;
        (ok && (1.0..150.0).contains(&t)).then_some(t)
    }
}

impl Drop for GpuTemp {
    fn drop(&mut self) {
        // SAFETY: our own handle, closed once.
        unsafe {
            D3DKMTCloseAdapter(&self.0);
        }
    }
}

#[cfg(test)]
mod tests {
    /// Reads this PC's real sensor; no GPU or no reading is fine (CI).
    #[test]
    fn a_reading_is_plausible() {
        let s = crate::Sampler::spawn();
        std::thread::sleep(std::time::Duration::from_millis(1500));
        let t = s.snapshot().gpu_temp;
        println!("GPU temperature: {t:?}");
        assert!(t.is_none_or(|t| (1.0..150.0).contains(&t)));
    }
}
