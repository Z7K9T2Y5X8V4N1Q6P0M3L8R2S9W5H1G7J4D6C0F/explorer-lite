//! Safe wrapper around Windows `IExplorerBrowser`.

use crate::core::com::CoTaskMem;
use crate::core::input::Modifiers;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use windows::Win32::Foundation::{E_ABORT, HWND, RECT, S_OK};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetFocus, VK_BACK, VK_LEFT, VK_RIGHT, VK_UP};
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::{
    BHID_SFObject, EBO_ALWAYSNAVIGATE, EBO_NOBORDER, EBO_SHOWFRAMES, ExplorerBrowser,
    FOLDERID_ComputerFolder, FOLDERID_Downloads, FOLDERID_SkyDrive, FOLDERSETTINGS, FVM_AUTO,
    FWF_NOHEADERINALLVIEWS, FWF_NOWEBVIEW, FWF_SHOWSELALWAYS, IExplorerBrowser,
    IExplorerBrowserEvents, IExplorerBrowserEvents_Impl, IShellFolder, IShellItem, IShellView,
    KF_FLAG_DEFAULT, SBSP_ABSOLUTE, SHCreateItemFromIDList, SHCreateItemFromParsingName,
    SHGetKnownFolderItem, SIGDN_DESKTOPABSOLUTEPARSING,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetClassNameW, IsChild, MSG, WM_KEYDOWN, WM_KEYFIRST, WM_KEYLAST, WM_SYSKEYDOWN,
};
use windows::core::{GUID, PCWSTR, Ref, Result, implement, w};
use winreg::RegKey;
use winreg::enums::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE};

const EXPLORER_ADVANCED_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Explorer\Advanced";

const HOME_FOLDER_URI: PCWSTR = w!("shell:::{f874310e-b6b7-47dc-bc84-b9e6b38f5903}");
const QUICK_ACCESS_URI: PCWSTR = w!("shell:::{679f85cb-0220-4080-b29b-5540cc05aab6}");

const CONTROL_PANEL_GUIDS: [&[u8]; 2] = [
    b"26ee0668-a00a-44d7-9371-beb064c98683", // Control Panel (Category View)
    b"21ec2020-3aea-1069-a2dd-08002b30309d", // All Control Panel Items
];

/// Navigation shortcut triggered from within the file view (`IShellView`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ViewNavAction {
    /// `Backspace` or `Alt+Left`
    Back,
    /// `Alt+Right`
    Forward,
    /// `Alt+Up`
    Up,
}

/// High-level wrapper managing the native `IExplorerBrowser` lifecycle.
pub struct ShellBrowser {
    browser: IExplorerBrowser,
    cookie: Option<u32>,
    navigating: Arc<AtomicBool>,
}

impl Drop for ShellBrowser {
    fn drop(&mut self) {
        if let Some(cookie) = self.cookie.take() {
            unsafe {
                let _ = self.browser.Unadvise(cookie);
            }
        }
    }
}

impl ShellBrowser {
    /// Creates and initializes an `IExplorerBrowser` control docked into the specified parent window.
    pub fn new(
        parent: HWND,
        initial_rect: &RECT,
        on_navigate: impl Fn(&IShellItem) + Send + Sync + 'static,
        on_navigation_failed: impl Fn() + Send + Sync + 'static,
    ) -> Result<Self> {
        let browser: IExplorerBrowser =
            unsafe { CoCreateInstance(&ExplorerBrowser, None, CLSCTX_INPROC_SERVER)? };

        let folder_settings = FOLDERSETTINGS {
            ViewMode: FVM_AUTO.0 as u32,
            fFlags: (FWF_SHOWSELALWAYS | FWF_NOWEBVIEW | FWF_NOHEADERINALLVIEWS).0 as u32,
        };

        unsafe {
            browser.SetOptions(EBO_SHOWFRAMES | EBO_ALWAYSNAVIGATE | EBO_NOBORDER)?;
            browser.Initialize(parent, initial_rect, Some(&raw const folder_settings))?;
            browser.SetPropertyBag(w!("ExplorerLite.ViewState"))?;
        }

        let navigating = Arc::new(AtomicBool::new(false));
        let events: IExplorerBrowserEvents = BrowserEvents {
            on_navigate: Box::new(on_navigate),
            on_navigation_failed: Box::new(on_navigation_failed),
            navigating: navigating.clone(),
        }
        .into();
        let cookie = unsafe { browser.Advise(&events).ok() };

        Ok(Self {
            browser,
            cookie,
            navigating,
        })
    }

