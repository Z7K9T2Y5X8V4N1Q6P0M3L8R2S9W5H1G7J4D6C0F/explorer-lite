//! In-process Import Address Table (IAT) patching for single-module Win32 hooks.

use std::ffi::{CStr, c_void};
use windows::Win32::Foundation::HMODULE;
use windows::Win32::System::Diagnostics::Debug::{
    IMAGE_DIRECTORY_ENTRY_DELAY_IMPORT, IMAGE_DIRECTORY_ENTRY_IMPORT, IMAGE_NT_HEADERS64,
};
use windows::Win32::System::Memory::{PAGE_PROTECTION_FLAGS, PAGE_READWRITE, VirtualProtect};
use windows::Win32::System::SystemServices::{
    IMAGE_DOS_HEADER, IMAGE_DOS_SIGNATURE, IMAGE_IMPORT_BY_NAME, IMAGE_IMPORT_DESCRIPTOR,
    IMAGE_NT_SIGNATURE, IMAGE_ORDINAL_FLAG64,
};
use windows::Win32::System::WindowsProgramming::{IMAGE_DELAYLOAD_DESCRIPTOR, IMAGE_THUNK_DATA64};
use windows::core::Result;

/// Replaces a DLL's imported function address with our own function (IAT Hooking).
///
/// Think of a DLL's IAT (Import Address Table) as its private "phonebook":
///   Whenever `ExplorerFrame.dll` wants to call a Windows API, it looks up the address in this phonebook.
///   Instead of breaking the real Windows API globally (like `retour` does, which would break other
///   windows/dialogs), we sneak into `ExplorerFrame.dll`'s private phonebook and swap the number
///   ONLY for this DLL.
///
/// How we walk through the DLL in memory to find the phonebook:
///
/// `module` -> cast to `*mut u8` (`base`)
/// │   Why `u8`? `ptr.add(n)` moves by `n * size_of::<self_type>()`.
/// │   With `u8` (1 byte), `base.add(rva)` moves by exact bytes: `base + rva`.
/// │
/// ├── 1. Check the front door (Make sure it's a real 64-bit Windows DLL)
/// │    ├──> `base + 0`        -> Old DOS header: check "MZ" magic & get `e_lfanew` (signpost to NT header)
/// │    └──> `base + e_lfanew` -> Modern NT header: check "PE\0\0" magic
/// │
/// ├── 2. Check the "Normal Phonebook" (Standard Imports, slot 1 (`IMAGE_DIRECTORY_ENTRY_IMPORT`) in `DataDirectory`)
/// │    └──> Loop through each imported DLL card (`desc.add(1)` jumps `1 * size_of::<IMAGE_IMPORT_DESCRIPTOR>() = 20` bytes)
/// │         until we hit an empty card (`Name == 0`):
/// │         ├──> `OriginalFirstThunk` -> Read-only list of function NAMES (used to find who we want)
/// │         └──> `FirstThunk`         -> Live list of function ADDRESSES (where we actually swap the pointer)
/// │
/// └── 3. Check the "Lazy-Load Phonebook" (Delay-Load Imports, slot 13 (`IMAGE_DIRECTORY_ENTRY_DELAY_IMPORT`) in `DataDirectory`)
///      └──> Same idea, for DLLs that Windows loads lazily on first click instead of at startup.
///           Patching both ensures nothing slips past our hook.
pub fn patch_import_by_name(
    module: HMODULE,
    target_proc: &CStr,
    replacement: *const (),
) -> Result<usize> {
    let base = module.0.cast::<u8>();
    if base.is_null() {
        return Ok(0);
    }

    let dos = unsafe { &*rva_ptr::<IMAGE_DOS_HEADER>(base, 0) };
    if dos.e_magic != IMAGE_DOS_SIGNATURE || dos.e_lfanew <= 0 {
        return Ok(0);
    }

    let nt = unsafe { &*rva_ptr::<IMAGE_NT_HEADERS64>(base, dos.e_lfanew as usize) };
    if nt.Signature != IMAGE_NT_SIGNATURE {
        return Ok(0);
    }

    let mut patched = 0;

    // 1. Standard Import Directory
    let import_dir = nt.OptionalHeader.DataDirectory[IMAGE_DIRECTORY_ENTRY_IMPORT.0 as usize];
    if import_dir.VirtualAddress != 0 {
        let mut desc =
            unsafe { rva_ptr::<IMAGE_IMPORT_DESCRIPTOR>(base, import_dir.VirtualAddress as usize) };
        while unsafe { (*desc).Name } != 0 {
            let names_rva = unsafe { (*desc).Anonymous.OriginalFirstThunk };
            let thunks_rva = unsafe { (*desc).FirstThunk };
            if names_rva != 0 && thunks_rva != 0 {
                patched +=
                    patch_thunk_table(base, names_rva, thunks_rva, target_proc, replacement)?;
            }
            desc = unsafe { desc.add(1) };
        }
    }

    // 2. Delay-Load Import Directory
    let delay_dir = nt.OptionalHeader.DataDirectory[IMAGE_DIRECTORY_ENTRY_DELAY_IMPORT.0 as usize];
    if delay_dir.VirtualAddress != 0 {
        let mut desc = unsafe {
            rva_ptr::<IMAGE_DELAYLOAD_DESCRIPTOR>(base, delay_dir.VirtualAddress as usize)
        };
        while unsafe { (*desc).DllNameRVA } != 0 {
            let names_rva = unsafe { (*desc).ImportNameTableRVA };
            let thunks_rva = unsafe { (*desc).ImportAddressTableRVA };
            if names_rva != 0 && thunks_rva != 0 {
                patched +=
                    patch_thunk_table(base, names_rva, thunks_rva, target_proc, replacement)?;
            }
            desc = unsafe { desc.add(1) };
        }
    }

    Ok(patched)
}

