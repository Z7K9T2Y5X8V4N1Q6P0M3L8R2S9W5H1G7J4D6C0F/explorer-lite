//! RAII guard for Component Object Model (COM) initialization.

use windows::Win32::System::Com::{
    COINIT, COINIT_APARTMENTTHREADED, CoInitializeEx, CoTaskMemFree, CoUninitialize,
};
use windows::Win32::System::Ole::{OleInitialize, OleUninitialize};
use windows::core::Result;

/// Generic RAII guard for heap allocations returned by Windows COM APIs (`CoTaskMemAlloc`).
#[derive(Debug)]
pub struct CoTaskMem<T>(*mut T);

impl<T> CoTaskMem<T> {
    /// Wraps a raw COM-allocated pointer so it is freed automatically on drop.
    #[must_use]
    pub const fn new(ptr: *mut T) -> Self {
        Self(ptr)
    }

    /// Returns the underlying raw pointer.
    #[must_use]
    pub const fn as_ptr(&self) -> *const T {
        self.0
    }
}

impl<T> Drop for CoTaskMem<T> {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                CoTaskMemFree(Some(self.0.cast()));
            }
        }
    }
}

/// RAII wrapper for initializing and uninitializing COM on the current thread.
#[derive(Debug)]
pub struct ComGuard {
    // Prevents direct construction outside `new()` / `with_flags()`.
    _private: (),
}

impl ComGuard {
    /// Initializes COM with the standard Apartment-Threaded model (STA).
    ///
    /// Shell and UI components in Windows must typically run in an STA apartment.
    pub fn new() -> Result<Self> {
        Self::with_flags(COINIT_APARTMENTTHREADED)
    }

    /// Initializes COM with explicit apartment initialization flags.
    pub fn with_flags(flags: COINIT) -> Result<Self> {
        unsafe {
            CoInitializeEx(None, flags).ok()?;
        }
        Ok(Self { _private: () })
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        unsafe {
            CoUninitialize();
        }
    }
}

/// RAII wrapper for initializing and uninitializing OLE (and STA COM) on the current thread.
///
/// Required on UI threads that host OLE drag-and-drop controls such as `IExplorerBrowser`.
#[derive(Debug)]
pub struct OleGuard {
    _private: (),
}

impl OleGuard {
    /// Initializes OLE and STA COM on the current thread.
    pub fn new() -> Result<Self> {
        unsafe { OleInitialize(None) }?;
        Ok(Self { _private: () })
    }
}

impl Drop for OleGuard {
    fn drop(&mut self) {
        unsafe {
            OleUninitialize();
        }
    }
}
