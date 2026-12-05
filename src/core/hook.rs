//! Process-level Detour hooks for enforcing classic Win32 appearance and menus.

use crate::core::iat;
use core::slice;
use retour::RawDetour;
use std::ffi::c_void;
use std::sync::OnceLock;
use windows::Wdk::Foundation::OBJECT_ATTRIBUTES;
use windows::Win32::Foundation::{
    CLASS_E_CLASSNOTAVAILABLE, E_FAIL, FALSE, HANDLE, HMODULE, LPARAM, LRESULT, NTSTATUS,
    STATUS_ACCESS_DENIED, TRUE, WPARAM,
};
use windows::Win32::Graphics::Dwm::{DWMWA_TRANSITIONS_FORCEDISABLED, DwmSetWindowAttribute};
use windows::Win32::System::LibraryLoader::{
    GetModuleHandleW, GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::WindowsAndMessaging::{
    CWPSTRUCT, CallNextHookEx, HHOOK, HMENU, MENUITEMINFOW, MFT_OWNERDRAW, MIIM_FTYPE,
    SM_CYFIXEDFRAME, SetWindowsHookExW, UnhookWindowsHookEx, WH_CALLWNDPROC, WM_CREATE,
};
use windows::core::{BOOL, Error, GUID, HRESULT, PCSTR, PCWSTR, Result, s, w};

const CLSID_SEARCH_BOX_IMMERSIVE: GUID = GUID::from_u128(0x1d64_637d_31e9_4b06_9124_e83f_b178_ac6e);
static CLSID_SEARCH_BOX_CLASSIC: GUID = GUID::from_u128(0x64bc_32b5_4eec_4de7_972d_bd8b_d032_4537);
const CLSID_IMMERSIVE_CONTEXT_MENU: GUID =
    GUID::from_u128(0x86ca_1aa0_34aa_4e8b_a509_50c9_05ba_e2a2);
const CLSID_MODERN_MENU_HOST: GUID = GUID::from_u128(0xd4de_470a_8d76_4700_9190_671a_56f2_2a57);

type FnNtOpenSection = unsafe extern "system" fn(
    section_handle: *mut HANDLE,
    desired_access: u32,
    object_attributes: *const OBJECT_ATTRIBUTES,
) -> NTSTATUS;

type FnCoCreateInstance = unsafe extern "system" fn(
    rclsid: *const GUID,
    punk_outer: *mut c_void,
    dw_cls_context: u32,
    riid: *const GUID,
    ppv: *mut *mut c_void,
) -> HRESULT;

type FnCoGetClassObject = unsafe extern "system" fn(
    rclsid: *const GUID,
    dw_cls_context: u32,
    reserved: *const c_void,
    riid: *const GUID,
    ppv: *mut *mut c_void,
) -> HRESULT;

type FnMenuItemInfoW = unsafe extern "system" fn(HMENU, u32, BOOL, *const MENUITEMINFOW) -> BOOL;
type FnGetSystemMetricsForDpi = unsafe extern "system" fn(index: i32, dpi: u32) -> i32;

static HOOK_NT_OPEN_SECTION: OnceLock<RawDetour> = OnceLock::new();
static HOOK_CO_CREATE_INSTANCE: OnceLock<RawDetour> = OnceLock::new();
static HOOK_CO_GET_CLASS_OBJECT: OnceLock<RawDetour> = OnceLock::new();
static HOOK_SET_MENU_ITEM_INFO: OnceLock<RawDetour> = OnceLock::new();
static HOOK_INSERT_MENU_ITEM_INFO: OnceLock<RawDetour> = OnceLock::new();

static ORIG_GET_SYSTEM_METRICS_FOR_DPI: OnceLock<FnGetSystemMetricsForDpi> = OnceLock::new();

/// RAII guard that installs process-wide Detour hooks and thread-level DWM hooks.
#[derive(Debug, Default)]
pub struct HookGuard {
    dwm_hook: Option<HHOOK>,
}

impl Drop for HookGuard {
    fn drop(&mut self) {
        if let Some(hhook) = self.dwm_hook.take() {
            let _ = unsafe { UnhookWindowsHookEx(hhook) };
        }
    }
}

impl HookGuard {
    /// Installs all platform hooks (`NtOpenSection`, `CoCreateInstance`, `CoGetClassObject`,
    /// `SetMenuItemInfoW`, `InsertMenuItemW`, `GetSystemMetricsForDpi`, and DWM transitions).
    pub fn install() -> Result<Self> {
        install_detour(
            w!("ntdll.dll"),
            s!("NtOpenSection"),
            hooked_nt_open_section as *const (),
            &HOOK_NT_OPEN_SECTION,
        )?;
        install_detour(
            w!("user32.dll"),
            s!("SetMenuItemInfoW"),
            hooked_set_menu_item_info_w as *const (),
            &HOOK_SET_MENU_ITEM_INFO,
        )?;
        install_detour(
            w!("user32.dll"),
            s!("InsertMenuItemW"),
            hooked_insert_menu_item_w as *const (),
            &HOOK_INSERT_MENU_ITEM_INFO,
        )?;
        install_explorer_frame_metrics_iat_hook()?;
        install_detour(
            w!("combase.dll"),
            s!("CoCreateInstance"),
            hooked_co_create_instance as *const (),
            &HOOK_CO_CREATE_INSTANCE,
        )?;
        install_detour(
            w!("combase.dll"),
            s!("CoGetClassObject"),
            hooked_co_get_class_object as *const (),
            &HOOK_CO_GET_CLASS_OBJECT,
        )?;

        let dwm_hook = unsafe {
            SetWindowsHookExW(
                WH_CALLWNDPROC,
                Some(disable_dwm_transitions_hook),
                None,
                GetCurrentThreadId(),
            )?
        };

        Ok(Self {
            dwm_hook: Some(dwm_hook),
        })
    }
}

fn ensure_module_loaded(module: PCWSTR) -> Result<HMODULE> {
    unsafe {
        GetModuleHandleW(module)
            .or_else(|_| LoadLibraryExW(module, None, LOAD_LIBRARY_SEARCH_SYSTEM32))
    }
}

fn install_detour(
    module: PCWSTR,
    proc_name: PCSTR,
    detour_fn: *const (),
    slot: &OnceLock<RawDetour>,
) -> Result<()> {
    if slot.get().is_some() {
        return Ok(());
    }

    let handle = ensure_module_loaded(module)?;
    let proc_addr =
        unsafe { GetProcAddress(handle, proc_name) }.ok_or_else(Error::from_thread)? as *const ();

    let detour = unsafe { RawDetour::new(proc_addr, detour_fn) }
        .map_err(|err| Error::new(E_FAIL, format!("RawDetour::new failed: {err}")))?;

    slot.set(detour)
        .map_err(|_| Error::new(E_FAIL, "Detour slot already initialized"))?;
    if let Some(detour) = slot.get() {
        unsafe { detour.enable() }
            .map_err(|err| Error::new(E_FAIL, format!("RawDetour::enable failed: {err}")))?;
    }

    Ok(())
}

unsafe extern "system" fn disable_dwm_transitions_hook(
    hook_code: i32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if hook_code >= 0 {
        let cwp = unsafe { &*(lparam.0 as *const CWPSTRUCT) };
        if cwp.message == WM_CREATE {
            let _ = unsafe {
                DwmSetWindowAttribute(
                    cwp.hwnd,
                    DWMWA_TRANSITIONS_FORCEDISABLED,
                    std::ptr::from_ref(&TRUE).cast(),
                    size_of::<BOOL>() as u32,
                )
            };
        }
    }

    unsafe { CallNextHookEx(None, hook_code, wparam, lparam) }
}

unsafe extern "system" fn hooked_nt_open_section(
    section_handle: *mut HANDLE,
    desired_access: u32,
    object_attributes: *const OBJECT_ATTRIBUTES,
) -> NTSTATUS {
    unsafe {
        if let Some(obj_attr) = object_attributes.as_ref()
            && let Some(object_name) = obj_attr.ObjectName.as_ref()
            && !object_name.Buffer.is_null()
            && object_name.Length > 0
        {
            let len = (object_name.Length / 2) as usize;
            let slice = slice::from_raw_parts(object_name.Buffer.0, len);
            if slice.ends_with(w!("\\ThemeSection").as_wide()) {
                return STATUS_ACCESS_DENIED;
            }
        }

        if let Some(detour) = HOOK_NT_OPEN_SECTION.get() {
            let original: FnNtOpenSection = std::mem::transmute(detour.trampoline());
            return original(section_handle, desired_access, object_attributes);
        }

        STATUS_ACCESS_DENIED
    }
}

unsafe extern "system" fn hooked_co_create_instance(
    rclsid: *const GUID,
    punk_outer: *mut c_void,
    dw_cls_context: u32,
    riid: *const GUID,
    ppv: *mut *mut c_void,
) -> HRESULT {
    let Some(target_clsid) = resolve_clsid(rclsid) else {
        return CLASS_E_CLASSNOTAVAILABLE;
    };

    if let Some(detour) = HOOK_CO_CREATE_INSTANCE.get() {
        let original: FnCoCreateInstance = unsafe { std::mem::transmute(detour.trampoline()) };
        return unsafe { original(target_clsid, punk_outer, dw_cls_context, riid, ppv) };
    }

    CLASS_E_CLASSNOTAVAILABLE
}

unsafe extern "system" fn hooked_co_get_class_object(
    rclsid: *const GUID,
    dw_cls_context: u32,
    reserved: *const c_void,
    riid: *const GUID,
    ppv: *mut *mut c_void,
) -> HRESULT {
    let Some(target_clsid) = resolve_clsid(rclsid) else {
        return CLASS_E_CLASSNOTAVAILABLE;
    };

    if let Some(detour) = HOOK_CO_GET_CLASS_OBJECT.get() {
        let original: FnCoGetClassObject = unsafe { std::mem::transmute(detour.trampoline()) };
        return unsafe { original(target_clsid, dw_cls_context, reserved, riid, ppv) };
    }

    CLASS_E_CLASSNOTAVAILABLE
}

fn resolve_clsid(rclsid: *const GUID) -> Option<*const GUID> {
    if let Some(clsid) = unsafe { rclsid.as_ref() } {
        if *clsid == CLSID_IMMERSIVE_CONTEXT_MENU || *clsid == CLSID_MODERN_MENU_HOST {
            return None;
        }
        if *clsid == CLSID_SEARCH_BOX_IMMERSIVE {
            return Some(&raw const CLSID_SEARCH_BOX_CLASSIC);
        }
    }
    Some(rclsid)
}

unsafe extern "system" fn hooked_set_menu_item_info_w(
    hmenu: HMENU,
    item: u32,
    by_position: BOOL,
    lpmii: *const MENUITEMINFOW,
) -> BOOL {
    strip_owner_draw_and_forward(&HOOK_SET_MENU_ITEM_INFO, hmenu, item, by_position, lpmii)
}

unsafe extern "system" fn hooked_insert_menu_item_w(
    hmenu: HMENU,
    item: u32,
    by_position: BOOL,
    lpmii: *const MENUITEMINFOW,
) -> BOOL {
    strip_owner_draw_and_forward(&HOOK_INSERT_MENU_ITEM_INFO, hmenu, item, by_position, lpmii)
}

fn strip_owner_draw_and_forward(
    slot: &OnceLock<RawDetour>,
    hmenu: HMENU,
    item: u32,
    by_position: BOOL,
    lpmii: *const MENUITEMINFOW,
) -> BOOL {
    let Some(detour) = slot.get() else {
        return FALSE;
    };
    let original: FnMenuItemInfoW = unsafe { std::mem::transmute(detour.trampoline()) };

    if let Some(mii) = unsafe { lpmii.as_ref() }
        && (mii.fMask.0 & MIIM_FTYPE.0) != 0
        && (mii.fType.0 & MFT_OWNERDRAW.0) != 0
    {
        let mut mii = *mii;
        mii.fType.0 &= !MFT_OWNERDRAW.0;
        return unsafe { original(hmenu, item, by_position, &raw const mii) };
    }

    unsafe { original(hmenu, item, by_position, lpmii) }
}

/// Hooks `GetSystemMetricsForDpi` ONLY inside `ExplorerFrame.dll` to shrink the bloated address bar.
///
/// Why do this?
///   Since Windows 10 1909, `ExplorerFrame.dll` asks for `SM_CYFIXEDFRAME` to add extra top/bottom
///   padding to the address bar. We lie and return `0` ONLY to `ExplorerFrame.dll` to restore the
///   compact Win7 height, while forwarding all other queries to the real Windows API.
///
/// Steps:
/// ├── 1. Look up and save the real `user32!GetSystemMetricsForDpi` address via `GetProcAddress`
/// │      (our fallback so non-border queries still work normally).
/// └── 2. Patch `ExplorerFrame.dll`'s IAT phonebook to point to `hooked_get_system_metrics_for_dpi`.
fn install_explorer_frame_metrics_iat_hook() -> Result<()> {
    if ORIG_GET_SYSTEM_METRICS_FOR_DPI.get().is_none() {
        let user32 = ensure_module_loaded(w!("user32.dll"))?;
        let proc_addr = unsafe { GetProcAddress(user32, s!("GetSystemMetricsForDpi")) }
            .ok_or_else(Error::from_thread)?;
        let original: FnGetSystemMetricsForDpi = unsafe { std::mem::transmute(proc_addr) };
        ORIG_GET_SYSTEM_METRICS_FOR_DPI.set(original).map_err(|_| {
            Error::new(
                E_FAIL,
                "ORIG_GET_SYSTEM_METRICS_FOR_DPI already initialized",
            )
        })?;
    }

    let explorer_frame = ensure_module_loaded(w!("ExplorerFrame.dll"))?;
    let patched = iat::patch_import_by_name(
        explorer_frame,
        c"GetSystemMetricsForDpi",
        hooked_get_system_metrics_for_dpi as *const (),
    )?;
    log::debug!("Patched {patched} ExplorerFrame.dll IAT entry(s) for GetSystemMetricsForDpi");
    Ok(())
}

unsafe extern "system" fn hooked_get_system_metrics_for_dpi(index: i32, dpi: u32) -> i32 {
    // Returning 0 for `SM_CYFIXEDFRAME` prevents Windows 10 1909+ ExplorerFrame from
    // adding extra vertical padding to the address bar, restoring the compact Windows 7 height.
    if index == SM_CYFIXEDFRAME.0 {
        return 0;
    }

    if let Some(&original) = ORIG_GET_SYSTEM_METRICS_FOR_DPI.get() {
        return unsafe { original(index, dpi) };
    }

    0
}