    /// Returns `true` if `IExplorerBrowser` currently has a navigation in flight.
    #[must_use]
    pub fn is_navigating(&self) -> bool {
        self.navigating.load(Ordering::Acquire)
    }

    /// Resizes the explorer browser view to match the provided bounding rectangle.
    pub fn set_rect(&self, rect: &RECT) -> Result<()> {
        unsafe { self.browser.SetRect(None, *rect) }
    }

    /// Navigates the browser to the specified `IShellItem`.
    pub fn browse_to_item(&self, item: &IShellItem) -> Result<()> {
        unsafe {
            self.browser.BrowseToObject(item, SBSP_ABSOLUTE)?;
        }
        Ok(())
    }

    /// Navigates the browser to the specified file system path.
    pub fn navigate_to_path(&self, path: PCWSTR) -> Result<()> {
        let item: IShellItem = unsafe { SHCreateItemFromParsingName(path, None)? };
        self.browse_to_item(&item)
    }

    /// Navigates the browser to the user's configured default launch folder.
    pub fn navigate_to_default(&self) -> Result<()> {
        let item = default_launch_folder()?;
        self.browse_to_item(&item)
    }

    /// Refreshes the currently active `IShellView`.
    pub fn refresh(&self) -> Result<()> {
        let view: IShellView = unsafe { self.browser.GetCurrentView()? };
        unsafe { view.Refresh() }
    }

    /// Forwards keyboard accelerator messages to the active `IShellView` when it has focus.
    ///
    /// # Why this guard & forwarding flow is needed
    ///
    /// In the main Win32 message loop (`MainWindow::run_message_loop`), raw key events must be
    /// offered to `IShellView::TranslateAccelerator` *before* `TranslateMessage`/`DispatchMessageW`
    /// so native file-view shortcuts (Ctrl+C/V, Delete, F2, etc.) work properly.
    /// However, we must NOT steal keystrokes when the user is typing in the top address bar.
    ///
    /// # Flow
    ///
    /// ```text
    /// ├── 1. Message type filter (!(WM_KEYFIRST..=WM_KEYLAST))
    /// │    └──> Ignore non-keyboard messages (mouse/paint/timer) -> return false
    /// │
    /// ├── 2. Resolve active view & its HWND (GetCurrentView -> view.GetWindow)
    /// │    └──> Bail out with false if the shell view isn't ready yet
    /// │
    /// ├── 3. Focus & bloodline check (GetFocus + IsChild)
    /// │    ├──> focused.is_invalid()               -> dangling focus (e.g. mid Alt+Tab) -> return false
    /// │    ├──> focused != view_hwnd && !is_child  -> focus is elsewhere (e.g. AddressBar) -> return false
    /// │    └──> focused == view_hwnd || is_child   -> focus is in file view (or F2 rename box) -> continue
    /// │
    /// └── 4. Hand off to Windows Shell (view.TranslateAccelerator(msg))
    ///      ├──> S_OK (0x00000000)                  -> Shell consumed shortcut -> return true (skip Dispatch)
    ///      └──> S_FALSE (0x00000001) / error       -> not a view accelerator -> return false (normal Dispatch)
    /// ```
    #[must_use]
    pub fn translate_accelerator(&self, msg: &MSG) -> bool {
        if !(WM_KEYFIRST..=WM_KEYLAST).contains(&msg.message) {
            return false;
        }

        let is_keydown = msg.message == WM_KEYDOWN || msg.message == WM_SYSKEYDOWN;

        let view: IShellView = match unsafe { self.browser.GetCurrentView() } {
            Ok(v) => v,
            Err(err) => {
                if is_keydown {
                    log::debug!("[accel] GetCurrentView failed: {err:?}");
                }
                return false;
            }
        };
        let view_hwnd = match unsafe { view.GetWindow() } {
            Ok(h) => h,
            Err(err) => {
                if is_keydown {
                    log::debug!("[accel] view.GetWindow failed: {err:?}");
                }
                return false;
            }
        };

        let focused_hwnd = unsafe { GetFocus() };
        let is_child =
            !focused_hwnd.is_invalid() && unsafe { IsChild(view_hwnd, focused_hwnd) }.as_bool();
        if focused_hwnd.is_invalid() || (focused_hwnd != view_hwnd && !is_child) {
            if is_keydown {
                log::debug!(
                    "[accel] vk={:#x} focus mismatch: focused={focused_hwnd:?}, view_hwnd={view_hwnd:?}, is_child={is_child}",
                    msg.wParam.0
                );
            }
            return false;
        }

        let hr = unsafe { view.TranslateAccelerator(msg) };
        if is_keydown {
            log::debug!(
                "[accel] vk={:#x} view_hwnd={view_hwnd:?} focused={focused_hwnd:?} TranslateAccelerator hr={:#010x}",
                msg.wParam.0,
                hr.0
            );
        }
        hr == S_OK
    }

