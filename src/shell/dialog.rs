//! Embedded `IFileOpenDialog` used as the top address bar.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use windows::Win32::Foundation::{E_NOTIMPL, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{CreateRectRgn, SetWindowRgn};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
use windows::Win32::System::Ole::IOleWindow;
use windows::Win32::UI::Controls::{NMHDR, RBN_HEIGHTCHANGE};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::EnableWindow;
use windows::Win32::UI::Shell::{
    DefSubclassProc, FDE_OVERWRITE_RESPONSE, FDE_SHAREVIOLATION_RESPONSE, FDEOR_DEFAULT,
    FDESVR_DEFAULT, FOS_PATHMUSTEXIST, FOS_PICKFOLDERS, FileOpenDialog, IFileDialog,
    IFileDialogEvents, IFileDialogEvents_Impl, IFileOpenDialog, IShellItem, RemoveWindowSubclass,
    SICHINT_CANONICAL, SetWindowSubclass,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GW_CHILD, GW_HWNDNEXT, GWL_EXSTYLE, GWL_STYLE, GetClassNameW, GetClientRect, GetParent,
    GetWindow, GetWindowLongW, GetWindowRect, HWND_BOTTOM, IDCANCEL, IsWindowVisible, MoveWindow,
    PostMessageW, SW_HIDE, SWP_HIDEWINDOW, SWP_NOMOVE, SWP_NOREDRAW, SWP_NOSIZE, SWP_NOZORDER,
    SWP_SHOWWINDOW, SendMessageW, SetParent, SetWindowLongW, ShowWindow, WINDOWPOS, WM_APP,
    WM_COMMAND, WM_NCDESTROY, WM_NOTIFY, WM_SIZE, WM_WINDOWPOSCHANGED, WM_WINDOWPOSCHANGING,
    WS_CAPTION, WS_CHILD, WS_CLIPSIBLINGS, WS_EX_CLIENTEDGE, WS_EX_DLGMODALFRAME, WS_EX_WINDOWEDGE,
    WS_MAXIMIZEBOX, WS_MINIMIZEBOX, WS_POPUP, WS_SYSMENU, WS_THICKFRAME, WS_VISIBLE,
};
use windows::core::{Interface, Ref, Result, implement};

const SUBCLASS_ID: usize = 1;
const FROZEN_CHILD_SUBCLASS_ID: usize = 2;

/// Custom message sent to the host window when the address bar needs a layout update.
pub const WM_APP_LAYOUT: u32 = WM_APP + 1;

/// Wraps an embedded `IFileOpenDialog` clipped down to its top `ReBarWindow32`.
pub struct AddressBar {
    dialog: IFileOpenDialog,
    dlg_hwnd: Rc<Cell<HWND>>,
    rebar_hwnd: Cell<HWND>,
    last_width: Cell<i32>,
    ignore_next_folder: Rc<RefCell<Option<IShellItem>>>,
    cookie: u32,
}

impl Drop for AddressBar {
    fn drop(&mut self) {
        if let Err(err) = unsafe { self.dialog.Unadvise(self.cookie) } {
            log::warn!("IFileDialog::Unadvise failed: {err:?}");
        }
    }
}

impl AddressBar {
    /// Creates an `IFileOpenDialog` configured to embed into `host_hwnd`.
    pub fn new(
        host_hwnd: HWND,
        initial_folder: &IShellItem,
        on_folder_change: impl Fn(&IShellItem) + 'static,
    ) -> Result<Self> {
        let dialog: IFileOpenDialog =
            unsafe { CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)? };

        unsafe {
            dialog.SetOptions(FOS_PATHMUSTEXIST | FOS_PICKFOLDERS)?;
            dialog.SetFolder(initial_folder)?;
        }

        let dlg_hwnd = Rc::new(Cell::new(HWND::default()));
        let ignore_next_folder = Rc::new(RefCell::new(None));
        let events: IFileDialogEvents = DialogEvents {
            host_hwnd,
            dlg_hwnd: Rc::clone(&dlg_hwnd),
            ignore_next_folder: Rc::clone(&ignore_next_folder),
            on_folder_change: Box::new(on_folder_change),
        }
        .into();

