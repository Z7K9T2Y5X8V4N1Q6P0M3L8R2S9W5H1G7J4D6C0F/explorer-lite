//! Synchronizes the host window title and icon with the active `IShellItem`.

use crate::core::com::CoTaskMem;
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::Storage::FileSystem::FILE_FLAGS_AND_ATTRIBUTES;
use windows::Win32::UI::Shell::{
    IShellItem, SHFILEINFOW, SHGFI_FLAGS, SHGFI_ICON, SHGFI_LARGEICON, SHGFI_PIDL, SHGFI_SMALLICON,
    SHGetFileInfoW, SHGetIDListFromObject, SIGDN_FILESYSPATH, SIGDN_NORMALDISPLAY,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DestroyIcon, HICON, ICON_BIG, ICON_SMALL, SendMessageW, SetWindowTextW, WM_SETICON,
};
use windows::core::PCWSTR;
use winreg::RegKey;
use winreg::enums::HKEY_CURRENT_USER;

/// RAII wrapper that destroys an `HICON` when replaced or dropped.
#[derive(Default)]
struct OwnedIcon(HICON);

impl Drop for OwnedIcon {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = DestroyIcon(self.0);
            }
        }
    }
}

/// Manages the host window's dynamic title and small/large folder icons.
#[derive(Default)]
pub struct WindowAppearance {
    small_icon: OwnedIcon,
    large_icon: OwnedIcon,
}

impl WindowAppearance {
    /// Updates both the window title and icons to match `item`.
    pub fn update(&mut self, hwnd: HWND, item: &IShellItem) {
        update_window_title(hwnd, item);
        self.update_window_icons(hwnd, item);
    }

    fn update_window_icons(&mut self, hwnd: HWND, item: &IShellItem) {
        let (new_small, new_large) = match unsafe { SHGetIDListFromObject(item) } {
            Ok(raw_pidl) => {
                let pidl = CoTaskMem::new(raw_pidl);
                (
                    extract_icon(pidl.as_ptr().cast(), SHGFI_SMALLICON),
                    extract_icon(pidl.as_ptr().cast(), SHGFI_LARGEICON),
                )
            }
            Err(err) => {
                log::warn!("SHGetIDListFromObject failed: {err:?}");
                (HICON::default(), HICON::default())
            }
        };

        // Always send `WM_SETICON` (passing 0 restores the default class icon on failure)
        // and replace `OwnedIcon` so the previous folder's icon is never left stale.
        unsafe {
            let _ = SendMessageW(
                hwnd,
                WM_SETICON,
                Some(WPARAM(ICON_SMALL as usize)),
                Some(LPARAM(new_small.0 as isize)),
            );
            let _ = SendMessageW(
                hwnd,
                WM_SETICON,
                Some(WPARAM(ICON_BIG as usize)),
                Some(LPARAM(new_large.0 as isize)),
            );
        }

        self.small_icon = OwnedIcon(new_small);
        self.large_icon = OwnedIcon(new_large);
    }
}

fn extract_icon(pidl: *const u16, size_flag: SHGFI_FLAGS) -> HICON {
    let mut sfi = SHFILEINFOW::default();
    let ok = unsafe {
        SHGetFileInfoW(
            PCWSTR(pidl),
            FILE_FLAGS_AND_ATTRIBUTES(0),
            Some(&raw mut sfi),
            size_of::<SHFILEINFOW>() as u32,
            SHGFI_PIDL | SHGFI_ICON | size_flag,
        )
    };
    if ok != 0 { sfi.hIcon } else { HICON::default() }
}

fn should_show_full_path_in_title() -> bool {
    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    hkcu.open_subkey("Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\CabinetState")
        .and_then(|key| key.get_value::<u32, _>("FullPath"))
        .is_ok_and(|val| val == 1)
}

fn update_window_title(hwnd: HWND, item: &IShellItem) {
    let title = if should_show_full_path_in_title() {
        unsafe {
            item.GetDisplayName(SIGDN_FILESYSPATH)
                .or_else(|_| item.GetDisplayName(SIGDN_NORMALDISPLAY))
        }
    } else {
        unsafe { item.GetDisplayName(SIGDN_NORMALDISPLAY) }
    };

    if let Ok(title) = title {
        let _guard = CoTaskMem::new(title.0);
        if let Err(err) = unsafe { SetWindowTextW(hwnd, title) } {
            log::warn!("SetWindowTextW failed: {err:?}");
        }
    }
}
