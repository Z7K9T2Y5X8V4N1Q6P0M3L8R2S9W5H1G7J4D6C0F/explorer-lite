//! Classic menu item hooks stripping `MFT_OWNERDRAW`.

use crate::core::hook::install_detour;
use retour::RawDetour;
use std::sync::OnceLock;
use windows::Win32::Foundation::FALSE;
use windows::Win32::UI::WindowsAndMessaging::{HMENU, MENUITEMINFOW, MFT_OWNERDRAW, MIIM_FTYPE};
use windows::core::{BOOL, Result, s, w};

type FnMenuItemInfoW = unsafe extern "system" fn(HMENU, u32, BOOL, *const MENUITEMINFOW) -> BOOL;

static HOOK_SET_MENU_ITEM_INFO: OnceLock<RawDetour> = OnceLock::new();
static HOOK_INSERT_MENU_ITEM_INFO: OnceLock<RawDetour> = OnceLock::new();

pub(super) fn install() -> Result<()> {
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
    Ok(())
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