        let cookie = unsafe { dialog.Advise(&events)? };
        Ok(Self {
            dialog,
            dlg_hwnd,
            rebar_hwnd: Cell::new(HWND::default()),
            last_width: Cell::new(-1),
            ignore_next_folder,
            cookie,
        })
    }

    /// Runs the embedded dialog loop (`Show(None)` so the host window stays enabled).
    pub fn show(&self) {
        unsafe {
            let _ = self.dialog.Show(None);
        }
    }

    /// Updates the address bar folder to `target`, ignoring the single async echo it triggers.
    pub fn set_folder(&self, target: &IShellItem) -> Result<()> {
        *self.ignore_next_folder.borrow_mut() = Some(target.clone());
        let res = unsafe { self.dialog.SetFolder(target) };
        if res.is_err() {
            *self.ignore_next_folder.borrow_mut() = None;
        }
        res
    }

    /// Returns the embedded dialog `HWND` if attached.
    #[must_use]
    pub fn hwnd(&self) -> HWND {
        self.dlg_hwnd.get()
    }

    /// Resizes the embedded dialog to match the host width.
    pub fn resize(&self, width: i32) {
        let hwnd = self.hwnd();
        if !hwnd.0.is_null() && self.last_width.replace(width) != width {
            unsafe {
                let _ = MoveWindow(hwnd, 0, 0, width, 0, false);
            }
        }
    }

    /// Returns the current physical height of the `ReBarWindow32` address bar.
    #[must_use]
    pub fn height(&self) -> i32 {
        let mut rebar = self.rebar_hwnd.get();
        if rebar.0.is_null() {
            let dlg_hwnd = self.hwnd();
            if !dlg_hwnd.0.is_null()
                && let Some(found) = find_child_by_class(dlg_hwnd, "ReBarWindow32")
            {
                self.rebar_hwnd.set(found);
                rebar = found;
            }
        }
        measure_rebar_height(rebar)
    }

    /// Sends `IDCANCEL` to close the embedded dialog cleanly.
    pub fn close(&self) -> bool {
        let dlg_hwnd = self.hwnd();
        if !dlg_hwnd.0.is_null() {
            unsafe {
                let _ = SendMessageW(
                    dlg_hwnd,
                    WM_COMMAND,
                    Some(WPARAM(IDCANCEL.0 as usize)),
                    Some(LPARAM(0)),
                );
            }
            return true;
        }
        false
    }
}

fn window_dpi(hwnd: HWND) -> i32 {
    let dpi = unsafe { GetDpiForWindow(hwnd) };
    if dpi == 0 { 96 } else { dpi as i32 }
}

fn measure_rebar_height(rebar: HWND) -> i32 {
    if rebar.0.is_null() {
        return 0;
    }
    let mut rect = RECT::default();
    if unsafe { GetWindowRect(rebar, &raw mut rect) }.is_ok() {
        let height = rect.bottom - rect.top;
        // Skip invalid heights (e.g. 0 or just a few pixels) when the control isn't ready yet.
        if height >= 20 {
            return height;
        }
    }
    0
}

fn find_child_by_class(parent: HWND, target: &str) -> Option<HWND> {
    let mut child = unsafe { GetWindow(parent, GW_CHILD).unwrap_or_default() };
    while !child.0.is_null() {
        let mut buf = [0u16; 256];
        let len = unsafe { GetClassNameW(child, &mut buf) };
        let name = &buf[..len as usize];
        if name.len() == target.len()
            && name
                .iter()
                .zip(target.bytes())
                .all(|(&a, b)| a <= 0x7F && (a as u8).eq_ignore_ascii_case(&b))
        {
            return Some(child);
        }

        if let Some(found) = find_child_by_class(child, target) {
            return Some(found);
        }
        child = unsafe { GetWindow(child, GW_HWNDNEXT).unwrap_or_default() };
    }
    None
}

struct SubclassState {
    host_hwnd: HWND,
    rebar_hwnd: HWND,
    top_hwnd: HWND,
    last_rgn_height: i32,
}

impl SubclassState {
    fn ensure_rebar(&mut self, dlg_hwnd: HWND) -> Option<(HWND, HWND)> {
        if self.rebar_hwnd.0.is_null() {
            let rebar = find_child_by_class(dlg_hwnd, "ReBarWindow32")?;
            let mut top = rebar;
            while let Ok(parent) = unsafe { GetParent(top) } {
                if parent == dlg_hwnd || parent.0.is_null() {
                    break;
                }
                top = parent;
            }
            self.rebar_hwnd = rebar;
            self.top_hwnd = top;
        }
        Some((self.rebar_hwnd, self.top_hwnd))
    }

