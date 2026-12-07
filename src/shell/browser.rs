//! Safe wrapper around Windows `IExplorerBrowser`.

use crate::core::com::{CoTaskMem, StaBound};
use windows::Win32::Foundation::{E_ABORT, HWND, RECT};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::{
    EBO_ALWAYSNAVIGATE, EBO_NOBORDER, EBO_SHOWFRAMES, ExplorerBrowser, FOLDERSETTINGS, FVM_AUTO,
    FWF_NOHEADERINALLVIEWS, FWF_NOWEBVIEW, FWF_SHOWSELALWAYS, IExplorerBrowser,
    IExplorerBrowserEvents, IExplorerBrowserEvents_Impl, IShellItem, IShellView, SBSP_ABSOLUTE,
    SHCreateItemFromIDList, SHCreateItemFromParsingName, SIGDN_DESKTOPABSOLUTEPARSING,
};
use windows::core::{PCWSTR, Ref, Result, implement, w};

const CONTROL_PANEL_GUIDS: [&[u8]; 2] = [
    b"26ee0668-a00a-44d7-9371-beb064c98683", // Control Panel (Category View)
    b"21ec2020-3aea-1069-a2dd-08002b30309d", // All Control Panel Items
];

/// High-level wrapper managing the native `IExplorerBrowser` lifecycle.
pub struct ShellBrowser {
    browser: IExplorerBrowser,
    cookie: Option<u32>,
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
        on_navigate: impl Fn(&IShellItem) + 'static,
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

        let events: IExplorerBrowserEvents = BrowserEvents {
            on_navigate: StaBound::new(Box::new(on_navigate)),
        }
        .into();
        let cookie = unsafe { browser.Advise(&events).ok() };

        Ok(Self { browser, cookie })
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

    /// Navigates the browser to the default initial location (e.g. `C:\`).
    pub fn navigate_to_default(&self) -> Result<()> {
        self.navigate_to_path(w!("C:\\"))
    }

    /// Refreshes the currently active `IShellView`.
    pub fn refresh(&self) -> Result<()> {
        let view: IShellView = unsafe { self.browser.GetCurrentView()? };
        unsafe { view.Refresh() }
    }

    /// Explicitly tears down `IExplorerBrowser` while its host window is still alive.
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

type NavigateCallback = Box<dyn Fn(&IShellItem)>;

// NOTE: #[implement] macro expansion triggers clippy::ref_as_ptr internally.
#[implement(IExplorerBrowserEvents)]
struct BrowserEvents {
    on_navigate: StaBound<NavigateCallback>,
}

impl IExplorerBrowserEvents_Impl for BrowserEvents_Impl {
    fn OnNavigationPending(&self, pidlfolder: *const ITEMIDLIST) -> Result<()> {
        if !pidlfolder.is_null()
            && let Ok(item) = unsafe { SHCreateItemFromIDList::<IShellItem>(pidlfolder) }
            && is_control_panel(&item)
        {
            return Err(E_ABORT.into());
        }
        Ok(())
    }

    fn OnViewCreated(&self, _psv: Ref<IShellView>) -> Result<()> {
        Ok(())
    }

    fn OnNavigationComplete(&self, pidlfolder: *const ITEMIDLIST) -> Result<()> {
        if !pidlfolder.is_null()
            && let Ok(item) = unsafe { SHCreateItemFromIDList::<IShellItem>(pidlfolder) }
        {
            // Send ShellBrowserNavigated message.
            (self.on_navigate.get())(&item);
        }
        Ok(())
    }

    fn OnNavigationFailed(&self, _pidlfolder: *const ITEMIDLIST) -> Result<()> {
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
/// Why a sliding window is used instead of `==` or `to_string()`:
///   1. Control Panel parsing paths from Windows vary in format (e.g. `::{26EE...}`,
///      `::{26EE...}\0`, or nested `::{26EE...}\::{21EC...}`), so exact `==` won't work.
///   2. Converting `PWSTR` -> `String` -> `lowercase` allocates twice on every navigation.
///      Comparing `&[u16]` against ASCII `&[u8]` directly avoids all Rust heap allocations.
///
/// How the matching flow works (e.g. haystack = `::{26EE0668-...}`, needle = `26ee0668-...`):
/// │
/// ├── 1. `windows(needle.len())` cuts 36-char chunks one step at a time
/// │    └──> If `haystack.len() < 36` (e.g. `C:\Windows`), it never enters -> returns `false`
/// │
/// ├── 2. `.any()` drives the sliding window from left to right
/// │    ├──> Window 0 (`::{26EE...`): `.zip(needle)` pairs 1:1, `:` != `2` -> `.all()` returns `false`
/// │    │    └──> `.any()` gets `false`, telling `windows` to slide right by 1 slot
/// │    ├──> Window 1 (`:{26EE0...`), Window 2 (`{26EE06...`) -> mismatch, keep sliding right
/// │    └──> Window 3 (`26EE0668-...`): all 36 chars fit in `u8` (`try_from`) and match `needle`
/// │
/// └── 3. `.all()` returns `true` when all 36 pairs pass (non-ASCII > 255 fails `try_from`)
///      └──> `.any()` immediately short-circuits and returns `true` (Control Panel matched)
fn contains_ascii_ignore_case(haystack: &[u16], needle: &[u8]) -> bool {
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
