//! Safe wrapper around Windows `IExplorerBrowser`.

use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::{
    EBO_ALWAYSNAVIGATE, EBO_NOBORDER, EBO_SHOWFRAMES, ExplorerBrowser, FOLDERSETTINGS, FVM_AUTO,
    FWF_NOHEADERINALLVIEWS, FWF_NOWEBVIEW, FWF_SHOWSELALWAYS, IExplorerBrowser,
    IExplorerBrowserEvents, IExplorerBrowserEvents_Impl, IShellItem, IShellView, SBSP_ABSOLUTE,
    SHCreateItemFromIDList, SHCreateItemFromParsingName,
};
use windows::core::{PCWSTR, Ref, Result, implement, w};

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
            let _ = browser.SetPropertyBag(w!("ExplorerLite.ViewState"));
        }

        let events: IExplorerBrowserEvents = BrowserEvents {
            on_navigate: Box::new(on_navigate),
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

// NOTE: #[implement] macro expansion triggers clippy::ref_as_ptr internally.
#[implement(IExplorerBrowserEvents)]
struct BrowserEvents {
    on_navigate: Box<dyn Fn(&IShellItem)>,
}

impl IExplorerBrowserEvents_Impl for BrowserEvents_Impl {
    fn OnNavigationPending(&self, _pidlfolder: *const ITEMIDLIST) -> Result<()> {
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
            (self.on_navigate)(&item);
        }
        Ok(())
    }

    fn OnNavigationFailed(&self, _pidlfolder: *const ITEMIDLIST) -> Result<()> {
        Ok(())
    }
}
