//! Process-level Detour hooks for enforcing classic Win32 appearance and menus.

use crate::core::{iat, theme};
use crate::shell::browser::contains_ascii_ignore_case;
use core::slice;
use retour::RawDetour;
use std::cell::Cell;
use std::ffi::c_void;
use std::mem::offset_of;
use std::sync::OnceLock;
use windows::Wdk::Foundation::OBJECT_ATTRIBUTES;
use windows::Wdk::System::Registry::{KeyNameInformation, KeyValuePartialInformation};
use windows::Wdk::System::SystemServices::{KEY_NAME_INFORMATION, KEY_VALUE_PARTIAL_INFORMATION};
use windows::Win32::Foundation::{
    CLASS_E_CLASSNOTAVAILABLE, COLORREF, E_FAIL, FALSE, HANDLE, HMODULE, HWND, LPARAM, LRESULT,
    NTSTATUS, RECT, STATUS_ACCESS_DENIED, TRUE, UNICODE_STRING, WPARAM,
};
use windows::Win32::Graphics::Dwm::{DWMWA_TRANSITIONS_FORCEDISABLED, DwmSetWindowAttribute};
use windows::Win32::Graphics::Gdi::{
    BDR_RAISEDINNER, BDR_RAISEDOUTER, BDR_SUNKENINNER, BDR_SUNKENOUTER, BF_ADJUST, BF_BOTTOM,
    BF_DIAGONAL, BF_FLAT, BF_LEFT, BF_MIDDLE, BF_MONO, BF_RECT, BF_RIGHT, BF_SOFT, BF_TOP,
    BS_PATTERN, COLOR_3DDKSHADOW, COLOR_3DLIGHT, COLOR_BTNFACE, COLOR_BTNHIGHLIGHT,
    COLOR_BTNSHADOW, COLOR_BTNTEXT, COLOR_GRAYTEXT, COLOR_MENU, COLOR_MENUTEXT, COLOR_SCROLLBAR,
    COLOR_WINDOWFRAME, DFC_BUTTON, DFC_SCROLL, DFC_TYPE, DFCS_ADJUSTRECT, DFCS_BUTTONPUSH,
    DFCS_CHECKED, DFCS_FLAT, DFCS_HOT, DFCS_INACTIVE, DFCS_MONO, DFCS_PUSHED, DFCS_SCROLLCOMBOBOX,
    DFCS_SCROLLDOWN, DFCS_SCROLLLEFT, DFCS_SCROLLRIGHT, DFCS_SCROLLSIZEGRIP,
    DFCS_SCROLLSIZEGRIPRIGHT, DFCS_SCROLLUP, DFCS_STATE, DRAW_EDGE_FLAGS, DRAWEDGE_FLAGS, ERROR,
    FillRect, GDI_REGION_TYPE, GetClipBox, GetObjectW, HBRUSH, HDC, LOGBRUSH, PATINVERT, PatBlt,
    SelectObject, SetBkColor, SetTextColor, WindowFromDC,
};
use windows::Win32::System::LibraryLoader::{
    GetModuleHandleW, GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
};
use windows::Win32::System::Registry::REG_DWORD;
use windows::Win32::System::SystemInformation::OSVERSIONINFOW;
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Controls::{DRAWITEMSTRUCT, ODT_MENU};
use windows::Win32::UI::WindowsAndMessaging::{
    CWPSTRUCT, CallNextHookEx, GA_ROOT, GCLP_HBRBACKGROUND, GetAncestor, GetClassLongPtrW,
    GetClassNameW, GetClientRect, HHOOK, HMENU, MENUITEMINFOW, MFT_OWNERDRAW, MIIM_FTYPE,
    SM_CYFIXEDFRAME, SetWindowsHookExW, UnhookWindowsHookEx, WH_CALLWNDPROC, WM_CREATE,
    WM_DRAWITEM, WM_ERASEBKGND,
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

type FnNtQueryValueKey = unsafe extern "system" fn(
    key_handle: HANDLE,
    value_name: *const UNICODE_STRING,
    key_value_information_class: u32,
    key_value_information: *mut c_void,
    length: u32,
    result_length: *mut u32,
) -> NTSTATUS;

type FnNtQueryKey = unsafe extern "system" fn(
    key_handle: HANDLE,
    key_information_class: u32,
    key_information: *mut c_void,
    length: u32,
    result_length: *mut u32,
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

type FnRtlGetVersion = unsafe extern "system" fn(*mut OSVERSIONINFOW) -> NTSTATUS;
type FnMenuItemInfoW = unsafe extern "system" fn(HMENU, u32, BOOL, *const MENUITEMINFOW) -> BOOL;
type FnGetSystemMetricsForDpi = unsafe extern "system" fn(index: i32, dpi: u32) -> i32;
type FnGetSysColor = unsafe extern "system" fn(index: i32) -> u32;
type FnGetSysColorBrush = unsafe extern "system" fn(index: i32) -> HBRUSH;
type FnGetThemeSysColor = unsafe extern "system" fn(htheme: isize, color_id: i32) -> u32;
type FnGetThemeSysColorBrush = unsafe extern "system" fn(htheme: isize, color_id: i32) -> HBRUSH;
type FnDrawEdge = unsafe extern "system" fn(
    hdc: HDC,
    qrc: *mut RECT,
    edge: DRAWEDGE_FLAGS,
    grf_flags: DRAW_EDGE_FLAGS,
) -> BOOL;
type FnDrawFrameControl = unsafe extern "system" fn(
    hdc: HDC,
    lprc: *mut RECT,
    u_type: DFC_TYPE,
    u_state: DFCS_STATE,
) -> BOOL;
type FnFillRect = unsafe extern "system" fn(hdc: HDC, lprc: *const RECT, hbr: HBRUSH) -> i32;
type FnInvertRect = unsafe extern "system" fn(hdc: HDC, lprc: *const RECT) -> BOOL;
type FnDefWindowProcW =
    unsafe extern "system" fn(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT;

static HOOK_NT_OPEN_SECTION: OnceLock<RawDetour> = OnceLock::new();
static HOOK_NT_QUERY_VALUE_KEY: OnceLock<RawDetour> = OnceLock::new();
static ORIG_NT_QUERY_KEY: OnceLock<Option<FnNtQueryKey>> = OnceLock::new();

thread_local! {
    static HIDE_LIBRARIES_ON_THREAD: Cell<bool> = const { Cell::new(false) };
}

/// Makes `HKCU\...\{031E4825-...}\System.IsPinnedToNameSpaceTree` read as `0` ("Show libraries"
/// off) on the current thread only. See `hooked_nt_query_value_key` for the full rationale.
pub fn enable_hide_libraries_for_current_thread() {
    HIDE_LIBRARIES_ON_THREAD.with(|flag| flag.set(true));
}

static HOOK_CO_CREATE_INSTANCE: OnceLock<RawDetour> = OnceLock::new();
static HOOK_CO_GET_CLASS_OBJECT: OnceLock<RawDetour> = OnceLock::new();
static HOOK_SET_MENU_ITEM_INFO: OnceLock<RawDetour> = OnceLock::new();
static HOOK_INSERT_MENU_ITEM_INFO: OnceLock<RawDetour> = OnceLock::new();
static HOOK_GET_SYS_COLOR: OnceLock<RawDetour> = OnceLock::new();
static HOOK_GET_SYS_COLOR_BRUSH: OnceLock<RawDetour> = OnceLock::new();
static HOOK_GET_THEME_SYS_COLOR: OnceLock<RawDetour> = OnceLock::new();
static HOOK_GET_THEME_SYS_COLOR_BRUSH: OnceLock<RawDetour> = OnceLock::new();
static HOOK_DRAW_EDGE: OnceLock<RawDetour> = OnceLock::new();
static HOOK_DRAW_FRAME_CONTROL: OnceLock<RawDetour> = OnceLock::new();
static HOOK_FILL_RECT: OnceLock<RawDetour> = OnceLock::new();
static HOOK_INVERT_RECT: OnceLock<RawDetour> = OnceLock::new();
static HOOK_DEF_WINDOW_PROC_W: OnceLock<RawDetour> = OnceLock::new();

static ORIG_GET_SYSTEM_METRICS_FOR_DPI: OnceLock<FnGetSystemMetricsForDpi> = OnceLock::new();

/// RAII guard that installs process-wide Detour hooks and thread-level DWM hooks.
#[derive(Debug, Default)]
pub struct HookGuard {
    wnd_msg_preprocess_hook: Option<HHOOK>,
}

impl Drop for HookGuard {
    fn drop(&mut self) {
        if let Some(hhook) = self.wnd_msg_preprocess_hook.take() {
            let _ = unsafe { UnhookWindowsHookEx(hhook) };
        }
    }
}

impl HookGuard {
    /// Installs all platform hooks (`NtOpenSection`, `CoCreateInstance`, `CoGetClassObject`,
    /// `SetMenuItemInfoW`, `InsertMenuItemW`, `GetSysColor*`, `GetThemeSysColor*`,
    /// `GetSystemMetricsForDpi`, and DWM transitions).
    #[allow(clippy::too_many_lines, reason = "One flat, linear list of detours")]
    pub fn install() -> Result<Self> {
        theme::refresh_dark_mode_state();
        theme::enable_dark_hooks_for_current_thread();

        install_detour(
            w!("ntdll.dll"),
            s!("NtOpenSection"),
            hooked_nt_open_section as *const (),
            &HOOK_NT_OPEN_SECTION,
        )?;
        install_detour(
            w!("ntdll.dll"),
            s!("NtQueryValueKey"),
            hooked_nt_query_value_key as *const (),
            &HOOK_NT_QUERY_VALUE_KEY,
        )?;
        install_detour(
            w!("user32.dll"),
            s!("GetSysColor"),
            hooked_get_sys_color as *const (),
            &HOOK_GET_SYS_COLOR,
        )?;
        install_detour(
            w!("user32.dll"),
            s!("GetSysColorBrush"),
            hooked_get_sys_color_brush as *const (),
            &HOOK_GET_SYS_COLOR_BRUSH,
        )?;
        install_detour(
            w!("uxtheme.dll"),
            s!("GetThemeSysColor"),
            hooked_get_theme_sys_color as *const (),
            &HOOK_GET_THEME_SYS_COLOR,
        )?;
        install_detour(
            w!("uxtheme.dll"),
            s!("GetThemeSysColorBrush"),
            hooked_get_theme_sys_color_brush as *const (),
            &HOOK_GET_THEME_SYS_COLOR_BRUSH,
        )?;
        install_detour(
            w!("user32.dll"),
            s!("DrawEdge"),
            hooked_draw_edge as *const (),
            &HOOK_DRAW_EDGE,
        )?;
        install_detour(
            w!("user32.dll"),
            s!("DrawFrameControl"),
            hooked_draw_frame_control as *const (),
            &HOOK_DRAW_FRAME_CONTROL,
        )?;
        install_detour(
            w!("user32.dll"),
            s!("FillRect"),
            hooked_fill_rect as *const (),
            &HOOK_FILL_RECT,
        )?;
        install_detour(
            w!("user32.dll"),
            s!("InvertRect"),
            hooked_invert_rect as *const (),
            &HOOK_INVERT_RECT,
        )?;
        install_detour(
            w!("user32.dll"),
            s!("DefWindowProcW"),
            hooked_def_window_proc_w as *const (),
            &HOOK_DEF_WINDOW_PROC_W,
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
        if is_windows_10() {
            install_explorer_frame_metrics_iat_hook()?;
        }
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

        let wnd_msg_preprocess_hook = unsafe {
            SetWindowsHookExW(
                WH_CALLWNDPROC,
                Some(wnd_msg_preprocess_hook),
                None,
                GetCurrentThreadId(),
            )?
        };

        Ok(Self {
            wnd_msg_preprocess_hook: Some(wnd_msg_preprocess_hook),
        })
    }

    /// Installs only the thread-local DWM transition suppression hook on the current thread.
    pub fn install_thread_msg_preprocess_hook() -> Result<Self> {
        theme::enable_dark_hooks_for_current_thread();
        let wnd_msg_preprocess_hook = unsafe {
            SetWindowsHookExW(
                WH_CALLWNDPROC,
                Some(wnd_msg_preprocess_hook),
                None,
                GetCurrentThreadId(),
            )?
        };

        Ok(Self {
            wnd_msg_preprocess_hook: Some(wnd_msg_preprocess_hook),
        })
    }
}

/// Returns `true` on Windows 10 (`10.0.<22000`) via `ntdll!RtlGetVersion`, skipping Windows 11 (`>= 22000`).
///
/// NOTE: Alternative approaches to shrink the Windows 11 address bar are omitted for now as they cause abnormal icon heights.
fn is_windows_10() -> bool {
    let Ok(ntdll) = (unsafe { GetModuleHandleW(w!("ntdll.dll")) }) else {
        return false;
    };
    let Some(proc_addr) = (unsafe { GetProcAddress(ntdll, s!("RtlGetVersion")) }) else {
        return false;
    };

    let rtl_get_version: FnRtlGetVersion = unsafe { std::mem::transmute(proc_addr) };
    let mut info = OSVERSIONINFOW {
        dwOSVersionInfoSize: size_of::<OSVERSIONINFOW>() as u32,
        ..Default::default()
    };

    unsafe { rtl_get_version(&raw mut info) }.is_ok()
        && info.dwMajorVersion == 10
        && info.dwBuildNumber < 22_000
}

fn ensure_module_loaded(module: PCWSTR) -> Result<HMODULE> {
    unsafe {
        GetModuleHandleW(module)
            .or_else(|_| LoadLibraryExW(module, None, LOAD_LIBRARY_SEARCH_SYSTEM32))
    }
}

/// Installs and enables a process-wide inline detour (`retour`) for a Win32 API.
///
/// # How inline hooking works here
///
/// Unlike IAT patching (which only edits one DLL's private phonebook), `RawDetour` directly
/// rewrites the first few bytes of the real Windows API's machine code to jump to `detour_fn`,
/// affecting EVERY module in this process.
///
/// # Steps
///
/// ```text
/// ├── 1. Early return if slot is already initialized (prevents double-hooking).
/// ├── 2. Load the DLL (ensure_module_loaded) and look up the official API address (GetProcAddress),
/// │      casting the placeholder function pointer to *const () for RawDetour.
/// ├── 3. RawDetour::new(proc_addr, detour_fn) (Prep work ONLY — does NOT patch the API yet!):
/// │      - Copies the original function's leading machine code bytes as a backup.
/// │      - Builds a "trampoline" (jump pad) in memory so our hook can still call the real API.
/// │      - Prepares the JMP detour_fn patch, ready to be applied.
/// ├── 4. Store detour into the global OnceLock (slot.set) BEFORE enabling:
/// │      - Keeps RawDetour alive forever (if dropped locally, it would automatically undo the hook).
/// │      - Prevents a multithreading race: if we enabled first, another thread could hit our hook
/// │        before slot is filled and fail to find the trampoline!
/// └── 5. Re-borrow via slot.get() and call detour.enable():
///        - Why slot.get()? Because slot.set(detour) moved ownership into the OnceLock,
///          so the local detour variable is gone and we must borrow it back to activate the patch.
/// ```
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

unsafe extern "system" fn wnd_msg_preprocess_hook(
    hook_code: i32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if hook_code >= 0
        && let Some(cwp) = unsafe { (lparam.0 as *const CWPSTRUCT).as_ref() }
    {
        if cwp.message == WM_CREATE {
            let _ = unsafe {
                DwmSetWindowAttribute(
                    cwp.hwnd,
                    DWMWA_TRANSITIONS_FORCEDISABLED,
                    std::ptr::from_ref(&TRUE).cast(),
                    size_of::<BOOL>() as u32,
                )
            };
        } else if cwp.message == WM_DRAWITEM
            && theme::is_dark_mode()
            && let Some(dis) = unsafe { (cwp.lParam.0 as *const DRAWITEMSTRUCT).as_ref() }
            && dis.CtlType == ODT_MENU
            && !dis.hDC.is_invalid()
        {
            // Seed owner-drawn menu DCs with dark `COLOR_MENU` / `COLOR_MENUTEXT` instead of
            // `win32k`'s light `gpsi` defaults (`0x00F0F0F0` / `0x00000000`), fixing opaque text
            // fills (e.g., `TravelBand` history dropdown items) that don't call `SetBkColor`.
            if let Some(bg) = theme::dark_sys_color(COLOR_MENU.0) {
                unsafe { SetBkColor(dis.hDC, COLORREF(bg)) };
            }
            if let Some(fg) = theme::dark_sys_color(COLOR_MENUTEXT.0) {
                unsafe { SetTextColor(dis.hDC, COLORREF(fg)) };
            }
        }
    }

    unsafe { CallNextHookEx(None, hook_code, wparam, lparam) }
}

/// Blocks access to Windows' theme shared memory (`\ThemeSection`) to force Classic Win32 UI.
///
/// # How it works
///
/// `NtOpenSection` (in `ntdll.dll`) is the last user-mode checkpoint before crossing into the
/// Windows kernel (`syscall`) to open shared memory ("Sections").
/// When this process starts, `uxtheme.dll` calls `NtOpenSection` to open a kernel section like:
/// `\Sessions\1\Windows\ThemeSection` (which holds modern Windows visual styles).
/// By returning `STATUS_ACCESS_DENIED` right at this gate, Windows thinks visual themes are
/// unavailable and automatically falls back to raw Classic Win32 rendering — strictly inside
/// this process without affecting the rest of the OS.
///
/// Example of the nested kernel parameters when `uxtheme.dll` calls us:
///
/// ```text
/// object_attributes (OBJECT_ATTRIBUTES)
///  └──> .ObjectName (UNICODE_STRING)
///        ├──> .Length: 64          (measured in BYTES! 32 UTF-16 chars * 2 bytes each)
///        └──> .Buffer: 0x78...3000 -> "\Sessions\1\Windows\ThemeSection" (*mut u16)
/// ```
///
/// # Flow
///
/// ```text
/// ├── 1. Four-layer null/empty guard (object_attributes -> ObjectName -> Buffer -> Length > 0):
/// │      Many system calls open unnamed sections and pass NULL pointers; skipping them prevents crashes.
/// ├── 2. Convert Length from bytes to u16 character count (len = Length / 2):
/// │      - from_raw_parts(ptr, len) expects the count of u16 elements, NOT bytes!
/// │      - Because each UTF-16 char (u16) is 2 bytes (e.g., "AB" = 2 chars = 4 bytes), passing
/// │        the raw byte Length directly would read twice as far and overflow out of bounds!
/// │      - Dividing by 2 (e.g., 64 bytes / 2 = 32 chars) safely wraps Buffer into a &[u16] slice.
/// ├── 3. If the name ends with \ThemeSection -> lie and return STATUS_ACCESS_DENIED.
/// └── 4. For all other sections (e.g., fonts, normal shared memory) -> forward to the genuine
///        NtOpenSection through HOOK_NT_OPEN_SECTION's trampoline.
/// ```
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

/// Pretends the "Show libraries" option is OFF, but only for threads that opted in via
/// [`enable_hide_libraries_for_current_thread`] (the embedded `AddressBar` STA thread).
///
/// # Why this exists
///
/// With "Show libraries" enabled, calling e.g. `IFileDialog::SetFolder(C:\Users\<username>\Pictures)`
/// silently redirects to `::{031E4825-...}\Pictures.library-ms` and fires `OnFolderChange` with
/// the library item, which used to look like another user navigation and made the view jump around.
/// Tracing `SetFolder` showed it reads exactly one switch for this:
///
/// ```text
/// HKCU\Software\Classes\CLSID\{031E4825-7B94-4DC3-B131-E946B44C8DD5}
///     value "System.IsPinnedToNameSpaceTree"   (REG_DWORD, 1 = show libraries)
/// ```
///
/// We let the real call run, and if it was that value on that key, we overwrite the returned
/// data with `0`. The left tree / file view (other threads) still see the real setting.
unsafe extern "system" fn hooked_nt_query_value_key(
    key_handle: HANDLE,
    value_name: *const UNICODE_STRING,
    key_value_information_class: u32,
    key_value_information: *mut c_void,
    length: u32,
    result_length: *mut u32,
) -> NTSTATUS {
    const LIBRARIES_CLSID_ASCII: &[u8] = b"{031E4825-7B94-4DC3-B131-E946B44C8DD5}";

    let Some(detour) = HOOK_NT_QUERY_VALUE_KEY.get() else {
        return STATUS_ACCESS_DENIED;
    };
    let original: FnNtQueryValueKey = unsafe { std::mem::transmute(detour.trampoline()) };
    let status = unsafe {
        original(
            key_handle,
            value_name,
            key_value_information_class,
            key_value_information,
            length,
            result_length,
        )
    };

    // Fast bail-out checks before touching any memory (pass through untouched if any fails):
    // 1. `status.0 < 0`: the real Windows query failed, nothing valid to overwrite.
    // 2. `!= KeyValuePartialInformation`: `NtQueryValueKey` has 3 return formats:
    //      - 0 (Basic):   [header][Name]          (no Data at all)
    //      - 1 (Full):    [header][Name...][Data] (variable-length Name pushes Data further back)
    //      - 2 (Partial): [header][Data]          (Data only, no Name)
    //    When `IFileDialog` / `RegGetValueW` queries a known value name like
    //    `"System.IsPinnedToNameSpaceTree"`, it already passed the name in and only wants the
    //    value back, so it always uses format 2 (`KeyValuePartialInformation`). Our overwrite
    //    below writes directly into format 2's `[header][Data]` layout, so skip 0 and 1.
    // 3. `length < offset_of!(..., Data) + 4`: prepares safely for the overwrites at the end of
    //    this function. `length` is the capacity of `key_value_information` (the caller's buffer).
    //    In `KEY_VALUE_PARTIAL_INFORMATION`, `Data` is only a `[u8; 1]` (`u8`) placeholder, so
    //    `offset_of!(..., Data)` only tells us where that `u8` container starts (after
    //    `TitleIndex: u32` + `Type: u32` + `DataLength: u32` = 12 bytes). Because the final writes
    //    at the bottom stuff a 4-byte `u32` (`0`) into that `u8` container (`Data` at bytes 12..16),
    //    we must add `size_of::<u32>()` (12 + 4 = 16 bytes total; the `Type` write at 4..8 and
    //    `DataLength` write at 8..12 already sit inside the first 12 bytes). If the caller's
    //    buffer is smaller than 16 bytes (e.g. 12 or 14), our `write_unaligned(0)` at the bottom
    //    would overflow past the buffer and crash.
    // 4. `!HIDE_LIBRARIES_ON_THREAD`: `thread_local!` is each thread's own pocket (default `false`);
    //    only the `AddressBar` STA thread set its pocket to `true`, so main/other threads bail out here.
    if status.0 < 0
        || key_value_information_class != KeyValuePartialInformation.0 as u32
        || (length as usize) < offset_of!(KEY_VALUE_PARTIAL_INFORMATION, Data) + size_of::<u32>()
        || !HIDE_LIBRARIES_ON_THREAD.with(Cell::get)
    {
        return status;
    }

    // Check whether the queried registry value is named `"System.IsPinnedToNameSpaceTree"`:
    // - `value_name.as_ref()`: checks if the `UNICODE_STRING` pointer itself is NULL (`NULL` -> `None`).
    // - `.filter(|name| !name.Buffer.is_null())`: ensures the string buffer isn't NULL
    //   (e.g. querying an unnamed `(Default)` registry value passes a NULL `Buffer`).
    // - `slice::from_raw_parts(..., Length / 2)`: wraps the Windows UTF-16 string as `&[u16]`
    //   (`Length` is in bytes (u8) and each `u16` is 2 bytes, e.g. 60 bytes / 2 = 30 chars).
    // - `== w!(...).as_wide()`: `true` only if the value name matches `"System.IsPinnedToNameSpaceTree"`.
    let is_target_value = unsafe { value_name.as_ref() }
        .filter(|name| !name.Buffer.is_null())
        .is_some_and(|name| unsafe {
            slice::from_raw_parts(name.Buffer.0, (name.Length / 2) as usize)
                == w!("System.IsPinnedToNameSpaceTree").as_wide()
        });
    if !is_target_value {
        return status;
    }

    // Verify `key_handle` actually belongs to the Libraries CLSID (`{031E4825-...}`).
    // Every Shell namespace node (This PC, Network, OneDrive, Quick Access, Libraries) has its own
    // `"System.IsPinnedToNameSpaceTree"` value, so without checking the key path we'd hide those too.
    // - `buf`: 512-char stack buffer to receive the key path with zero heap allocation.
    // - `nt_query_key_name`: resolves `key_handle` to its full kernel path
    //   (e.g. `\REGISTRY\USER\<sid>_Classes\CLSID\{031E4825-7B94-4DC3-B131-E946B44C8DD5}`).
    // - `contains_ascii_ignore_case`: searches inside the path (instead of `==`) because the root
    //   prefix varies (`HKLM\...\Classes` vs `HKU\<sid>_Classes`).
    let mut buf = [0u16; 512];
    let is_libraries_key = nt_query_key_name(key_handle, &mut buf)
        .is_some_and(|key_path| contains_ascii_ignore_case(key_path, LIBRARIES_CLSID_ASCII));
    if !is_libraries_key {
        return status;
    }

    // Overwrite the real result in place with `REG_DWORD = 0` (pretend "Show libraries" is off).
    // Cast to `*mut u8` so `.add(offset_of!(...))` steps by 1 byte:
    // - `.add(n)` steps by the pointer's own type (`*mut u8` -> `n * 1`, `*mut u16` -> `n * 2`).
    // - `.byte_add(n)` always steps by 1 byte regardless of the pointer type.
    let info = key_value_information.cast::<u8>();
    unsafe {
        // `write_unaligned` keeps the writes safe even if the caller's buffer isn't 4-byte aligned.
        info.add(offset_of!(KEY_VALUE_PARTIAL_INFORMATION, Type))
            .cast::<u32>()
            .write_unaligned(REG_DWORD.0); // mark type as REG_DWORD
        info.add(offset_of!(KEY_VALUE_PARTIAL_INFORMATION, DataLength))
            .cast::<u32>()
            .write_unaligned(size_of::<u32>() as u32); // mark data length as 4 bytes
        info.add(offset_of!(KEY_VALUE_PARTIAL_INFORMATION, Data))
            .cast::<u32>()
            .write_unaligned(0); // core: set value to 0 (hide libraries)
    }
    // If `result_length` is non-null, update total bytes written to 16 (12-byte header + 4-byte 0).
    if let Some(result_length) = unsafe { result_length.as_mut() } {
        *result_length =
            (offset_of!(KEY_VALUE_PARTIAL_INFORMATION, Data) + size_of::<u32>()) as u32;
    }

    status
}

/// Reads `key_handle`'s native registry path into `buf` and returns it as `&[u16]`.
fn nt_query_key_name(key_handle: HANDLE, buf: &mut [u16; 512]) -> Option<&[u16]> {
    let query_key = (*ORIG_NT_QUERY_KEY.get_or_init(|| unsafe {
        let module = GetModuleHandleW(w!("ntdll.dll")).ok()?;
        let proc = GetProcAddress(module, s!("NtQueryKey"))?;
        let query_key: FnNtQueryKey = std::mem::transmute(proc);
        Some(query_key)
    }))?;

    // Ask Windows for `key_handle`'s native (NT kernel) registry path. `NtQueryKey` takes a format ID:
    //   - 0 (`KeyBasicInformation`): last write time + short key name only
    //       e.g. `{031E4825-7B94-4DC3-B131-E946B44C8DD5}`
    //   - 2 (`KeyFullInformation`):  subkey & value counts
    //       e.g. `SubKeys = 0, Values = 1`
    //   - 3 (`KeyNameInformation`):  native registry path (not `HKCU\...`)
    //       e.g. `\REGISTRY\USER\<sid>_Classes\CLSID\{031E4825-7B94-4DC3-B131-E946B44C8DD5}`
    //            or `\REGISTRY\MACHINE\SOFTWARE\Classes\CLSID\{031E4825-...}`
    let mut result_len = 0u32;
    let status = unsafe {
        query_key(
            key_handle,
            KeyNameInformation.0 as u32,
            buf.as_mut_ptr().cast(),
            size_of_val(buf) as u32,
            &raw mut result_len,
        )
    };
    // Bail out if `NtQueryKey` failed (`status.0 < 0`, e.g. buffer too small or invalid handle)
    // or if Windows didn't even write the 4-byte `NameLength` header (`u32`).
    if status.0 < 0 || result_len < size_of::<u32>() as u32 {
        return None;
    }

    // Read `NameLength` (how many bytes Windows wrote into `Name`, excluding the header itself).
    // Since we're pulling a `u32` field out of `buf`, move a pointer to the start of `NameLength`:
    // `.cast::<u32>()` tells `.read_unaligned()` to read 4 bytes (`pub NameLength: u32`, not `buf`'s default 2 bytes),
    // and `.read_unaligned()` reads it safely even though `buf` is only 2-byte aligned.
    let name_bytes = unsafe {
        buf.as_ptr()
            .byte_add(offset_of!(KEY_NAME_INFORMATION, NameLength))
            .cast::<u32>()
            .read_unaligned()
    } as usize;
    // `name_start` only calculates the starting index of `Name` (no value read), so no pointer ops needed.
    // `buf` is `[u16; 512]`: `u8 + u8 = u16` (two bytes merge into one `u16`). Why? Because `offset_of!`
    // always returns byte (`u8`) counts, and both divisions by `size_of::<u16>()` (i.e. `/ 2`) are needed
    // because Windows writes `u16` content into `buf: &mut [u16; 512]` — we have to convert those byte
    // counts into `u16` slots, otherwise the slice range is wrong and reads garbage.
    // And `name_bytes` is relative to the `Name` slice, not the whole struct,
    // so strip `NameLength` first, then slice `name` to `name_bytes / 2`.
    let name_start = offset_of!(KEY_NAME_INFORMATION, Name) / size_of::<u16>();
    let name = &buf[name_start..];

    // `.min(name.len())`: clamp to the end of `name` so slicing never overflows or panics.
    Some(&name[..(name_bytes / size_of::<u16>()).min(name.len())])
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

/// Strips the `MFT_OWNERDRAW` ("draw it myself") flag from menu items before forwarding to Windows.
///
/// # Why this is needed
///
/// Even after blocking Windows 10's modern Immersive Menu, Windows Shell still marks many menu
/// items with `MFT_OWNERDRAW` so it can custom-draw oversized, padded modern-style menu rows
/// (which look broken or bloated under Classic Theme). By quietly erasing that flag, Windows
/// itself takes over painting every item with clean, uniform Classic Win32 styling.
///
/// Shared by both `SetMenuItemInfoW` and `InsertMenuItemW` (they have identical signatures).
///
/// # Flow
///
/// ```text
/// ├── 1. Grab the trampoline from slot to prepare calling the real Win32 API.
/// ├── 2. Check if lpmii is non-null AND:
/// │      - (fMask & MIIM_FTYPE) != 0: the caller is actually setting/updating the item's type field.
/// │      - (fType & MFT_OWNERDRAW) != 0: the caller turned on the "owner-draw" bit.
/// ├── 3. If both match:
/// │      - Copy *lpmii onto the stack (let mut mii = *mii) because lpmii is read-only (*const).
/// │      - Clear the owner-draw bit (mii.fType.0 &= !MFT_OWNERDRAW.0).
/// │      - Pass our modified copy (&raw const mii) to the real API.
/// └── 4. Otherwise -> forward the original lpmii untouched.
/// ```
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
/// # Why do this?
///
/// Since Windows 10 1909, `ExplorerFrame.dll` asks for `SM_CYFIXEDFRAME` to add extra top/bottom
/// padding to the address bar. We lie and return `0` ONLY to `ExplorerFrame.dll` to restore the
/// compact Win7 height, while forwarding all other queries to the real Windows API.
///
/// # Steps
///
/// ```text
/// ├── 1. Look up and save the real user32!GetSystemMetricsForDpi address via GetProcAddress
/// │      (our fallback so non-border queries still work normally).
/// └── 2. Patch ExplorerFrame.dll's IAT phonebook to point to hooked_get_system_metrics_for_dpi.
/// ```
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

/// Intercepts the 4 core Win32 system color & brush queries (`GetSysColor*` / `GetThemeSysColor*`).
///
/// Acts as the global blanket layer for dark mode: whenever any UI component (menus, text, list views,
/// or dialogs) asks Windows for a standard color or brush, we return our Classic Dark palette instead
/// of the default light theme.
unsafe extern "system" fn hooked_get_sys_color(index: i32) -> u32 {
    if theme::is_dark_mode_for_current_thread()
        && let Some(color) = theme::dark_sys_color(index)
    {
        return color;
    }

    if let Some(detour) = HOOK_GET_SYS_COLOR.get() {
        let original: FnGetSysColor = unsafe { std::mem::transmute(detour.trampoline()) };
        return unsafe { original(index) };
    }

    0
}
unsafe extern "system" fn hooked_get_sys_color_brush(index: i32) -> HBRUSH {
    if theme::is_dark_mode_for_current_thread()
        && let Some(brush) = theme::dark_sys_color_brush(index)
    {
        return brush;
    }

    if let Some(detour) = HOOK_GET_SYS_COLOR_BRUSH.get() {
        let original: FnGetSysColorBrush = unsafe { std::mem::transmute(detour.trampoline()) };
        return unsafe { original(index) };
    }

    HBRUSH::default()
}
unsafe extern "system" fn hooked_get_theme_sys_color(htheme: isize, color_id: i32) -> u32 {
    if theme::is_dark_mode_for_current_thread()
        && let Some(color) = theme::dark_sys_color(color_id)
    {
        return color;
    }

    if let Some(detour) = HOOK_GET_THEME_SYS_COLOR.get() {
        let original: FnGetThemeSysColor = unsafe { std::mem::transmute(detour.trampoline()) };
        return unsafe { original(htheme, color_id) };
    }

    0
}

unsafe extern "system" fn hooked_get_theme_sys_color_brush(htheme: isize, color_id: i32) -> HBRUSH {
    if theme::is_dark_mode_for_current_thread()
        && let Some(brush) = theme::dark_sys_color_brush(color_id)
    {
        return brush;
    }

    if let Some(detour) = HOOK_GET_THEME_SYS_COLOR_BRUSH.get() {
        let original: FnGetThemeSysColorBrush = unsafe { std::mem::transmute(detour.trampoline()) };
        return unsafe { original(htheme, color_id) };
    }

    HBRUSH::default()
}

/// Intercepts `user32!DrawEdge` during dark mode to manually paint 3D borders with our dark palette.
///
/// # Why hook this?
/// Windows' native `DrawEdge` hardcodes its own system-wide light-gray/white brushes directly into
/// borders (bypassing normal theme queries). By hijacking this API, we prevent the system
/// from drawing harsh white highlights and paint subdued dark 3D borders instead.
///
/// # Scope & Simplicity
/// Typically called for non-interactive or static borders (such as scrollbar thumbs/tracks, status bar
/// dividers, and group frames) without hover (`DFCS_HOT`) or dynamic press tracking, so it simply delegates
/// both border and optional interior fill (`BF_MIDDLE`) directly to `draw_dark_edge`.
unsafe extern "system" fn hooked_draw_edge(
    hdc: HDC,
    qrc: *mut RECT,
    edge: DRAWEDGE_FLAGS,
    grf_flags: DRAW_EDGE_FLAGS,
) -> BOOL {
    if theme::is_dark_mode_for_current_thread()
        && !hdc.is_invalid()
        && !is_excluded_dialog_dc(hdc)
        && let Some(rect_ref) = unsafe { qrc.as_mut() }
        // Only handle normal rectangular borders; pass diagonal/non-standard shapes to native DrawEdge
        && (grf_flags & BF_DIAGONAL).0 == 0
    {
        let mut rc = *rect_ref;
        draw_dark_edge(hdc, &mut rc, edge, grf_flags);

        // If the caller requested `BF_ADJUST`, write back the shrunken interior bounding box
        // (excluding painted 1px/2px borders) so subsequent text/icon layout won't overlap the 3D border lines.
        //
        // "If this flag is passed, shrink the rectangle pointed to by the qrc parameter to exclude the edges that were drawn.
        //  If this flag is not passed, then do not change the rectangle pointed to by the qrc parameter."
        // REF: https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-drawedge#parameters
        if (grf_flags & BF_ADJUST).0 != 0 {
            *rect_ref = rc;
        }

        return TRUE;
    }

    if let Some(detour) = HOOK_DRAW_EDGE.get() {
        let original: FnDrawEdge = unsafe { std::mem::transmute(detour.trampoline()) };
        return unsafe { original(hdc, qrc, edge, grf_flags) };
    }

    FALSE
}

/// Intercepts `user32!DrawFrameControl` during dark mode to manually render push buttons and
/// scrollbar controls (`DFC_BUTTON` / `DFC_SCROLL`) with our dark palette.
///
/// # Why hook this?
/// Windows uses `DrawFrameControl` to paint complete native push buttons (e.g., dialog OK/Cancel buttons,
/// `DirectUIHWND` command bar buttons) and scrollbar arrow/grip controls. Native rendering hardcodes
/// light-gray button faces and white highlight bevels.
///
/// # Parameters Breakdown
/// - `u_type`: High-level control category (`DFC_BUTTON`, `DFC_SCROLL`, etc.). We intercept `DFC_BUTTON` and `DFC_SCROLL`.
/// - `u_state`: Single integer combining which part to draw with its current state/style:
///   ├── Control part (low bits): `DFCS_BUTTONPUSH`, `DFCS_SCROLLUP/DOWN/LEFT/RIGHT`...
///   ├── States (high bits):      `DFCS_PUSHED` / `DFCS_CHECKED` (sunken), `DFCS_HOT` (hover).
///   └── Styles (high bits):      `DFCS_FLAT` (flat card), `DFCS_MONO` (monochrome outline).
///
/// # Mechanics
/// - Routes `DFC_BUTTON` (`DFCS_BUTTONPUSH`) to `draw_dark_button_face` and `DFC_SCROLL` to `draw_dark_scroll_control`,
///   passing all other controls to native.
/// - `DFCS_ADJUSTRECT`: Same as `BF_ADJUST` in `hooked_draw_edge` (writes back the border-shrunken inner rect).
unsafe extern "system" fn hooked_draw_frame_control(
    hdc: HDC,
    lprc: *mut RECT,
    u_type: DFC_TYPE,
    u_state: DFCS_STATE,
) -> BOOL {
    if theme::is_dark_mode_for_current_thread()
        && !hdc.is_invalid()
        && !is_excluded_dialog_dc(hdc)
        && let Some(rect_ref) = unsafe { lprc.as_mut() }
    {
        if u_type == DFC_BUTTON && (u_state & DFCS_BUTTONPUSH).0 != 0 {
            let mut rc = *rect_ref;
            draw_dark_button_face(hdc, &mut rc, u_state);
            if (u_state & DFCS_ADJUSTRECT).0 != 0 {
                *rect_ref = rc;
            }

            return TRUE;
        }

        if u_type == DFC_SCROLL {
            let mut rc = *rect_ref;
            draw_dark_scroll_control(hdc, &mut rc, u_state);
            if (u_state & DFCS_ADJUSTRECT).0 != 0 {
                *rect_ref = rc;
            }

            return TRUE;
        }
    }

    if let Some(detour) = HOOK_DRAW_FRAME_CONTROL.get() {
        let original: FnDrawFrameControl = unsafe { std::mem::transmute(detour.trampoline()) };
        return unsafe { original(hdc, lprc, u_type, u_state) };
    }

    FALSE
}

/// Custom dark-mode drawing engine for classic Win32 borders (`DrawEdge`).
/// Paints 1px pixel strips using the Classic Dark palette to avoid glaring white lines.
///
/// # Architecture of `flags` (Border Options)
/// ```text
/// flags
/// ├── 1. Primary Style (Choose one of three modes):
/// │    ├── `BF_MONO`  ──► Flat monochrome outline (same color on all 4 sides)
/// │    ├── `BF_FLAT`  ──► Flat 2D card style (no 3D lighting)
/// │    └── (Default)  ──► Classic 3D relief (governed by `edge`: raised vs. sunken)
/// │
/// └── 2. Modifiers & Add-ons:
///      ├── Sides:     `BF_RECT`, `BF_TOP`, `BF_LEFT`... (which edges to draw)
///      ├── Lighting:  `BF_SOFT` (for 3D: softens highlights for a subtle 1px feel)
///      ├── Fill:      `BF_MIDDLE` (fills the inside core with background color)
///      └── Geometry:  `BF_ADJUST` (shrinks the input rect by painted border thickness)
/// ```
///
/// REF: <https://github.com/reactos/reactos/blob/master/win32ss/user/user32/windows/draw.c>
fn draw_dark_edge(hdc: HDC, rc: &mut RECT, edge: DRAWEDGE_FLAGS, flags: DRAW_EDGE_FLAGS) {
    let fill_line = |left: i32, top: i32, right: i32, bottom: i32, color_id: i32| {
        // Ensure strictly positive dimensions (`left < right` && `top < bottom`).
        // Repeated edge padding or zero-sized controls can cause inverted coordinates
        // (width/height <= 0), which would trigger visual glitches or GDI render bugs.
        if left < right
            && top < bottom
            && let Some(brush) = theme::dark_sys_color_brush(color_id)
        {
            let line = RECT {
                left,
                top,
                right,
                bottom,
            };
            unsafe { FillRect(hdc, &raw const line, brush) };
        }
    };

    // Draws a single 1px-thick rectangular ring and shrinks `rc` inward by 1px.
    //
    // # Why 2px & why shrink?
    // Classic Win32 3D borders consist of two 1px rings (Outer + Inner). Each pass works like
    // a moving cursor: it paints the current outermost edge FIRST, then steps `rc` inward by 1px
    // so the next ring (or the `BF_MIDDLE` background fill) never overwrites what was just drawn.
    //
    // ```text
    // Example: 100x100 rect ([0 .. 100])
    //
    //   ■ ■ ■ ■ ■ ▓   <-- Pass 1 (Outer): ■ = Top/Left (tl_color), ▓ = Bottom/Right (br_color)
    //   ■ □ □ □ ▒ ▓       Paints [0..1] & [99..100], then shrinks rc to [1..99]
    //   ■ □ · · ▒ ▓   <-- Pass 2 (Inner): □ = Top/Left (tl_color), ▒ = Bottom/Right (br_color)
    //   ■ □ · · ▒ ▓       Paints [1..2] & [98..99],  then shrinks rc to [2..98]
    //   ■ ▒ ▒ ▒ ▒ ▓   <-- Core (·): remaining [2..98] is left untouched for `BF_MIDDLE` / text
    //   ▓ ▓ ▓ ▓ ▓ ▓
    // ```
    //
    // # Parameters
    // - `tl_color` (Top-Left):     Color for Top & Left sides (bright when raised, dark when sunken).
    // - `br_color` (Bottom-Right): Color for Bottom & Right sides (dark when raised, bright when sunken).
    //
    // - `+1` vs `-1` bounds: Top/Left start at `0` and step inward (`+1`), while Bottom/Right sit
    //   at the far boundary (`100`) and step backward (`-1`) so lines stay strictly inside `rc`.
    let mut draw_pass = |tl_color: i32, br_color: i32| {
        if (flags & BF_TOP).0 != 0 {
            fill_line(rc.left, rc.top, rc.right, rc.top + 1, tl_color);
        }
        if (flags & BF_LEFT).0 != 0 {
            fill_line(rc.left, rc.top, rc.left + 1, rc.bottom, tl_color);
        }
        if (flags & BF_BOTTOM).0 != 0 {
            fill_line(rc.left, rc.bottom - 1, rc.right, rc.bottom, br_color);
        }
        if (flags & BF_RIGHT).0 != 0 {
            fill_line(rc.right - 1, rc.top, rc.right, rc.bottom, br_color);
        }

        if (flags & BF_TOP).0 != 0 {
            rc.top += 1;
        }
        if (flags & BF_LEFT).0 != 0 {
            rc.left += 1;
        }
        if (flags & BF_BOTTOM).0 != 0 {
            rc.bottom -= 1;
        }
        if (flags & BF_RIGHT).0 != 0 {
            rc.right -= 1;
        }
    };

    // `BF_SOFT`: Low-contrast attribute present on toolbar buttons, status bars, and header dividers.
    //
    // - Without BF_SOFT:
    //   Outer = glaring pure white, Inner = shadow/gray. The sharp contrast creates two distinct
    //   steps, making the heavy 2px 3D bevel glaringly obvious.
    // - With BF_SOFT:
    //   Outer is dimmed and Inner is balanced. By collapsing the contrast across both rings,
    //   the two steps blend together, tricking the eye into seeing an apparent 1px-thin frame.
    let bf_soft = (flags & BF_SOFT).0 != 0;

    // 1. Monochrome mode: zero 3D, uniform outline on all sides
    if (flags & BF_MONO).0 != 0 {
        draw_pass(COLOR_WINDOWFRAME.0, COLOR_WINDOWFRAME.0);
    }
    // 2. Flat mode: dark outline + flat body fill
    else if (flags & BF_FLAT).0 != 0 {
        if (edge & (BDR_RAISEDOUTER | BDR_SUNKENOUTER)).0 != 0 {
            draw_pass(COLOR_BTNSHADOW.0, COLOR_BTNSHADOW.0);
        }
        if (edge & (BDR_RAISEDINNER | BDR_SUNKENINNER)).0 != 0 {
            draw_pass(COLOR_BTNFACE.0, COLOR_BTNFACE.0);
        }
    }
    // 3. Default 3D mode: classic raised / sunken bevel with light-source physics
    //
    // Palette contrast map (Top-Left `tl` vs. Bottom-Right `br`):
    // ├── Unpressed (Raised Bevel):
    // │   ├── Outer (pass 1): tl = COLOR_BTNHIGHLIGHT (white) / br = COLOR_3DDKSHADOW (black)
    // │   └── Inner (pass 2): tl = COLOR_3DLIGHT (gray)       / br = COLOR_BTNSHADOW (shadow)
    // │       (Creates an outward-protruding 3D button illusion)
    // │
    // └── Pressed (Sunken Bevel): Colors are inverted!
    //     ├── Outer (pass 1): tl = COLOR_3DDKSHADOW (black) / br = COLOR_BTNHIGHLIGHT (white)
    //     └── Inner (pass 2): tl = COLOR_BTNSHADOW (shadow) / br = COLOR_3DLIGHT (gray)
    //         (Creates an inward-depressed cavity illusion)
    //
    // Finally, if `BF_MIDDLE` is set, `COLOR_BTNFACE` fills the remaining 2px-shrunk core like a paint bucket.
    else {
        if (edge & BDR_RAISEDOUTER).0 != 0 {
            let tl_color = if bf_soft {
                COLOR_3DLIGHT.0
            } else {
                COLOR_BTNHIGHLIGHT.0
            };
            draw_pass(tl_color, COLOR_3DDKSHADOW.0);
        } else if (edge & BDR_SUNKENOUTER).0 != 0 {
            let tl_color = if bf_soft {
                COLOR_BTNSHADOW.0
            } else {
                COLOR_3DDKSHADOW.0
            };
            draw_pass(tl_color, COLOR_BTNHIGHLIGHT.0);
        }

        if (edge & BDR_RAISEDINNER).0 != 0 {
            let tl_color = if bf_soft {
                COLOR_BTNHIGHLIGHT.0
            } else {
                COLOR_3DLIGHT.0
            };
            draw_pass(tl_color, COLOR_BTNSHADOW.0);
        } else if (edge & BDR_SUNKENINNER).0 != 0 {
            let tl_color = if bf_soft {
                COLOR_3DDKSHADOW.0
            } else {
                COLOR_BTNSHADOW.0
            };
            draw_pass(tl_color, COLOR_3DLIGHT.0);
        }
    }

    // NOTE:
    // Unlike modern drawing engines with clipping masks, Win32 `DrawEdge` operates
    // sequentially from the outer edges inward.
    //
    // During the previous outer (`BDR_OUTER`) and inner (`BDR_INNER`) border drawing passes,
    // each active side (left/top/right/bottom) incrementally shrinks (deflates) `rc` by 1px
    // (e.g. `rc.left += 1`, `rc.right -= 1`).
    //
    // By the time execution reaches this point, all edge border pixels have already been
    // stripped away. `rc` now points strictly to the remaining "cavity" (the interior bounds).
    // Therefore, directly filling `*rc` paints only the button face background without
    // overwriting any previously drawn borders.
    if (flags & BF_MIDDLE).0 != 0
        && rc.left < rc.right
        && rc.top < rc.bottom
        && let Some(brush) = theme::dark_sys_color_brush(COLOR_BTNFACE.0)
    {
        unsafe { FillRect(hdc, &raw const *rc, brush) };
    }
}

/// Draws a dark-mode 3D button base (border + background fill).
///
/// - Border: sunken if pressed/checked, raised otherwise (via `draw_dark_edge`).
/// - Body: slightly brighter gray (`COLOR_3DLIGHT`) on hover (`DFCS_HOT` while unpressed),
///   or default pure dark (`COLOR_BTNFACE`).
fn draw_dark_button_face(hdc: HDC, rc: &mut RECT, u_state: DFCS_STATE) {
    let pressed: bool = (u_state & (DFCS_PUSHED | DFCS_CHECKED)).0 != 0;
    let edge = if pressed {
        BDR_SUNKENOUTER | BDR_SUNKENINNER
    } else {
        BDR_RAISEDOUTER | BDR_RAISEDINNER
    };

    // Default to a full 4-sided frame (`BF_RECT`) with subtle 1px-feel highlights (`BF_SOFT`).
    // If `DFCS_FLAT` or `DFCS_MONO` is set in the `if` checks below, `draw_dark_edge` handles
    // those modes first and simply ignores `BF_SOFT`.
    let mut flags = BF_RECT | BF_SOFT;
    if (u_state & DFCS_FLAT).0 != 0 {
        flags |= BF_FLAT;
    }
    if (u_state & DFCS_MONO).0 != 0 {
        flags |= BF_MONO;
    }
    draw_dark_edge(hdc, rc, edge, flags);

    let fill_color = if !pressed && (u_state & DFCS_HOT).0 != 0 {
        COLOR_3DLIGHT.0
    } else {
        COLOR_BTNFACE.0
    };
    if rc.left < rc.right
        && rc.top < rc.bottom
        && let Some(brush) = theme::dark_sys_color_brush(fill_color)
    {
        unsafe { FillRect(hdc, &raw const *rc, brush) };
    }
}

/// Paints a classic Win32 `DFC_SCROLL` control (scrollbar arrow button or size grip) in dark mode.
///
/// REF: <https://github.com/reactos/reactos/blob/master/win32ss/user/user32/windows/draw.c>
fn draw_dark_scroll_control(hdc: HDC, rc: &mut RECT, u_state: DFCS_STATE) {
    // Figure out which scrollbar part to draw (up/down/left/right arrow, or corner size grip)
    // by keeping only the right-most 5 bits (`0x1F`, binary `...0001_1111`).
    //
    // # Why `0x1F` (31) instead of 16?
    // With `&`, a `1` bit keeps the original value and a `0` bit wipes it out.
    // To keep all right-most bits intact without accidentally erasing anything in the middle,
    // the mask must be a solid block of `1`s:
    //   - `1111`  (0x0F, max 15) -> TOO SMALL! Chops off `DFCS_SCROLLSIZEGRIPRIGHT` (16 / 0x10).
    //   - `11111` (0x1F, max 31) -> Smallest mask that fits 0..=16 while wiping out all high bits.
    //
    // # What's inside `u_state`?
    // ├── Low bits (0..=16, KEPT):
    // │     0 = UP, 1 = DOWN, 2 = LEFT, 3 = RIGHT, 5 = COMBOBOX, 8 = SIZEGRIP, 16 = SIZEGRIPRIGHT.
    // └── High bits (>= 256 / 0x0100, WIPED TO 0):
    //       `DFCS_INACTIVE` (256), `DFCS_PUSHED` (512), `DFCS_HOT` (4096), `DFCS_FLAT` (16384)...
    let subtype = DFCS_STATE(u_state.0 & 0x1F);
    // Corner size grip (the little diagonal resize box where vertical & horizontal scrollbars meet):
    // Too lazy to hand-draw the classic 3 diagonal grip lines — just fill it solid dark to keep it
    // clean, returning early so it doesn't get mistakenly painted as a 3D arrow button below.
    if subtype == DFCS_SCROLLSIZEGRIP || subtype == DFCS_SCROLLSIZEGRIPRIGHT {
        if rc.left < rc.right
            && rc.top < rc.bottom
            && let Some(brush) = theme::dark_sys_color_brush(COLOR_BTNFACE.0)
        {
            unsafe { FillRect(hdc, &raw const *rc, brush) };
        }
        return;
    }

    // Both corner size grips were already handled and returned above.
    // Anything reaching here is a clickable arrow button (UP / DOWN / LEFT / RIGHT / COMBOBOX);
    // paint its 3D button base first.
    draw_dark_button_face(hdc, rc, u_state);

    // Skip drawing the arrow if the remaining interior is too tiny (<= 2px) to fit even the smallest triangle.
    let w = rc.right - rc.left;
    let h = rc.bottom - rc.top;
    if w <= 2 || h <= 2 {
        return;
    }

    let arrow_color = if (u_state & DFCS_INACTIVE).0 != 0 {
        COLOR_GRAYTEXT.0
    } else {
        COLOR_BTNTEXT.0
    };
    let Some(arrow_brush) = theme::dark_sys_color_brush(arrow_color) else {
        return;
    };

    // When pressed, shift the arrow 1px down-right (`offset = 1`, `true as i32 == 1`)
    // to produce the classic 3D depressed visual feedback.
    let pressed = (u_state & (DFCS_PUSHED | DFCS_CHECKED)).0 != 0;
    let offset = pressed as i32;
    // `arrow_span`: Uses the shortest side of the box to calculate a size that the triangle
    // is 100% guaranteed to fit in (with matching width/height proportion).
    let arrow_span = (w.min(h) / 4).max(2);
    // Target bullseye (cx, cy): the center point of the button interior
    // (+1px press offset shifts the whole point down-right when clicked):
    //
    //   ┌───────────┐
    //   │           │
    //   │     + <───┼── (cx, cy) is on +
    //   │           │
    //   └───────────┘
    let cx = rc.left + w / 2 + offset;
    let cy = rc.top + h / 2 + offset;

    let fill_strip = |left: i32, top: i32, right: i32, bottom: i32| {
        let strip = RECT {
            left,
            top,
            right,
            bottom,
        };
        unsafe { FillRect(hdc, &raw const strip, arrow_brush) };
    };

    if subtype == DFCS_SCROLLUP {
        // Back up by half of the triangle's size (`arrow_span / 2`) from center `+` (`cy`)
        // to locate the exact top tip where we start drawing:
        //
        //   ┌── Button rect (w x h) ────────┐
        //   │                               │
        //   │       ┌─ Inner box ─┐         │
        //   │       │      ▲ <────┼─────────┼── top_y (top tip of inner box)
        //   │       │      │      │         │
        //   │       │      + <────┼─────────┼── cy (center bullseye)
        //   │       │             │         │
        //   │       └─────────────┘         │
        //   │                               │
        //   └───────────────────────────────┘
        let top_y = cy - arrow_span / 2;
        // Paint row-by-row like stacked building blocks:
        // Every new row steps 1px down (bottom - top = 1) and stretches 1px outward to both sides:
        //
        //          (left: cx - row) ◄───[cx]───► (right: cx + row + 1)
        //                                │
        //   ┌─ Inner box ────────────────┼──────────────────────────────┐
        //   │                (cx-0) ◄── [■] ──► (cx+1)                  │ <── row 0: 1px wide tip
        //   │          (cx-1) ◄────── [■ ■ ■] ──────► (cx+2)            │ <── row 1: 3px wide (stretched 1px both sides)
        //   │    (cx-2) ◄────────── [■ ■ ■ ■ ■] ──────────► (cx+3)      │ <── row 2: 5px wide base (stretched 2px both sides)
        //   └───────────────────────────────────────────────────────────┘
        //
        // NOTE: each row's height is always 1px: top is `top_y + row`, bottom is `top_y + row + 1`.
        for row in 0..arrow_span {
            fill_strip(cx - row, top_y + row, cx + row + 1, top_y + row + 1);
        }
    } else if subtype == DFCS_SCROLLDOWN || subtype == DFCS_SCROLLCOMBOBOX {
        let top_y = cy - arrow_span / 2;
        // Paint in reverse (down arrow ▼):
        // Each new row steps 1px down while shrinking inward from both sides:
        //
        //         (left: cx - span) ───►[cx]◄─── (right: cx + span + 1)
        //                                │
        //   ┌─ Inner box ────────────────┼──────────────────────────────┐
        //   │    (cx-2) ──────────► [■ ■ ■ ■ ■] ◄────────── (cx+3)      │ <── row 0: 5px wide base (span = 2)
        //   │          (cx-1) ──────► [■ ■ ■] ◄────── (cx+2)            │ <── row 1: 3px wide strip(span = 1)
        //   │               (cx-0) ───► [■] ◄─── (cx+1)                 │ <── row 2: 1px wide tip  (span = 0)
        //   └───────────────────────────────────────────────────────────┘
        for row in 0..arrow_span {
            // Because indexing starts at 0, the open range (0..arrow_span) finishes counting at `arrow_span - 1`.
            // Without the `- 1`, we would count one extra index beyond the bounds.
            //
            // We take this maximum end-index (`arrow_span - 1`) and subtract `row` as it increments,
            // countdown-shrinking `span` (2 -> 1 -> 0) so the triangle renders wide-to-narrow (down arrow ▼).
            let span = arrow_span - 1 - row;
            fill_strip(cx - span, top_y + row, cx + span + 1, top_y + row + 1);
        }
    } else if subtype == DFCS_SCROLLLEFT {
        // Paint column-by-column (left arrow ◀):
        // Each new column steps 1px right (right - left = 1 fixed) and widens vertically:
        //
        //          (top: cy - col) ◄───[cy]───► (bottom: cy + col + 1)
        //                                │
        //   ┌─ Inner box ────────────────┼──────────────────────────────┐
        //   │                      .     .   [■]                        │ <── (cy-2)
        //   │                      .    [■]  [■]                        │ <── (cy-1)
        //   │  left_x ───────────►[■]   [■]  [■]                        │ <── (cy-0)
        //   │                      .    [■]  [■]                        │ <── (cy+1)
        //   │                      .     .   [■]                        │ <── (cy+2)
        //   └──────────────────────┼─────┼────┼─────────────────────────┘
        //                          ▲     ▲    ▲
        //                          │     │    └── col 2: 5px tall base (left: left_x+2, top: cy-2..bottom: cy+3)
        //                          │     └─────── col 1: 3px tall strip(left: left_x+1, top: cy-1..bottom: cy+2)
        //                          └───────────── col 0: 1px tall tip  (left: left_x+0, top: cy-0..bottom: cy+1)
        let left_x = cx - arrow_span / 2;
        for col in 0..arrow_span {
            fill_strip(left_x + col, cy - col, left_x + col + 1, cy + col + 1);
        }
    } else if subtype == DFCS_SCROLLRIGHT {
        // Paint column-by-column in reverse (right arrow ▶):
        // Each new column steps 1px right (fixed width) while shrinking vertically to the right tip:
        //
        //          (top: cy - span) ───►[cy]◄─── (bottom: cy + span + 1)
        //                                 │
        //   ┌─ Inner box ─────────────────┼─────────────────────────────┐
        //   │                     [■]     .     .                       │ <── (cy-2)
        //   │                     [■]    [■]    .                       │ <── (cy-1)
        //   │  left_x ──────────► [■]    [■]   [■]                      │ <── (cy-0)
        //   │                     [■]    [■]    .                       │ <── (cy+1)
        //   │                     [■]     .     .                       │ <── (cy+2)
        //   └──────────────────────┼──────┼─────┼───────────────────────┘
        //                          ▲      ▲     ▲
        //                          │      │     └── col 2: 1px tall tip  (span = 0)
        //                          │      └──────── col 1: 3px tall strip(span = 1)
        //                          └─────────────── col 0: 5px tall base (span = 2)
        let left_x = cx - arrow_span / 2;
        for col in 0..arrow_span {
            // Same countdown-shrinking logic as `DFCS_SCROLLDOWN` above.
            let span = arrow_span - 1 - col;
            fill_strip(left_x + col, cy - span, left_x + col + 1, cy + span + 1);
        }
    }
}

/// Intercepts `user32!FillRect` during dark mode to replace `user32`'s internal
/// `BS_PATTERN` dithered scrollbar-track brush (`gpsi->hbrGray`) with our dark `COLOR_SCROLLBAR` brush.
unsafe extern "system" fn hooked_fill_rect(hdc: HDC, lprc: *const RECT, hbr: HBRUSH) -> i32 {
    let brush = if theme::is_dark_mode_for_current_thread()
        && !hbr.is_invalid()
        && !is_excluded_dialog_dc(hdc)
    {
        let mut lb = LOGBRUSH::default();
        let got = unsafe {
            GetObjectW(
                hbr.into(),
                std::mem::size_of::<LOGBRUSH>() as i32,
                Some((&raw mut lb).cast()),
            )
        };
        if got > 0
            && lb.lbStyle == BS_PATTERN
            && let Some(dark_scroll) = theme::dark_sys_color_brush(COLOR_SCROLLBAR.0)
        {
            dark_scroll
        } else {
            hbr
        }
    } else {
        hbr
    };

    if let Some(detour) = HOOK_FILL_RECT.get() {
        let original: FnFillRect = unsafe { std::mem::transmute(detour.trampoline()) };
        return unsafe { original(hdc, lprc, brush) };
    }

    0
}

/// Returns `true` if `hwnd` belongs to a standalone native Win32 dialog (`#32770`, such as
/// Shell Properties sheets or copy/delete prompts) that should keep standard light styling.
///
/// # Why inspect the top-level ancestor (`GA_ROOT`):
/// 1. Catches child controls in system popups:
///    Buttons and inputs only report `"Button"` or `"Edit"`. Tracing up to their top-level
///    window exposes the `#32770` parent.
/// 2. Prevents falsely excluding our own address bar:
///    Our top address bar is internally an `#32770` dialog too, but because it is embedded
///    inside our main window, its `GA_ROOT` resolves to `ExplorerLiteWClass` (not `#32770`),
///    so it is not falsely excluded.
fn is_excluded_dialog_window(hwnd: HWND) -> bool {
    if hwnd.0.is_null() {
        return false;
    }

    let root = unsafe { GetAncestor(hwnd, GA_ROOT) };
    // Simply put, this catches the "bare canvas" during creation and teardown.
    // When the dialog opens (before child controls exist) or closes (after children are unlinked),
    // the parent-child chain can break, causing `GA_ROOT` to return NULL.
    // Falling back to `hwnd` directly catches this bare `#32770` background, preventing our dark
    // hooks from flashing a jarring black surface across a system popup that is meant to stay
    // excluded in light mode during its brief creation or teardown moment.
    let target = if root.0.is_null() { hwnd } else { root };

    let mut cls = [0u16; 16];
    let len = unsafe { GetClassNameW(target, &mut cls) } as usize;
    let dialog_cls = w!("#32770");

    len > 0 && &cls[..len] == unsafe { dialog_cls.as_wide() }
}

/// Returns `true` when `hdc` is associated with an excluded top-level Win32 dialog.
fn is_excluded_dialog_dc(hdc: HDC) -> bool {
    if hdc.is_invalid() {
        return false;
    }

    is_excluded_dialog_window(unsafe { WindowFromDC(hdc) })
}

/// Returns `true` when `hdc` belongs to a Win32 `"ScrollBar"` control.
fn is_scrollbar_dc(hdc: HDC) -> bool {
    let hwnd = unsafe { WindowFromDC(hdc) };
    if hwnd.0.is_null() {
        return false;
    }

    let mut cls = [0u16; 16];
    let len = unsafe { GetClassNameW(hwnd, &mut cls) } as usize;
    let scrollbar_cls = w!("ScrollBar");

    len > 0 && &cls[..len] == unsafe { scrollbar_cls.as_wide() }
}

/// Intercepts `user32!InvertRect` during dark mode so pressed scrollbar tracks
/// dim-highlight via `PATINVERT` instead of inverting to bright white.
///
/// # Why `#222222` + `PATINVERT` instead of a solid fill?
///
/// Windows calls `InvertRect` both when you press AND when you release the mouse button.
/// If we just painted a solid color, releasing the mouse wouldn't restore the original track.
/// Using `PATINVERT` (XOR) works like a toggle switch because `XORing` twice restores the original
/// color (`(A ^ B) ^ B == A`), turning `#1A1A1A` into a subtle `#383838` instead of glaring `#FFFFFF`:
///
/// ```text
/// ├── 1. Track painted earlier by hooked_fill_rect -> hdc already holds #1A1A1A (COLOR_SCROLLBAR)
/// │
/// ├── 2. Mouse pressed -> system calls InvertRect() -> enters hooked_invert_rect
/// │    ├──> SelectObject(hdc, #222222) borrows our dim brush (saving old_brush)
/// │    ├──> PatBlt(..., PATINVERT) reads #1A1A1A from hdc and XORs it with #222222:
/// │    │    #1A1A1A ^ #222222 = #383838 (subtle dark-gray highlight, no white flash)
/// │    └──> SelectObject(hdc, old_brush) returns the original brush & exits
/// │
/// └── 3. Mouse released -> system calls InvertRect() again -> re-enters hooked_invert_rect
///      ├──> SelectObject(hdc, #222222) borrows our dim brush again
///      ├──> PatBlt(..., PATINVERT) XORs the #383838 pixels on hdc a second time:
///      │    #383838 ^ #222222 = #1A1A1A (snaps cleanly back to original color via (A ^ B) ^ B == A)
///      └──> SelectObject(hdc, old_brush) returns the original brush & exits
/// ```
unsafe extern "system" fn hooked_invert_rect(hdc: HDC, lprc: *const RECT) -> BOOL {
    if theme::is_dark_mode_for_current_thread()
        && !hdc.is_invalid()
        && !is_excluded_dialog_dc(hdc)
        && is_scrollbar_dc(hdc)
        && let Some(rc) = unsafe { lprc.as_ref() }
        && let Some(brush) = theme::dark_scroll_invert_brush()
    {
        let w = rc.right - rc.left;
        let h = rc.bottom - rc.top;
        let old_brush = unsafe { SelectObject(hdc, brush.into()) };
        let ok = unsafe { PatBlt(hdc, rc.left, rc.top, w, h, PATINVERT) };
        if !old_brush.is_invalid() {
            unsafe { SelectObject(hdc, old_brush) };
        }
        return ok;
    }

    if let Some(detour) = HOOK_INVERT_RECT.get() {
        let original: FnInvertRect = unsafe { std::mem::transmute(detour.trampoline()) };
        return unsafe { original(hdc, lprc) };
    }

    FALSE
}

/// Erases the dirty background region of `hdc` using a dark-mode brush mapped from
/// the window class's `hbrBackground`.
///
/// Returns `Some(LRESULT(1))` if the background was successfully erased (indicating
/// to Win32 that `WM_ERASEBKGND` is handled to prevent white flickering), or `None`
/// to let default processing take over.
fn erase_dark_background(hwnd: HWND, hdc: HDC) -> Option<LRESULT> {
    const SYS_COLOR_COUNT: usize = 31;

    let raw_hbr = unsafe { GetClassLongPtrW(hwnd, GCLP_HBRBACKGROUND) } as usize;
    if raw_hbr == 0 {
        return None;
    }

    // In Win32, when a window class is registered (`WNDCLASS(EX).hbrBackground`),
    // developers can specify either a real `HBRUSH` handle or a standard system color.
    //
    // If a system color index is used, Windows convention requires it to be offset by +1
    // (e.g., `(HBRUSH)(COLOR_WINDOW + 1)`). This is because `0` represents `NULL` (meaning
    // the window handles its own background erasing), but the 0th system color index is
    // valid (`COLOR_SCROLLBAR == 0`).
    //
    // Since we hooked `DefWindowProcW`, `win32k` has not yet unpacked this value. We query
    // the raw class value directly via `GetClassLongPtrW`, so any value in the range [1, 31]
    // is a biased system color index. We must manually subtract 1 to recover the true
    // `COLOR_*` index before requesting its dark-mode counterpart.
    if !(1..=SYS_COLOR_COUNT).contains(&raw_hbr) {
        return None;
    }
    let dark_brush = theme::dark_sys_color_brush((raw_hbr - 1) as i32)?;

    let mut rect = RECT::default();
    // Path A (Patch exposed areas only):
    // In modern DWM, top-level window overlaps are composited, but `GetClipBox` is still
    // vital for newly exposed strips during RESIZING (WM_SIZE), scrolling, or child-control
    // relayouts. Patching only this exposed dirty slice avoids violent full-window flickers.
    let got_clip = unsafe { GetClipBox(hdc, &raw mut rect) } != GDI_REGION_TYPE(ERROR);
    // Path B (Full repaint fallback):
    // If we fail to spot the exposed slice, fall back to `GetClientRect` and paint the whole
    // canvas blindly. If we can't even get the window bounds, the window is dead—bail out.
    if !got_clip && unsafe { GetClientRect(hwnd, &raw mut rect) }.is_err() {
        return None;
    }

    unsafe { FillRect(hdc, &raw const rect, dark_brush) };

    Some(LRESULT(1))
}

/// Intercepts user32!DefWindowProcW during dark mode so `WM_ERASEBKGND` on system/shell child
/// windows does not fall back to win32k's light-mode hbrBackground brushes.
unsafe extern "system" fn hooked_def_window_proc_w(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_ERASEBKGND
        && theme::is_dark_mode_for_current_thread()
        && !is_excluded_dialog_window(hwnd)
        && wparam.0 != 0
        && let Some(result) = erase_dark_background(hwnd, HDC(wparam.0 as *mut _))
    {
        return result;
    }

    if let Some(detour) = HOOK_DEF_WINDOW_PROC_W.get() {
        let original: FnDefWindowProcW = unsafe { std::mem::transmute(detour.trampoline()) };
        return unsafe { original(hwnd, msg, wparam, lparam) };
    }

    LRESULT(0)
}
