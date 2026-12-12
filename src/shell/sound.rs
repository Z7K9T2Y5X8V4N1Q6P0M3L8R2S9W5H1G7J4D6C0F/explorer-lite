//! Plays Windows system navigation sounds when changing directories.

use windows::Win32::Foundation::{ERROR_SUCCESS, MAX_PATH};
use windows::Win32::Media::Audio::{PlaySoundW, SND_ASYNC, SND_FILENAME, SND_NODEFAULT};
use windows::Win32::System::Environment::ExpandEnvironmentStringsW;
use windows::Win32::System::Registry::{
    HKEY_CURRENT_USER, RRF_RT_REG_EXPAND_SZ, RRF_RT_REG_SZ, RegGetValueW,
};
use windows::core::{PCWSTR, w};

const NAVIGATING_SOUND_KEY: PCWSTR = w!(r"AppEvents\Schemes\Apps\Explorer\Navigating\.Current");

/// Plays the Windows "Start Navigation" sound if configured in the current user's sound scheme.
pub fn play_navigation_sound() {
    let mut raw_buf = [0u16; MAX_PATH as usize];
    let Some(raw_len) = read_navigation_sound_utf16(&mut raw_buf) else {
        return;
    };

    let mut expanded_buf = [0u16; MAX_PATH as usize];
    let sound_path = if raw_buf[..raw_len].contains(&(b'%' as u16))
        && let Some(expanded_len) =
            expand_environment_strings_utf16(&raw_buf[..=raw_len], &mut expanded_buf)
    {
        if trim_utf16_in_place(&mut expanded_buf, expanded_len) == 0 {
            return;
        }

        expanded_buf.as_ptr()
    } else {
        if trim_utf16_in_place(&mut raw_buf, raw_len) == 0 {
            return;
        }

        raw_buf.as_ptr()
    };

    unsafe {
        let _ = PlaySoundW(
            PCWSTR(sound_path),
            None,
            SND_FILENAME | SND_ASYNC | SND_NODEFAULT,
        );
    }
}

/// Reads the null-terminated UTF-16 path into `buf` and returns its length excluding the NUL.
fn read_navigation_sound_utf16(buf: &mut [u16]) -> Option<usize> {
    // 1. Tell Windows the buffer capacity in BYTES (not character count).
    //    Since each `u16` is 2 bytes, capacity in bytes = buf.len() * 2.
    let mut byte_len = (buf.len() * 2) as u32;

    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            NAVIGATING_SOUND_KEY,
            PCWSTR::null(), // Passing NULL queries the unnamed "(Default)" value.
            RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ, // Enforce string types only (filter out DWORD/binary corruptions).
            None,
            Some(buf.as_mut_ptr().cast()), // Raw pointer to our stack buffer.
            Some(&raw mut byte_len), // Windows overwrites this with the ACTUAL written size in BYTES.
        )
    };

    // If the key is missing, type-mismatched, or access denied, bail out cleanly.
    if status != ERROR_SUCCESS {
        return None;
    }

    // NOTE: `byte_len` returned by Win32 API is the raw BYTE count (e.g., 86 bytes).
    // Because `buf` is a slice of `u16` (where 1 u16 = 2 bytes), we MUST divide by 2
    // to convert the raw byte count into the actual number of UTF-16 elements.
    // Slicing without `/ 2` would interpret trailing uninitialized memory as valid characters!
    let utf16_len = (byte_len / 2) as usize;

    // Locate the first existing NUL terminator. If missing, fall back to clamping
    // at the safe buffer boundary and manually inject a hard NUL at `buf[str_len]`.
    let str_len = buf[..utf16_len.min(buf.len())]
        .iter()
        .position(|&c| c == 0)
        // Fallback if no NUL was found: clamp the index to the safe upper bound.
        // - `buf.len().saturating_sub(1)` targets the last valid slot.
        // - `.min(...)` ensures we never index beyond the buffer.
        .unwrap_or(utf16_len.min(buf.len().saturating_sub(1)));
    // "If the data has the REG_SZ, REG_MULTI_SZ or REG_EXPAND_SZ type, the string
    //  may not have been stored with the proper null-terminating characters..."
    // REF: https://learn.microsoft.com/en-us/windows/win32/api/winreg/nf-winreg-regqueryvalueexw
    buf[str_len] = 0; // Ensure hard NUL termination.

    (str_len > 0).then_some(str_len)
}

