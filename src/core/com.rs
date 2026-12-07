//! RAII guard for Component Object Model (COM) initialization.

use std::mem::ManuallyDrop;
use std::thread::{self, ThreadId};
use windows::Win32::System::Com::{
    COINIT, COINIT_APARTMENTTHREADED, CoInitializeEx, CoTaskMemFree, CoUninitialize,
};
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

/// Single-threaded safety cage built to bypass `windows-core`'s rigid `#[implement]` macro.
///
/// ### Why this cursed thing exists:
/// 1. Classic Win32 Shell/UI COM components (`IFileDialog`, `IExplorerBrowser`) are strictly
///    single-threaded (STA). They naturally contain non-thread-safe stuff like `Rc`, `Cell`,
///    and raw `IShellItem` pointers that physically cannot implement `Send` or `Sync`.
/// 2. But the new `#[implement]` macro is dogmatic: it demands all structs be `Send + Sync`,
///    refusing to compile otherwise—completely ignoring the reality of legacy single-threaded COM.
///
/// ### The "Double-Game" trick:
/// 1. **To the compiler (The Lie)**:
///    We slap `unsafe impl Send + Sync` on this cage to show a "fake multi-threaded passport",
///    shutting the compiler up so the macro compiles cleanly.
/// 2. **At runtime (The Reality)**:
///    Inside, we physically lock the data to the creator thread using two instant-kill tripwires:
///    - **Accessing (`.get()`)**: Checks caller thread ID. If a foreign thread dares touch it,
///      it panics immediately instead of allowing silent, catastrophic memory corruption.
///    - **Destruction (`drop()`)**: When passing callbacks to Windows via `.Advise()`, third-party
///      shell extensions (e.g. cloud drive sync engines, context menu handlers, AV scanners) often
///      increment the COM reference count (via `IUnknown::AddRef`) and pass the interface to their
///      background worker threads.
///      If we navigate away or close the app while they still hold a reference, they become the
///      *last* ones to release it (`IUnknown::Release`), meaning their random background worker thread will
///      be the one executing `drop()`!
///      [`ManuallyDrop`] strips Rust's automatic cleanup so we can intercept this. If a foreign thread
///      tries to bury our UI data while running, we panic immediately to catch the bug in development.
///      (And if it happens during process shutdown, who cares—the process is terminating anyway!)
pub struct StaBound<T> {
    thread_id: ThreadId,
    value: ManuallyDrop<T>,
}

impl<T> StaBound<T> {
    /// Wraps `value`, tattooing the current thread ID as the only authorized owner.
    #[must_use]
    pub fn new(value: T) -> Self {
        Self {
            thread_id: thread::current().id(),
            value: ManuallyDrop::new(value),
        }
    }

    /// Borrows the inner value after checking the thread passport.
    ///
    /// # Panics
    /// Panics instantly if called from any thread other than the one that created this `StaBound`.
    #[must_use]
    pub fn get(&self) -> &T {
        assert_eq!(
            thread::current().id(),
            self.thread_id,
            "StaBound value accessed from a non-owning thread"
        );
        &self.value
    }
}

impl<T> Drop for StaBound<T> {
    fn drop(&mut self) {
        assert_eq!(
            thread::current().id(),
            self.thread_id,
            "StaBound value dropped from a non-owning thread"
        );
        unsafe {
            ManuallyDrop::drop(&mut self.value);
        }
    }
}

// SAFETY: A deliberate lie to satisfy the compiler's macro. Real safety is enforced at runtime
// via the `assert_eq!` tripwires above, ensuring zero cross-thread access or deallocation can ever succeed.
unsafe impl<T> Send for StaBound<T> {}
unsafe impl<T> Sync for StaBound<T> {}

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
