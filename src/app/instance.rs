//! Single-instance guard and cross-process launch forwarding.

use crate::app::coordinator::{IPC_WINDOW_CLASS_NAME, WM_APP_NEW_WINDOW};
use windows::Win32::Foundation::{
    CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE, LPARAM, WAIT_OBJECT_0, WPARAM,
};
use windows::Win32::System::Threading::{
    CreateEventW, CreateMutexW, SetEvent, WaitForSingleObject,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AllowSetForegroundWindow, FindWindowW, GetWindowThreadProcessId, PostMessageW,
};
use windows::core::{PCWSTR, Result, w};

const SINGLE_INSTANCE_MUTEX: PCWSTR =
    w!("Local\\ExplorerLite.SingleInstance.Z7K9T2Y5X8V4N1Q6P0M3L8R2S9W5H1G7J4D6C0F");
const IPC_READY_EVENT: PCWSTR =
    w!("Local\\ExplorerLite.IpcReady.Z7K9T2Y5X8V4N1Q6P0M3L8R2S9W5H1G7J4D6C0F");
const IPC_READY_TIMEOUT_MS: u32 = 3000;

struct HandleGuard(HANDLE);

impl Drop for HandleGuard {
    fn drop(&mut self) {
        if !self.0.0.is_null() {
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

pub(crate) struct InstanceGuard {
    _mutex: HandleGuard,
    ready_event: HandleGuard,
}

impl InstanceGuard {
    pub(crate) fn signal_ipc_ready(&self) {
        unsafe {
            let _ = SetEvent(self.ready_event.0);
        }
    }
}

pub(crate) enum InstanceAcquire {
    Primary(InstanceGuard),
    ForwardedToExisting,
}

/// Checks whether an Explorer Lite instance is already running.
///
/// Returns `ForwardedToExisting` if we told the running instance to open a new window
/// (so this process can exit), or `Primary` if this process should run as the main instance.
///
/// # Flow
///
/// ```text
/// │
/// ├── 1. Create or open the named mutex (CreateMutexW):
/// │    ├── No error               -> we're the first instance (`mutex_exists == false`).
/// │    └── ERROR_ALREADY_EXISTS   -> another instance already created it (`mutex_exists == true`).
/// │    (Note: `HandleGuard` keeps the mutex handle open for the app's lifetime so the mutex
/// │     stays alive, and closes it automatically on exit.)
/// │
/// ├── 2. Create or open the shared `ready_event` (CreateEventW, manual-reset = true, initial = false):
/// │    ├── Where it lives: it's a Windows kernel object (not inside any single process's memory).
/// │    │                   The `Local\` prefix scopes it to the current user login session, and
/// │    │                   Windows automatically destroys it once every process closes its handle.
/// │    ├── What it's for: doesn't carry messages itself — it only tells later launches:
/// │    │                  "the primary's IPC window is ready; go call FindWindowW and post to it."
/// │    ├── Despite the name `CreateEventW`, all launches run this exact same line:
/// │    │   ├── 1st launch: no event named IPC_READY_EVENT exists yet -> Windows creates a new one
/// │    │   │               in the unsignaled (false) state until `signal_ipc_ready()` is called.
/// │    │   └── 2nd+ launch: an event with that exact name already exists -> Windows does NOT create
/// │    │                    a second one and does NOT reset it to `false`. It just returns a handle
/// │    │                    pointing to the exact same event object so both processes share state.
/// │    └── Why manual-reset = true?
/// │        ├── false (auto-reset): once WaitForSingleObject returns WAIT_OBJECT_0 to the 2nd launch,
/// │        │                       Windows automatically resets it back to unsignaled — so a 3rd
/// │        │                       launch would wait 3s and time out.
/// │        └── true (manual-reset): once signaled, it stays signaled unless we call ResetEvent,
/// │                                 so the 2nd, 3rd, 4th... launches all pass in 0ms.
/// │
/// └── 3. Forward to existing instance, or fall back to becoming `Primary`:
///      ├── `mutex_exists && notify_existing_instance()` == true  -> return `ForwardedToExisting` (caller exits).
///      └── Otherwise (1st launch, or forwarding timed out/failed) -> wrap both handles in `InstanceGuard`
///                                                                    and return `Primary` so they stay alive
///                                                                    while this instance runs.
/// ```
pub(crate) fn try_acquire_single_instance() -> Result<InstanceAcquire> {
    let mutex = HandleGuard(unsafe { CreateMutexW(None, false, SINGLE_INSTANCE_MUTEX)? });
    let mutex_exists = unsafe { GetLastError() } == ERROR_ALREADY_EXISTS;

    let ready_event = HandleGuard(unsafe { CreateEventW(None, true, false, IPC_READY_EVENT)? });
    if mutex_exists && notify_existing_instance(ready_event.0) {
        return Ok(InstanceAcquire::ForwardedToExisting);
    }

    Ok(InstanceAcquire::Primary(InstanceGuard {
        _mutex: mutex,
        ready_event,
    }))
}

/// Forwards a "new window" request to an already-running primary instance.
///
/// Returns `true` if the request was posted (so this process can exit immediately),
/// or `false` if forwarding failed (so this process falls back to launching directly).
///
/// # Flow
///
/// ```text
/// │
/// ├── 1. Wait for `ready_event` (WaitForSingleObject, max 3000ms):
/// │    ├── Already running -> returns WAIT_OBJECT_0 immediately (0ms).
/// │    ├── Still starting  -> e.g., app wasn't open yet and user launches it multiple times
/// │    │                      at once (or cold start is slow). `try_acquire_single_instance()`
/// │    │                      acquires the mutex and creates `ready_event` (unsignaled) BEFORE
/// │    │                      hooks, OLE, and the IPC window:
/// │    │                        t=0ms:  1st launch grabs mutex, still running HookGuard/OleGuard init
/// │    │                        t=5ms:  2nd/3rd launch sees mutex exists -> waits here
/// │    │                        t=50ms: 1st launch creates IPC window & calls signal_ipc_ready()
/// │    │                                -> waiting launches wake up (so FindWindowW won't miss)
/// │    └── Timeout/error   -> e.g., primary hung or crashed before calling signal_ipc_ready();
/// │                           logs a warning and returns false to launch directly.
/// │
/// ├── 2. Find the primary's IPC window (FindWindowW by IPC_WINDOW_CLASS_NAME):
/// │    └── If missing or null (e.g., primary somehow got closed right after signaling ready),
/// │        logs a warning and returns false to launch directly.
/// │
/// ├── 3. Grant foreground focus rights to the primary PID (AllowSetForegroundWindow):
/// │    └── e.g., user was working in Chrome, then launched a second instance of Explorer Lite.
/// │        Windows blocks background processes from stealing focus, so we manually hand this
/// │        new launch's focus right over to the primary PID — letting the new window pop to
/// │        the front instead of only flashing in the taskbar.
/// │
/// └── 4. Post `WM_APP_NEW_WINDOW` to `ipc_hwnd` (PostMessageW):
///      ├── Ok  -> returns true  (caller exits; primary opens the new window)
///      └── Err -> returns false (caller falls back to launching directly)
/// ```
fn notify_existing_instance(ready_event: HANDLE) -> bool {
    let wait = unsafe { WaitForSingleObject(ready_event, IPC_READY_TIMEOUT_MS) };
    if wait != WAIT_OBJECT_0 {
        log::warn!("Timed out waiting for existing instance IPC window; launching directly");
        return false;
    }

    let Ok(ipc_hwnd) = (unsafe { FindWindowW(IPC_WINDOW_CLASS_NAME, None) }) else {
        log::warn!("Existing instance signaled ready, but IPC window was not found");
        return false;
    };
    if ipc_hwnd.0.is_null() {
        return false;
    }

    let mut pid = 0u32;
    unsafe {
        let _ = GetWindowThreadProcessId(ipc_hwnd, Some(&raw mut pid));
        if pid != 0 {
            let _ = AllowSetForegroundWindow(pid);
        }
    }

    unsafe { PostMessageW(Some(ipc_hwnd), WM_APP_NEW_WINDOW, WPARAM(0), LPARAM(0)) }.is_ok()
}
