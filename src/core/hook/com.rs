//! COM class creation hooks for blocking modern menus and restoring the classic search box.

use crate::core::hook::install_detour;
use retour::RawDetour;
use std::ffi::c_void;
use std::sync::OnceLock;
use windows::Win32::Foundation::CLASS_E_CLASSNOTAVAILABLE;
use windows::core::{GUID, HRESULT, Result, s, w};

const CLSID_SEARCH_BOX_IMMERSIVE: GUID = GUID::from_u128(0x1d64_637d_31e9_4b06_9124_e83f_b178_ac6e);
static CLSID_SEARCH_BOX_CLASSIC: GUID = GUID::from_u128(0x64bc_32b5_4eec_4de7_972d_bd8b_d032_4537);
const CLSID_IMMERSIVE_CONTEXT_MENU: GUID =
    GUID::from_u128(0x86ca_1aa0_34aa_4e8b_a509_50c9_05ba_e2a2);
const CLSID_MODERN_MENU_HOST: GUID = GUID::from_u128(0xd4de_470a_8d76_4700_9190_671a_56f2_2a57);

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

static HOOK_CO_CREATE_INSTANCE: OnceLock<RawDetour> = OnceLock::new();
static HOOK_CO_GET_CLASS_OBJECT: OnceLock<RawDetour> = OnceLock::new();

pub(super) fn install() -> Result<()> {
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
    Ok(())
}

/// Intercepts COM object creation (`CoCreateInstance`) to block modern menus and swap the search box.
///
/// # How COM hijacking works here
///
/// Explorer creates UI components (context menus, search box) by asking COM for a specific
/// GUID/CLSID ("ID card"). Before forwarding, we pass `rclsid` through `resolve_clsid()`:
///
/// ```text
/// ├──> Returns None -> lie with CLASS_E_CLASSNOTAVAILABLE (blocks modern menu, forces Classic UI).
/// └──> Returns Some(target_clsid) -> forward target_clsid to the real CoCreateInstance
///      (either swapped to the Classic search box CLSID by resolve_clsid(), or the original CLSID untouched).
/// ```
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

/// Intercepts COM class factory lookup (`CoGetClassObject`) — the second road to creating COM objects.
///
/// # Why hook this too?
///
/// Some Windows components don't call `CoCreateInstance` directly; instead they fetch a class
/// factory first via `CoGetClassObject`. Hooking both seals off every path so modern UI components
/// cannot sneak through.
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

/// Decides whether a requested COM CLSID should be blocked, swapped, or allowed through.
///
/// # Rules
///
/// ```text
/// ├── CLSID_IMMERSIVE_CONTEXT_MENU / CLSID_MODERN_MENU_HOST
/// │     -> Return None (block Win11 modern XAML context menus -> Explorer falls back to Classic Win32 menu).
/// ├── CLSID_SEARCH_BOX_IMMERSIVE
/// │     -> Swap to &CLSID_SEARCH_BOX_CLASSIC (replaces Windows modern search box with the classic Windows 7 one).
/// └── Any other CLSID (or null pointer)
///       -> Return Some(rclsid) untouched so normal Windows features keep working.
/// ```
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