    /// Returns the corresponding [`ViewNavAction`] if `msg` is a supported view navigation
    /// shortcut (`Backspace`, `Alt+Left`, `Alt+Right`, or `Alt+Up`) while focus is in `IShellView`
    /// and not inside an inline `Edit` control (such as `F2` rename).
    #[must_use]
    pub fn view_nav_action(&self, msg: &MSG) -> Option<ViewNavAction> {
        let mods = Modifiers::current();
        let action = match msg.message {
            WM_KEYDOWN if msg.wParam.0 == VK_BACK.0 as usize && mods.is_empty() => {
                ViewNavAction::Back
            }
            // Windows sends `WM_SYSKEYDOWN` (not `WM_KEYDOWN`) whenever `Alt` is held down.
            WM_SYSKEYDOWN if mods == Modifiers::ALT => match msg.wParam.0 {
                vk if vk == VK_LEFT.0 as usize => ViewNavAction::Back,
                vk if vk == VK_RIGHT.0 as usize => ViewNavAction::Forward,
                vk if vk == VK_UP.0 as usize => ViewNavAction::Up,
                _ => return None,
            },
            _ => return None,
        };

        let view: IShellView = match unsafe { self.browser.GetCurrentView() } {
            Ok(v) => v,
            Err(err) => {
                log::warn!("IExplorerBrowser::GetCurrentView failed: {err:?}");
                return None;
            }
        };

        let view_hwnd = match unsafe { view.GetWindow() } {
            Ok(h) => h,
            Err(err) => {
                log::warn!("IShellView::GetWindow failed: {err:?}");
                return None;
            }
        };

        let focused_hwnd = unsafe { GetFocus() };
        let in_view = !focused_hwnd.is_invalid()
            && (focused_hwnd == view_hwnd || unsafe { IsChild(view_hwnd, focused_hwnd) }.as_bool())
            && !is_edit_control(focused_hwnd);
        in_view.then_some(action)
    }

    /// Explicitly tears down `IExplorerBrowser` while its host window is still alive.
    ///
    /// Must be called before `DestroyWindow(host_hwnd)` per Microsoft's COM contract.
    pub fn destroy(&mut self) {
        if let Some(cookie) = self.cookie.take()
            && let Err(err) = unsafe { self.browser.Unadvise(cookie) }
        {
            log::warn!("IExplorerBrowser::Unadvise failed: {err:?}");
        }
        if let Err(err) = unsafe { self.browser.Destroy() } {
            log::warn!("IExplorerBrowser::Destroy failed: {err:?}");
        }
    }

    /// Returns a reference to the inner COM interface.
    #[must_use]
    pub fn inner(&self) -> &IExplorerBrowser {
        &self.browser
    }
}

fn is_edit_control(hwnd: HWND) -> bool {
    let mut buf = [0u16; 32];
    let len = unsafe { GetClassNameW(hwnd, &mut buf) } as usize;
    let class_name = &buf[..len];
    class_name.len() == 4
        && class_name.iter().zip(b"Edit").all(|(&class_name, target)| {
            class_name <= 0x7F && (class_name as u8).eq_ignore_ascii_case(target)
        })
}

