//! Process-level Detour hooks for enforcing classic Win32 appearance and menus.

mod com;
mod dark_draw;
mod menu;
mod nt;

pub use nt::enable_hide_libraries_for_current_thread;

use crate::core::theme;
use retour::RawDetour;
use std::sync::OnceLock;
use windows::Win32::Foundation::{COLORREF, E_FAIL, HMODULE, LPARAM, LRESULT, TRUE, WPARAM};
use windows::Win32::Graphics::Dwm::{DWMWA_TRANSITIONS_FORCEDISABLED, DwmSetWindowAttribute};
use windows::Win32::Graphics::Gdi::{COLOR_MENU, COLOR_MENUTEXT, SetBkColor, SetTextColor};
use windows::Win32::System::LibraryLoader::{
    GetModuleHandleW, GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Controls::{DRAWITEMSTRUCT, ODT_MENU};
use windows::Win32::UI::WindowsAndMessaging::{
    CWPSTRUCT, CallNextHookEx, GetClassNameW, HHOOK, SetWindowsHookExW, UnhookWindowsHookEx,
    WH_CALLWNDPROC, WM_CREATE, WM_DRAWITEM,
};
use windows::core::{BOOL, Error, PCSTR, PCWSTR, Result, w};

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
    /// Installs all platform hooks (`NtOpenSection`, `NtQueryValueKey`, `CoCreateInstance`,
    /// `CoGetClassObject`, `SetMenuItemInfoW`, `InsertMenuItemW`, `GetSysColor*`,
    /// `GetThemeSysColor*`, `DrawEdge`, `DrawFrameControl`, `FillRect`, `InvertRect`,
    /// `DefWindowProcW`, and DWM transitions).
    pub fn install() -> Result<Self> {
        theme::refresh_dark_mode_state();
        theme::enable_dark_hooks_for_current_thread();

        nt::install()?;
        dark_draw::install()?;
        menu::install()?;
        com::install()?;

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

/// Thread-local `WH_CALLWNDPROC` hook that runs before each synchronous message reaches any
/// window on this thread (including dynamically created system popups).
/// Used to disable DWM transitions, subclass dropdown popups at `WM_CREATE`, and seed dark menu colors.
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

            // Dynamically created dropdown popups paint their light border with kernel `gpsi`
            // brushes (bypassing `GetSysColor`/`DrawEdge` hooks). Subclass them at `WM_CREATE`
            // so `combo_lbox_proc` overrides the border before their very first paint.
            let mut cls = [0u16; 32];
            let len = unsafe { GetClassNameW(cwp.hwnd, &mut cls) } as usize;
            let combo_lbox_cls = w!("ComboLBox");
            let auto_suggest_cls = w!("Auto-Suggest Dropdown");
            if len > 0
                && (&cls[..len] == unsafe { combo_lbox_cls.as_wide() }
                    || &cls[..len] == unsafe { auto_suggest_cls.as_wide() })
            {
                dark_draw::subclass_combo_lbox(cwp.hwnd);
            }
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
