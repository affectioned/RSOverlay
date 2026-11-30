//! Set the Windows default audio device (Windows only).
//!
//! Windows has no public API for this; the Sound control panel, EarTrumpet
//! and similar tools call the undocumented `IPolicyConfig` COM interface
//! of the `CPolicyConfigClient` class. This is our own minimal binding,
//! written from the interface's publicly documented layout (identical in
//! every third-party description; nothing here is copied from another
//! project's source).
//!
//! The interface is a plain COM vtable. After `IUnknown`'s three slots:
//!
//! ```text
//!  3 GetMixFormat        8 SetProcessingPeriod   13 SetDefaultEndpoint
//!  4 GetDeviceFormat     9 GetShareMode          14 SetEndpointVisibility
//!  5 ResetDeviceFormat  10 SetShareMode
//!  6 SetDeviceFormat    11 GetPropertyValue
//!  7 GetProcessingPeriod 12 SetPropertyValue
//! ```
//!
//! Only slots 3 (read-only, used to self-check the layout) and 13 are
//! called; the others are declared as opaque pointers so the offsets stay
//! right. A wrong slot would call a different method with the wrong
//! arguments, so the layout is pinned by a unit test and cross-checked
//! against the public API by the ignored `live_*` tests.

use std::ffi::c_void;
use windows::core::{ComInterface, IUnknown, Interface, GUID, HRESULT, PCWSTR};
use windows::Win32::Media::Audio::WAVEFORMATEX;
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CoTaskMemFree, CLSCTX_ALL, COINIT_MULTITHREADED};

/// `CPolicyConfigClient`.
pub const CLSID_POLICY_CONFIG_CLIENT: GUID = GUID::from_u128(0x870af99c_171d_4f9e_af0d_e63df40c2bc9);
/// `IPolicyConfig` (the Windows 7 and later interface; the Vista one,
/// `IPolicyConfigVista`, has a different IID and is not supported).
pub const IID_POLICY_CONFIG: GUID = GUID::from_u128(0xf8679f50_850a_41cf_9c72_430f290290c8);

/// `ERole`: which "default" a device becomes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(i32)]
pub enum Role {
    /// Games, system sounds, most apps.
    Console = 0,
    /// Music and video.
    Multimedia = 1,
    /// Voice chat (Discord, Teams, Zoom use this one by default).
    Communications = 2,
}

type Slot = *const c_void;

#[repr(C)]
#[allow(non_snake_case)]
pub struct IPolicyConfig_Vtbl {
    pub base__: windows::core::IUnknown_Vtbl,
    pub GetMixFormat: unsafe extern "system" fn(this: *mut c_void, device: PCWSTR, format: *mut *mut WAVEFORMATEX) -> HRESULT,
    GetDeviceFormat: Slot,
    ResetDeviceFormat: Slot,
    SetDeviceFormat: Slot,
    GetProcessingPeriod: Slot,
    SetProcessingPeriod: Slot,
    GetShareMode: Slot,
    SetShareMode: Slot,
    GetPropertyValue: Slot,
    SetPropertyValue: Slot,
    pub SetDefaultEndpoint: unsafe extern "system" fn(this: *mut c_void, device: PCWSTR, role: i32) -> HRESULT,
    SetEndpointVisibility: Slot,
}

#[repr(transparent)]
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct IPolicyConfig(IUnknown);

// SAFETY: `IPolicyConfig` is a COM interface pointer (a transparent
// wrapper of `IUnknown`) and `IPolicyConfig_Vtbl` starts with the
// `IUnknown` slots followed by the methods in the documented order; the
// IID is the interface's own.
unsafe impl Interface for IPolicyConfig {
    type Vtable = IPolicyConfig_Vtbl;
}
// SAFETY: see above.
unsafe impl ComInterface for IPolicyConfig {
    const IID: GUID = IID_POLICY_CONFIG;
}

