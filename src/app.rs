//! Application lifecycle, window coordination, and event routing.

pub mod controller;
mod coordinator;
mod events;
mod instance;

use crate::core::hook::HookGuard;
use coordinator::{CoordinatorState, create_ipc_window};
use instance::{InstanceAcquire, try_acquire_single_instance};
use windows::Win32::UI::WindowsAndMessaging::{DestroyWindow, DispatchMessageW, GetMessageW, MSG};
use windows::core::Result;

/// Runs the primary application lifecycle and IPC coordinator message loop.
pub fn run() -> Result<()> {
    // 1. Reuse an already running instance instead of keeping a duplicate process alive.
    let instance_guard = match try_acquire_single_instance()? {
        InstanceAcquire::Primary(guard) => guard,
        InstanceAcquire::ForwardedToExisting => return Ok(()),
    };

    // 2. Install process-wide classic appearance and menu hooks once for all windows.
    let _hooks = HookGuard::install()?;

    // 3. Create the hidden IPC coordinator window and wake any waiting secondary launches.
    let mut state = Box::new(CoordinatorState::default());
    let ipc_hwnd = create_ipc_window(&mut state)?;

    // Open the `IPC_READY_EVENT` gate now that `ipc_hwnd` exists so waiting secondary launches
    // can proceed to `FindWindowW`. See the doc comment on `notify_existing_instance` for the
    // waiting and forwarding flow.
    instance_guard.signal_ipc_ready();

    // 4. Spawn the first window thread.
    state.spawn_window_thread(ipc_hwnd);
    // NOTE:
    // If spawning the thread fails, `spawn_window_thread` only logs the error and skips
    // `self.threads.push((window_id, handle))`. Without this guard, we'd enter `GetMessageW`
    // with 0 windows and stay stuck in the background forever (no window to send
    // `WM_APP_WINDOW_EXITED` and tell this coordinator to exit).
    if state.is_empty() {
        unsafe {
            let _ = DestroyWindow(ipc_hwnd);
        }
        return Ok(());
    }

    // 5. Run the message loop for `ipc_hwnd`, keeping the process alive until
    // `handle_window_exited` posts `WM_QUIT` after the last window closes (`GetMessageW` returns 0).
    //
    // # Why a message loop instead of returning or just calling `join()` on the window thread(s)?
    // - Returning from `run()` immediately exits the process and kills all window threads.
    // - Blocking in `join()` leaves nobody reading `ipc_hwnd`'s queue, so duplicate launches
    //   sending `WM_APP_NEW_WINDOW` would be ignored.
    // - `GetMessageW` sleeps at 0% CPU when idle and wakes right away to dispatch incoming
    //   messages (`WM_APP_NEW_WINDOW`, `WM_APP_WINDOW_EXITED`, etc.) to `ipc_wnd_proc`.
    let mut msg = MSG::default();
    loop {
        let ret = unsafe { GetMessageW(&raw mut msg, None, 0, 0).0 };
        match ret {
            0 => break,
            -1 => return Err(windows::core::Error::from_thread()),
            _ => unsafe {
                DispatchMessageW(&raw const msg);
            },
        }
    }

    // Safety net for abnormal exits:
    // - Normal exit: `handle_window_exited()` already removed and joined every thread before
    //   posting `WM_QUIT`, so `self.threads` is empty and this does nothing.
    // - Early `WM_QUIT`: if something externally exits the loop above while window threads are
    //   still running, wait for them to finish teardown instead of killing them mid-exit.
    state.join_all();

    Ok(())
}