    fn rebar_height(&mut self, dlg_hwnd: HWND) -> i32 {
        self.ensure_rebar(dlg_hwnd)
            .map_or(0, |(rebar, _)| measure_rebar_height(rebar))
    }
}

fn isolate_rebar_only(dlg_hwnd: HWND, state: &mut SubclassState) {
    let bar_height = state.rebar_height(dlg_hwnd);

    // Only update the clip region when the ReBar height actually changes.
    if bar_height > 0 && bar_height != state.last_rgn_height {
        state.last_rgn_height = bar_height;
        let rgn = unsafe { CreateRectRgn(0, 0, 32767, bar_height) };
        unsafe { SetWindowRgn(dlg_hwnd, Some(rgn), false) };
    }

    let Some((_, top)) = state.ensure_rebar(dlg_hwnd) else {
        return;
    };

    let mut child = unsafe { GetWindow(dlg_hwnd, GW_CHILD).unwrap_or_default() };
    while !child.0.is_null() {
        // Only act on children that are currently visible (handles late-shown controls cheaply).
        if child != top && unsafe { IsWindowVisible(child).as_bool() } {
            let _ = unsafe { ShowWindow(child, SW_HIDE) };
            let _ = unsafe { EnableWindow(child, false) };
            let _ = unsafe {
                SetWindowSubclass(child, Some(frozen_child_proc), FROZEN_CHILD_SUBCLASS_ID, 0)
            };
        }
        child = unsafe { GetWindow(child, GW_HWNDNEXT).unwrap_or_default() };
    }
}

// NOTE: #[implement] macro expansion triggers clippy::ref_as_ptr internally.
#[implement(IFileDialogEvents)]
struct DialogEvents {
    host_hwnd: HWND,
    dlg_hwnd: Rc<Cell<HWND>>,
    ignore_next_folder: Rc<RefCell<Option<IShellItem>>>,
    on_folder_change: Box<dyn Fn(&IShellItem)>,
}

impl IFileDialogEvents_Impl for DialogEvents_Impl {
    fn OnFileOk(&self, _pfd: Ref<IFileDialog>) -> Result<()> {
        Err(E_NOTIMPL.into())
    }

    fn OnFolderChanging(&self, _: Ref<IFileDialog>, _: Ref<IShellItem>) -> Result<()> {
        Ok(())
    }

    fn OnFolderChange(&self, pfd: Ref<IFileDialog>) -> Result<()> {
        let dialog = pfd.ok().expect("OnFolderChange received null IFileDialog");

        let mut first_attach = false;
        if self.dlg_hwnd.get().0.is_null()
            && let Ok(ole_win) = dialog.cast::<IOleWindow>()
            && let Ok(dlg_hwnd) = unsafe { ole_win.GetWindow() }
        {
            first_attach = true;
            self.dlg_hwnd.set(dlg_hwnd);

            let style = unsafe { GetWindowLongW(dlg_hwnd, GWL_STYLE) } as u32;
            let new_style = (style
                & !(WS_POPUP.0
                    | WS_CAPTION.0
                    | WS_THICKFRAME.0
                    | WS_MINIMIZEBOX.0
                    | WS_MAXIMIZEBOX.0
                    | WS_SYSMENU.0))
                | WS_CHILD.0
                | WS_VISIBLE.0
                | WS_CLIPSIBLINGS.0;
            unsafe { SetWindowLongW(dlg_hwnd, GWL_STYLE, new_style as i32) };

            let ex_style = unsafe { GetWindowLongW(dlg_hwnd, GWL_EXSTYLE) } as u32;
            let new_ex_style =
                ex_style & !(WS_EX_DLGMODALFRAME.0 | WS_EX_WINDOWEDGE.0 | WS_EX_CLIENTEDGE.0);
            unsafe { SetWindowLongW(dlg_hwnd, GWL_EXSTYLE, new_ex_style as i32) };

            let state = Box::into_raw(Box::new(SubclassState {
                host_hwnd: self.host_hwnd,
                rebar_hwnd: HWND::default(),
                top_hwnd: HWND::default(),
                last_rgn_height: -1,
            }));
            if !unsafe {
                SetWindowSubclass(
                    dlg_hwnd,
                    Some(dlg_subclass_proc),
                    SUBCLASS_ID,
                    state as usize,
                )
                .as_bool()
            } {
                // Reclaim state if subclass registration failed.
                unsafe { drop(Box::from_raw(state)) };
            }
            if let Err(err) = unsafe { SetParent(dlg_hwnd, Some(self.host_hwnd)) } {
                log::error!("IFileDialog::SetParent failed: {err:?}");
            }
            let _ =
                unsafe { PostMessageW(Some(self.host_hwnd), WM_APP_LAYOUT, WPARAM(0), LPARAM(0)) };
        }

        if !first_attach && let Ok(folder) = unsafe { dialog.GetFolder() } {
            let ignored =
                self.ignore_next_folder
                    .borrow_mut()
                    .take()
                    .is_some_and(|expected| unsafe {
                        expected.Compare(&folder, SICHINT_CANONICAL.0 as u32) == Ok(0)
                    });
            if !ignored {
                // Send AddressBarNavigated message.
                (self.on_folder_change)(&folder);
            }
        }
        Ok(())
    }