/// Scans the name list and address list side-by-side, swapping the address when the name matches.
///
/// Both lists are rows of 8-byte `IMAGE_THUNK_DATA64` slots (a union that reuses the same 8-byte slot
/// to hold either an offset or a live address). Moving either pointer with `.add(1)` advances by:
///   `1 * size_of::<IMAGE_THUNK_DATA64>() = 8 bytes` (exact 1-to-1 sync between both tables).
///
/// Example layout of what the paired tables might look like in memory:
///
///   `name_entry` (INT - Read-only names)                 `thunk_entry` (IAT - Live jump addresses)
///   ┌──────────────────────────────────────────────┐     ┌───────────────────────────────────────────────┐
///   │ Slot 0: offset -> "`CreateWindowExW`"        │     │ Slot 0: 0x7FFF... (Real Windows addr, keep)   │
///   ├──────────────────────────────────────────────┤     ├───────────────────────────────────────────────┤
///   │ Slot 1: ordinal (ID #42, no string name)     │     │ Slot 1: 0x7FFF... (Skipped, not by name)      │
///   ├──────────────────────────────────────────────┤     ├───────────────────────────────────────────────┤
///   │ Slot 2: offset -> "`GetSystemMetricsForDpi`" │ ->  │ Slot 2: MATCH! Overwrite with `replacement`   │
///   ├──────────────────────────────────────────────┤     ├───────────────────────────────────────────────┤
///   │ Slot 3: offset -> "`DestroyWindow`"          │     │ Slot 3: 0x7FFF... (Real Windows addr, keep)   │
///   ├──────────────────────────────────────────────┤     ├───────────────────────────────────────────────┤
///   │ Slot 4: 0 (All zeros = End of list)          │     │ Slot 4: 0                                     │
///   └──────────────────────────────────────────────┘     └───────────────────────────────────────────────┘
///
/// Inside the loop:
/// ├── 1. Value == 0 -> Reached the end of the list, stop!
/// ├── 2. Check `(ordinal_or_rva & IMAGE_ORDINAL_FLAG64) == 0`:
/// │      - If it matches `IMAGE_ORDINAL_FLAG64` (!= 0), this import is by numeric ID (ordinal), NOT a name.
/// │      - If it equals 0, it did NOT match the ordinal flag -> so it is guaranteed to be an RVA offset
/// │        pointing to a function name!
/// ├── 3. Read the name string at `base + (ordinal_or_rva * size_of::<u8>())`:
/// │      - Directly dereferencing `*import_by_name` would copy the struct by value and truncate the
/// │        `[i8; 1]` C flexible array down to just 1 byte.
/// │      - Doing `&raw const (*import_by_name).Name` (deref then take raw pointer back) tells Rust we only
/// │        want the starting address of the `Name` field without copying or truncating it, so `CStr::from_ptr`
/// │        can freely read past the fake 1-byte length all the way to the `\0` terminator.
/// ├── 4. If `current_proc == target_proc` -> call `overwrite_thunk()` to swap `thunk_entry` with our hook.
/// └── 5. Advance both `name_entry` and `thunk_entry` by `.add(1)` (+8 bytes) to check the next function.
fn patch_thunk_table(
    base: *const u8,
    names_rva: u32,
    thunks_rva: u32,
    target_proc: &CStr,
    replacement: *const (),
) -> Result<usize> {
    let mut name_entry = unsafe { rva_ptr::<IMAGE_THUNK_DATA64>(base, names_rva as usize) };
    let mut thunk_entry = unsafe { rva_ptr_mut::<IMAGE_THUNK_DATA64>(base, thunks_rva as usize) };
    let mut patched = 0;

    loop {
        let ordinal_or_rva = unsafe { (*name_entry).u1.AddressOfData };
        if ordinal_or_rva == 0 {
            break;
        }

        if (ordinal_or_rva & IMAGE_ORDINAL_FLAG64) == 0 {
            let import_by_name =
                unsafe { rva_ptr::<IMAGE_IMPORT_BY_NAME>(base, ordinal_or_rva as usize) };
            let current_proc =
                unsafe { CStr::from_ptr((&raw const (*import_by_name).Name).cast()) };
            if current_proc == target_proc {
                overwrite_thunk(thunk_entry, replacement)?;
                patched += 1;
            }
        }

        name_entry = unsafe { name_entry.add(1) };
        thunk_entry = unsafe { thunk_entry.add(1) };
    }

    Ok(patched)
}