/// Resolves the default startup folder following Windows Explorer's `LaunchTo` setting.
///
/// Reads `LaunchTo` from
/// `Software\Microsoft\Windows\CurrentVersion\Explorer\Advanced` (checking `HKCU` first, then `HKLM`):
/// - `1`: This PC (`FOLDERID_ComputerFolder`)
/// - `3`: Downloads (`FOLDERID_Downloads`)
/// - `4`: `OneDrive` (`FOLDERID_SkyDrive`)
/// - `Missing` / `0` / `2` / other: Home (Windows 11) or Quick Access (Windows 10)
///
/// For non-This-PC targets, falls back through Home -> Quick Access -> This PC when unavailable;
/// returns an error if This PC itself cannot be resolved.
pub fn default_launch_folder() -> Result<IShellItem> {
    match read_launch_to() {
        Some(1) => resolve_this_pc(),
        Some(3) => known_folder_item(&FOLDERID_Downloads).or_else(|_| resolve_home_fallback()),
        Some(4) => known_folder_item(&FOLDERID_SkyDrive).or_else(|_| resolve_home_fallback()),
        _ => resolve_home_fallback(),
    }
}

fn read_launch_to() -> Option<u32> {
    [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE]
        .into_iter()
        .find_map(|hive| {
            RegKey::predef(hive)
                .open_subkey(EXPLORER_ADVANCED_KEY)
                .and_then(|key| key.get_value::<u32, _>("LaunchTo"))
                .ok()
        })
}

fn resolve_home_fallback() -> Result<IShellItem> {
    parse_shell_item(HOME_FOLDER_URI)
        .or_else(|_| parse_shell_item(QUICK_ACCESS_URI))
        .or_else(|_| resolve_this_pc())
}

fn resolve_this_pc() -> Result<IShellItem> {
    known_folder_item(&FOLDERID_ComputerFolder)
}

fn known_folder_item(folder_id: &GUID) -> Result<IShellItem> {
    unsafe { SHGetKnownFolderItem(folder_id, KF_FLAG_DEFAULT, None) }
}

fn parse_shell_item(path: PCWSTR) -> Result<IShellItem> {
    let item: IShellItem = unsafe { SHCreateItemFromParsingName(path, None)? };
    // `SHCreateItemFromParsingName` is purely syntactical and will succeed for any validly
    // formatted URI (e.g. `shell:::{GUID}`), even if the CLSID does not exist on this OS version
    // (such as Windows 11's Home folder on Windows 10) or isn't a navigatable folder.
    //
    // Attempting to bind `BHID_SFObject` forces Windows to resolve the CLSID against the registry
    // and asserts that the target is an actual, accessible container (`IShellFolder`). If it is not
    // registered or not a folder, it fails early and allows the fallback chain to continue.
    let _: IShellFolder = unsafe { item.BindToHandler(None, &BHID_SFObject)? };
    Ok(item)
}

// NOTE: `#[implement]` macro expansion triggers `clippy::inline_always` internally.
#[implement(IExplorerBrowserEvents)]
struct BrowserEvents {
    on_navigate: Box<dyn Fn(&IShellItem) + Send + Sync>,
    on_navigation_failed: Box<dyn Fn() + Send + Sync>,
    navigating: Arc<AtomicBool>,
}

impl IExplorerBrowserEvents_Impl for BrowserEvents_Impl {
    fn OnNavigationPending(&self, pidlfolder: *const ITEMIDLIST) -> Result<()> {
        if !pidlfolder.is_null()
            && let Ok(item) = unsafe { SHCreateItemFromIDList::<IShellItem>(pidlfolder) }
            && is_control_panel(&item)
        {
            return Err(E_ABORT.into());
        }
        self.navigating.store(true, Ordering::Release);
        Ok(())
    }

    fn OnViewCreated(&self, _psv: Ref<IShellView>) -> Result<()> {
        Ok(())
    }

