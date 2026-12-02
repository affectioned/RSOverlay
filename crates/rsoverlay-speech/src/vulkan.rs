//! Keeps a missing Vulkan from breaking the app. The exe delay-loads
//! `vulkan-1.dll` (see the app and speech build.rs), so a PC without it still
//! starts. ggml-vulkan initialises Vulkan as soon as Whisper touches
//! ggml, even for a CPU context, and calling into a delay-loaded DLL that
//! isn't there raises an SEH exception. This failure hook answers those
//! calls with stubs that make ggml see "Vulkan 1.0 only": it declines the
//! backend by itself and Whisper runs on the CPU.

/// Is there a Vulkan loader on this PC?
#[cfg(windows)]
pub fn loader_present() -> bool {
    use std::sync::OnceLock;
    static PRESENT: OnceLock<bool> = OnceLock::new();
    *PRESENT.get_or_init(|| {
        // Keep the hook linked in.
        std::hint::black_box(&win::__pfnDliFailureHook2);
        let name: Vec<u16> = "vulkan-1.dll".encode_utf16().chain([0]).collect();
        // Stays loaded (the delay loader would load it right after anyway).
        !unsafe { win::LoadLibraryW(name.as_ptr()) }.is_null()
    })
}

/// Linux: whisper.cpp's Vulkan backend links `libvulkan.so.1` itself, so
/// this is true whenever the program started; the check is for honesty in
/// the "no Vulkan driver" message and costs one dlopen.
#[cfg(all(target_os = "linux", whisper_vulkan))]
pub fn loader_present() -> bool {
    use std::sync::OnceLock;
    static PRESENT: OnceLock<bool> = OnceLock::new();
    *PRESENT.get_or_init(|| {
        // SAFETY: a plain dlopen of the loader; the handle is kept (it is
        // already mapped, ggml-vulkan links it).
        !unsafe { libc::dlopen(c"libvulkan.so.1".as_ptr(), libc::RTLD_LAZY) }.is_null()
    })
}

/// Builds without whisper.cpp's Vulkan backend run on the CPU only.
#[cfg(not(any(windows, all(target_os = "linux", whisper_vulkan))))]
pub fn loader_present() -> bool {
    false
}

#[cfg(windows)]
#[allow(non_upper_case_globals, non_snake_case)]
mod win {
    use std::ffi::{c_char, c_void, CStr};

    extern "system" {
        pub fn LoadLibraryW(name: *const u16) -> *mut c_void;
        fn GetModuleHandleW(name: *const u16) -> *mut c_void;
    }

    // delayimp.h: DelayLoadInfo / DelayLoadProc.
    #[repr(C)]
    struct DelayLoadProc {
        by_name: i32,
        name: *const c_char,
    }
    #[repr(C)]
    pub struct DelayLoadInfo {
        cb: u32,
        pidd: *const c_void,
        ppfn: *mut *const c_void,
        dll: *const c_char,
        proc_: DelayLoadProc,
        hmod: *mut c_void,
        pfn: *const c_void,
        last_error: u32,
    }

    const DLI_FAIL_LOAD_LIB: u32 = 4;
    const DLI_FAIL_GET_PROC: u32 = 5;
    const VK_API_VERSION_1_0: u32 = 1 << 22;
    const VK_ERROR_INITIALIZATION_FAILED: i32 = -3;

    type Hook = unsafe extern "system" fn(u32, *const DelayLoadInfo) -> *const c_void;

    /// The delay-load helper (delayimp.lib) calls this when a delay-loaded
    /// DLL or one of its functions can't be found.
    #[no_mangle]
    pub static __pfnDliFailureHook2: Hook = failure_hook;

    unsafe extern "system" fn failure_hook(notify: u32, info: *const DelayLoadInfo) -> *const c_void {
        let info = &*info;
        if info.dll.is_null() || !CStr::from_ptr(info.dll).to_bytes().eq_ignore_ascii_case(b"vulkan-1.dll") {
            return std::ptr::null();
        }
        match notify {
            // Any module will do: every function lookup then fails below.
            DLI_FAIL_LOAD_LIB => GetModuleHandleW(std::ptr::null()) as *const c_void,
            DLI_FAIL_GET_PROC => {
                if info.proc_.by_name != 0 && CStr::from_ptr(info.proc_.name).to_bytes() == b"vkGetInstanceProcAddr" {
                    stub_get_instance_proc_addr as *const c_void
                } else {
                    stub_fail as *const c_void
                }
            }
            _ => std::ptr::null(),
        }
    }

    unsafe extern "system" fn stub_get_instance_proc_addr(_instance: *mut c_void, name: *const c_char) -> *const c_void {
        if CStr::from_ptr(name).to_bytes() == b"vkEnumerateInstanceVersion" {
            stub_enumerate_instance_version as *const c_void
        } else {
            std::ptr::null()
        }
    }

    // "Vulkan 1.0": ggml requires 1.2 and gives up cleanly.
    unsafe extern "system" fn stub_enumerate_instance_version(version: *mut u32) -> i32 {
        *version = VK_API_VERSION_1_0;
        0
    }

    unsafe extern "system" fn stub_fail() -> i32 {
        VK_ERROR_INITIALIZATION_FAILED
    }
}
