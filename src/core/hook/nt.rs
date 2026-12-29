//! `ntdll.dll` hooks for disabling visual styles and per-thread Libraries hiding.

use crate::core::hook::install_detour;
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
use windows::Win32::Foundation::{HANDLE, NTSTATUS, STATUS_ACCESS_DENIED, UNICODE_STRING};
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
use windows::Win32::System::Registry::REG_DWORD;
use windows::core::{Result, s, w};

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

pub(super) fn install() -> Result<()> {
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
    Ok(())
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