/// Expands environment variables from a NUL-terminated UTF-16 slice into `dst`.
/// Returns the length excluding the NUL terminator.
fn expand_environment_strings_utf16(src: &[u16], dst: &mut [u16]) -> Option<usize> {
    let written = unsafe { ExpandEnvironmentStringsW(PCWSTR(src.as_ptr()), Some(dst)) } as usize;
    // Win32 `ExpandEnvironmentStringsW` return value semantics:
    // 1. Returns 0 on failure.
    // 2. If the destination buffer is too small, it returns the REQUIRED buffer size
    //    (including NUL terminator) which is strictly GREATER than `dst.len()`, without writing.
    // 3. Otherwise, it returns the number of characters stored (including NUL terminator).
    if written == 0 || written > dst.len() {
        return None;
    }
    let str_len = written.saturating_sub(1);
    dst[str_len] = 0;

    (str_len > 0).then_some(str_len)
}

/// Trims leading and trailing ASCII whitespace in place, keeping the buffer NUL-terminated.
///
/// # Zero-Allocation In-Place Trim Workflow
/// ```text
/// 1. Scan range:
///    Find the first and last non-whitespace characters using `.position()` and `.rposition()`.
///    [ ' ', ' ', 'a', 'b', 'c', ' ', ' ' ]
///                ^             ^
///              start=2       idx=4 -> end=5 (due to half-open slice [start..end], we need +1!)
///
/// 2. In-place memory shift (`copy_within`):
///    Slide valid characters `[start..end]` left to index 0, overwriting leading spaces.
///    [ 'a', 'b', 'c', 'b', 'c', ' ', ' ' ]
///      ^===========^
///
/// 3. Seal with NUL terminator (`\0`):
///    Stamp `0` right at `trimmed_len` (5 - 2 = 3).
///    [ 'a', 'b', 'c',  0 , 'c', ' ', ' ' ]
///      └─────────┘    ▲
///       Valid text    Windows stops reading here! (Trailing residue is ignored)
///
/// Final effective string seen by Win32 API: "abc"
/// ```
fn trim_utf16_in_place(buf: &mut [u16], len: usize) -> usize {
    let slice = &buf[..len];
    let start = slice
        .iter()
        .position(|&c| !is_ascii_whitespace_u16(c))
        .unwrap_or(len);
    let end = slice
        .iter()
        .rposition(|&c| !is_ascii_whitespace_u16(c))
        .map_or(start, |idx| idx + 1);

    // Math: trimmed_len = end - start (e.g. 9 - 3 = 6 chars for "   C:\wav").
    // Uses `saturating_sub` to guarantee the result is strictly >= 0 (immune to underflow panic).
    let trimmed_len = end.saturating_sub(start);

    // Only shift memory if:
    // 1. `start > 0`: There are leading spaces to overwrite (e.g. start=3; skips redundant copy if already at index 0).
    // 2. `trimmed_len > 0`: There is actual text payload to shift (e.g. trimmed_len=6; skips no-op shift if pure whitespace).
    if start > 0 && trimmed_len > 0 {
        buf.copy_within(start..end, 0);
    }

    // Why is `buf[trimmed_len] = 0` 100% safe and accurate?
    // Due to 0-based indexing, if a string has N characters (occupying indices 0 to N-1),
    // the very next available slot right behind the payload is EXACTLY at index N.
    // Example: 6 chars ("C:\wav") occupy indices 0..5, so slot [6] is the exact spot for NUL!
    buf[trimmed_len] = 0;
    trimmed_len
}

/// Checks if a UTF-16 code unit corresponds to an ASCII whitespace character.
///
/// Matches the exact definition of Rust's `u8::is_ascii_whitespace`:
///
/// | Hex Range    | ASCII Char | Description                       |
/// |--------------|------------|-----------------------------------|
/// | `0x09`       | `\t`       | Horizontal Tab                    |
/// | `0x0A`       | `\n`       | Line Feed (Newline)               |
/// | `0x0B`       | `\v`       | Vertical Tab                      |
/// | `0x0C`       | `\f`       | Form Feed                         |
/// | `0x0D`       | `\r`       | Carriage Return                   |
/// | `0x20`       | `' '`      | Space (isolated from 0x0D above)  |
const fn is_ascii_whitespace_u16(c: u16) -> bool {
    matches!(c, 0x09..=0x0D | 0x20)
}