/// Unlocks a read-only IAT slot, writes our hook function address into it, and locks it back up.
///
/// Why `VirtualProtect`?
///   Windows locks IAT memory as read-only for security. Writing to it directly causes a crash.
///
/// Steps:
/// ├── 1. Temporarily set memory to `PAGE_READWRITE`, saving the old lock type in `old_protect`.
/// ├── 2. Overwrite the 8-byte slot with our function's address (`replacement as u64`).
/// └── 3. Restore `old_protect` immediately so memory looks clean and normal again.
fn overwrite_thunk(slot: *mut IMAGE_THUNK_DATA64, replacement: *const ()) -> Result<()> {
    let mut old_protect = PAGE_PROTECTION_FLAGS::default();
    unsafe {
        VirtualProtect(
            slot.cast::<c_void>(),
            size_of::<IMAGE_THUNK_DATA64>(),
            PAGE_READWRITE,
            &raw mut old_protect,
        )?;

        let original_backup = (*slot).u1.Function;
        (*slot).u1.Function = replacement as u64;

        if let Err(err) = VirtualProtect(
            slot.cast::<c_void>(),
            size_of::<IMAGE_THUNK_DATA64>(),
            old_protect,
            &raw mut old_protect,
        ) {
            (*slot).u1.Function = original_backup;
            log::error!("Failed to restore memory protection: {err:?}, rolling back!");
            return Err(err);
        }
    }
    Ok(())
}

unsafe fn rva_ptr<T>(base: *const u8, rva: usize) -> *const T {
    unsafe { base.add(rva).cast::<T>() }
}

unsafe fn rva_ptr_mut<T>(base: *const u8, rva: usize) -> *mut T {
    unsafe { base.add(rva).cast_mut().cast::<T>() }
}