    fn OnSelectionChange(&self, _: Ref<IFileDialog>) -> Result<()> {
        Ok(())
    }

    fn OnShareViolation(
        &self,
        _: Ref<IFileDialog>,
        _: Ref<IShellItem>,
    ) -> Result<FDE_SHAREVIOLATION_RESPONSE> {
        Ok(FDESVR_DEFAULT)
    }

    fn OnTypeChange(&self, _: Ref<IFileDialog>) -> Result<()> {
        Ok(())
    }

    fn OnOverwrite(
        &self,
        _: Ref<IFileDialog>,
        _: Ref<IShellItem>,
    ) -> Result<FDE_OVERWRITE_RESPONSE> {
        Ok(FDEOR_DEFAULT)
    }
}

unsafe extern "system" fn frozen_child_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    uid_subclass: usize,
    _dw_ref_data: usize,
) -> LRESULT {
    match msg {
        WM_WINDOWPOSCHANGING => {
            let wp = unsafe { &mut *(lparam.0 as *mut WINDOWPOS) };
            wp.flags = (wp.flags & !SWP_SHOWWINDOW)
                | SWP_NOSIZE
                | SWP_NOMOVE
                | SWP_NOREDRAW
                | SWP_HIDEWINDOW;
            return LRESULT(0);
        }
        WM_SIZE => return LRESULT(0),
        WM_NCDESTROY => unsafe {
            let _ = RemoveWindowSubclass(hwnd, Some(frozen_child_proc), uid_subclass);
        },
        _ => {}
    }

    unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) }
}

unsafe extern "system" fn dlg_subclass_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    uid_subclass: usize,
    dw_ref_data: usize,
) -> LRESULT {
    match msg {
        WM_WINDOWPOSCHANGING => {
            let wp = unsafe { &mut *(lparam.0 as *mut WINDOWPOS) };
            if let Ok(host_hwnd) = unsafe { GetParent(hwnd) } {
                let mut rect = RECT::default();
                if unsafe { GetClientRect(host_hwnd, &raw mut rect) }.is_ok() {
                    wp.x = 0;
                    wp.y = 0;
                    wp.cx = rect.right - rect.left;
                    wp.cy = 500 * window_dpi(host_hwnd) / 96;
                    wp.hwndInsertAfter = HWND_BOTTOM;
                    wp.flags &= !(SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER);
                }
            }
        }
        WM_WINDOWPOSCHANGED => {
            let res = unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) };
            if let Some(state) = unsafe { (dw_ref_data as *mut SubclassState).as_mut() } {
                isolate_rebar_only(hwnd, state);
            }
            return res;
        }
        WM_NOTIFY => {
            let nmhdr = unsafe { &*(lparam.0 as *const NMHDR) };
            if nmhdr.code == RBN_HEIGHTCHANGE
                && let Some(state) = unsafe { (dw_ref_data as *mut SubclassState).as_mut() }
            {
                isolate_rebar_only(hwnd, state);
                unsafe {
                    let _ =
                        PostMessageW(Some(state.host_hwnd), WM_APP_LAYOUT, WPARAM(0), LPARAM(0));
                }
            }
        }
        WM_NCDESTROY => unsafe {
            let _ = RemoveWindowSubclass(hwnd, Some(dlg_subclass_proc), uid_subclass);
            if dw_ref_data != 0 {
                drop(Box::from_raw(dw_ref_data as *mut SubclassState));
            }
        },
        _ => {}
    }

    unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) }
}