    fn OnNavigationComplete(&self, pidlfolder: *const ITEMIDLIST) -> Result<()> {
        self.navigating.store(false, Ordering::Release);
        if !pidlfolder.is_null()
            && let Ok(item) = unsafe { SHCreateItemFromIDList::<IShellItem>(pidlfolder) }
        {
            // Send ShellBrowserNavigated message.
            (self.on_navigate)(&item);
        }
        Ok(())
    }

    fn OnNavigationFailed(&self, _pidlfolder: *const ITEMIDLIST) -> Result<()> {
        self.navigating.store(false, Ordering::Release);
        (self.on_navigation_failed)();
        Ok(())
    }
}

fn is_control_panel(item: &IShellItem) -> bool {
    // Query the stable parsing path (e.g. `C:\...` or `::{GUID}`) instead of a localized display name.
    let Ok(shell_path) = (unsafe { item.GetDisplayName(SIGDN_DESKTOPABSOLUTEPARSING) }) else {
        return false;
    };
    let _guard = CoTaskMem::new(shell_path.0);
    let shell_path = unsafe { shell_path.as_wide() };
    CONTROL_PANEL_GUIDS
        .iter()
        .any(|guid| contains_ascii_ignore_case(shell_path, guid))
}

/// Checks whether a UTF-16 path (`haystack`) contains an ASCII substring (`needle`),
/// ignoring ASCII case, with zero heap allocations.
///
/// # Why a sliding window is used instead of `==` or `to_string()`
///
/// 1. Control Panel parsing paths from Windows vary in format (e.g. `::{26EE...}`,
///    `::{26EE...}\0`, or nested `::{26EE...}\::{21EC...}`), so exact `==` won't work.
/// 2. Converting `PWSTR` -> `String` -> `lowercase` allocates twice on every navigation.
///    Comparing `&[u16]` against ASCII `&[u8]` directly avoids all Rust heap allocations.
///
/// ```text
/// How the matching flow works (e.g. haystack = ::{26EE0668-a00a-44d7-9371-beb064c98683}, needle = 26ee0668-...):
/// │
/// ├── 1. windows(needle.len()) holds a 36-char frame and shifts it right by 1 char each time
/// │      (a GUID is 36 chars long):
/// │      ├──> If haystack.len() < 36 (e.g. C:\Windows is only 10 chars), a 36-char GUID can't
/// │      │    possibly fit inside — the loop runs 0 times and returns false.
/// │      ├──> Window 0 (0..36): [::{26EE0668-a00a-44d7-9371-beb064c98]   -> mismatch, shift right 1
/// │      ├──> Window 1 (1..37):  [:{26EE0668-a00a-44d7-9371-beb064c986]  -> mismatch, shift right 1
/// │      ├──> Window 2 (2..38):   [{26EE0668-a00a-44d7-9371-beb064c9868] -> mismatch, shift right 1
/// │      └──> Window 3 (3..39):    [26EE0668-a00a-44d7-9371-beb064c98683]-> match!
/// │
/// ├── 2. .all() checks all 36 char pairs inside ONE frame:
/// │      ├──> u8::try_from(ch): rejects non-ASCII chars (> 255, e.g. Chinese/emoji) -> false.
/// │      │    (Passing this only means the char fits in a u8, not that it matches the GUID yet.)
/// │      └──> .is_ok_and(|b| b.eq_ignore_ascii_case(&byte)): checks the char actually equals needle
/// │           ignoring case (e.g. 'E' == 'e'). All 36 pairs must be true for .all() to return true.
/// │
/// └── 3. .any() tries frames one by one (Window 0, 1, 2, 3...):
///        └──> As soon as ANY single frame's .all() returns true (all 36 chars matched),
///             .any() stops right away and returns true without checking the remaining frames.
/// ```
pub(crate) fn contains_ascii_ignore_case(haystack: &[u16], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|needle_len_wchar| {
        needle_len_wchar
            .iter()
            .zip(needle)
            .all(|(&single_wchar, &needle_byte)| {
                u8::try_from(single_wchar)
                    .is_ok_and(|single_byte| single_byte.eq_ignore_ascii_case(&needle_byte))
            })
    })
}
