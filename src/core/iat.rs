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

/// Patches all standard and delay-load IAT entries in `module` that import `target_proc` by name,
/// redirecting them to `replacement`. Returns the number of patched entries.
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