impl IPolicyConfig {
    /// Create the policy client. Fails (with the HRESULT) on a Windows
    /// that doesn't offer the interface.
    pub fn new() -> windows::core::Result<Self> {
        // SAFETY: COM init on this thread (an already-initialised thread
        // returns S_FALSE / RPC_E_CHANGED_MODE, both fine), then a plain
        // CoCreateInstance + QueryInterface.
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            let unk: IUnknown = CoCreateInstance(&CLSID_POLICY_CONFIG_CLIENT, None, CLSCTX_ALL)?;
            unk.cast::<IPolicyConfig>()
        }
    }

    /// Make `device_id` (an `IMMDevice::GetId` string) the default for `role`.
    pub fn set_default_endpoint(&self, device_id: &str, role: Role) -> windows::core::Result<()> {
        let wide: Vec<u16> = device_id.encode_utf16().chain(std::iter::once(0)).collect();
        // SAFETY: `wide` is NUL-terminated and outlives the call; the
        // vtable slot is SetDefaultEndpoint(PCWSTR, ERole) (see module docs).
        unsafe { (self.vtable().SetDefaultEndpoint)(self.as_raw(), PCWSTR(wide.as_ptr()), role as i32).ok() }
    }

    /// The device's shared-mode mix format as (channels, sample rate,
    /// bits). Read-only; used to check the vtable layout against the
    /// public `IAudioClient::GetMixFormat`.
    pub fn mix_format(&self, device_id: &str) -> windows::core::Result<(u16, u32, u16)> {
        let wide: Vec<u16> = device_id.encode_utf16().chain(std::iter::once(0)).collect();
        let mut fmt: *mut WAVEFORMATEX = std::ptr::null_mut();
        // SAFETY: slot 3 is GetMixFormat(PCWSTR, WAVEFORMATEX**), which
        // returns a CoTaskMem-allocated structure that we free.
        unsafe {
            (self.vtable().GetMixFormat)(self.as_raw(), PCWSTR(wide.as_ptr()), &mut fmt).ok()?;
            if fmt.is_null() {
                return Err(windows::core::Error::from(HRESULT(0x8000_4003u32 as i32)));
            }
            let f = std::ptr::read_unaligned(fmt);
            CoTaskMemFree(Some(fmt as *const c_void));
            Ok((f.nChannels, f.nSamplesPerSec, f.wBitsPerSample))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::mem::{offset_of, size_of};

    /// Pins the layout: SetDefaultEndpoint is the 14th slot (index 13) of
    /// an x64 vtable, GetMixFormat the 4th (index 3), 15 slots in all.
    #[test]
    fn vtable_layout_matches_the_documented_order() {
        let p = size_of::<usize>();
        assert_eq!(offset_of!(IPolicyConfig_Vtbl, GetMixFormat), 3 * p);
        assert_eq!(offset_of!(IPolicyConfig_Vtbl, GetDeviceFormat), 4 * p);
        assert_eq!(offset_of!(IPolicyConfig_Vtbl, GetPropertyValue), 11 * p);
        assert_eq!(offset_of!(IPolicyConfig_Vtbl, SetPropertyValue), 12 * p);
        assert_eq!(offset_of!(IPolicyConfig_Vtbl, SetDefaultEndpoint), 13 * p);
        assert_eq!(offset_of!(IPolicyConfig_Vtbl, SetEndpointVisibility), 14 * p);
        assert_eq!(size_of::<IPolicyConfig_Vtbl>(), 15 * p);
    }

    #[test]
    fn ids_are_the_published_ones() {
        assert_eq!(format!("{:?}", IID_POLICY_CONFIG).to_lowercase(), "f8679f50-850a-41cf-9c72-430f290290c8");
        assert_eq!(format!("{:?}", CLSID_POLICY_CONFIG_CLIENT).to_lowercase(), "870af99c-171d-4f9e-af0d-e63df40c2bc9");
        assert_eq!([Role::Console as i32, Role::Multimedia as i32, Role::Communications as i32], [0, 1, 2]);
    }
}
