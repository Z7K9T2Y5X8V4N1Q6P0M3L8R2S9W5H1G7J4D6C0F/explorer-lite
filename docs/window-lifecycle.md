# Cross-Thread Window & Dialog Lifecycle

`explorer-lite` runs as a **single-process, multi-window** application:

- A **Coordinator Main Thread** holds the process-wide single-instance mutex (`Local\ExplorerLite.SingleInstance`) and manual-reset ready event (`Local\ExplorerLite.IpcReady`), installs process-wide Detour hooks once (`HookGuard::install()`), and owns a hidden `HWND_MESSAGE` IPC window (`ExplorerLiteIpcWClass`).
- Each top-level window runs on its own dedicated **Window UI Thread** (`"explorer-lite-window-{id}"`) with its own `HookGuard::install_thread_msg_preprocess_hook()`, `OleGuard`, [`MainWindow`](../src/ui/window.rs), and [`AppController`](../src/app/controller.rs).
- Each window embeds an `IFileOpenDialog` ([`AddressBar`](../src/shell/dialog.rs)) running on a dedicated background **STA Thread** (`"address-bar-sta"`), because `IFileOpenDialog::Show()` blocks its thread inside a modal loop that would otherwise freeze [`ShellBrowser`](../src/shell/browser.rs) keyboard accelerators (`Ctrl+C`, `Delete`, `F2`, etc.).

---

## Single-Instance Process Reuse Flow

```mermaid
sequenceDiagram
    autonumber
    participant Launch as New Process Launch<br/>(explorer-lite.exe)
    participant Coord as Coordinator Thread<br/>(ExplorerLiteIpcWClass)
    participant Win as Window UI Thread<br/>("explorer-lite-window-{id}")

    Launch->>Launch: CreateMutexW("Local\\ExplorerLite.SingleInstance")<br/>+ CreateEventW("Local\\ExplorerLite.IpcReady", manual-reset)
    alt First instance (primary)
        Launch->>Coord: HookGuard::install() once for process
        Launch->>Coord: Create hidden HWND_MESSAGE IPC window
        Coord->>Coord: signal_ipc_ready() (SetEvent)
        Coord->>Win: spawn_window_thread() -> plan_first_window_placement() -> run_window_thread(..., is_duplicate = false, initial_placement)
        Coord->>Coord: Pump IPC messages until last window exits
    else Already running (secondary)
        Launch->>Launch: WaitForSingleObject(ready_event, 3000ms)
        Launch->>Launch: FindWindowW("ExplorerLiteIpcWClass")
        Launch->>Coord: AllowSetForegroundWindow(pid) + PostMessageW(WM_APP_NEW_WINDOW)
        Launch->>Launch: Exit immediately (0)
        Coord->>Win: spawn_window_thread() -> plan cascaded InitialPlacement -> run_window_thread(..., is_duplicate = true, initial_placement)
        Note right of Win: Cascaded +1 step from pending_anchor (burst) or last activated<br/>surviving window's normal rect#59; brought to foreground
    end

    Win-->>Coord: PostMessageW(WM_APP_WINDOW_ACTIVATED, window_id, hwnd)
    Coord->>Coord: Record HWND, clear pending_anchor if matched or user-activated, move window to back
    Win-->>Coord: PostMessageW(WM_APP_WINDOW_EXITED, window_id)
    Coord->>Coord: Remove & join exited window thread
    opt threads.is_empty() (last window closed)
        Coord->>Coord: DestroyWindow(ipc_hwnd) -> PostQuitMessage(0)
        Coord->>Coord: Process exits cleanly
    end
```

See [`window-cascade.md`](window-cascade.md) for the detailed anchor-tracking sequence and placement/wrap flowcharts.

---

## Per-Window Startup & Shutdown Flow

The sequence diagram below illustrates how a single **Window UI Thread** and its **`AddressBar` STA Thread** coordinate during **Startup** (parallel initialization before revealing the window to minimize content flicker) and **Shutdown** (ordered teardown so the child dialog never outlives its parent `HWND`).

```mermaid
sequenceDiagram
    autonumber
    participant Main as Window UI Thread<br/>("explorer-lite-window-{id}" / AppController)
    participant STA as AddressBar STA Thread<br/>("address-bar-sta" / IFileOpenDialog)

    rect rgb(235, 245, 255)
        Note over Main,STA: Startup: Parallel Race & Meetup at WM_APP_LAYOUT
        Main->>Main: install_thread_msg_preprocess_hook() + OleGuard::new()
        Main->>Main: MainWindow::create() -> CreateWindowExW (hidden, no WS_VISIBLE)
        Main->>Main: WM_CREATE -> on_create() creates ShellBrowser::new()
        Main->>STA: AddressBar::new() spawns "address-bar-sta" thread
        Main->>Main: Blocks in wait_for_init() (pumps UI messages via MsgWaitForMultipleObjects)
        Note over Main: Prevents deadlock if COM init queries host_hwnd<br/>via SendMessage (forwarded to host_hwnd)

        STA->>STA: run_dialog_sta_thread(): ComGuard + thread DWM hook
        STA->>STA: Create IFileOpenDialog & advise DialogEvents
        STA-->>Main: init_signal.complete(Ok(())) -> unblocks wait_for_init()
        Note over Main,STA: AddressBar::new() returns (dlg_hwnd is still 0 at this point)

        par Track A: Window UI Thread enters message loop immediately
            Main->>Main: MainWindow::create() returns -> run_message_loop()
            Note right of Main: IShellView::TranslateAccelerator<br/>shortcuts are active immediately
        and Track B: STA Thread enters modal dialog loop
            STA->>STA: dialog.Show(None) blocks inside modal loop
            STA->>STA: First DialogEvents::OnFolderChange() fires (dlg_hwnd born)
            STA->>STA: Strip popup borders/titlebar -> convert to WS_CHILD
            STA->>STA: SetParent(dlg_hwnd, host_hwnd)
            opt Early jump queued before dlg_hwnd existed
                STA->>STA: Re-post WM_APP_SET_FOLDER so early jump is not lost
            end
            STA-->>Main: PostMessageW(host_hwnd, WM_APP_LAYOUT)
        end

        Main->>Main: on_app_message(WM_APP_LAYOUT)
        Main->>Main: apply_window_placement(hwnd, initial_placement) & layout both controls
        Main->>Main: reveal_window(hwnd, show_cmd, bring_to_front): DWMWA_CLOAK(TRUE) -> ShowWindow + UpdateWindow -> DwmFlush -> DWMWA_CLOAK(FALSE)
        Note over Main,STA: Reused windows also call SetForegroundWindow(hwnd) after uncloaking
    end

    rect rgb(255, 240, 240)
        Note over Main,STA: Shutdown: Hide Instantly, Then Child-First Teardown
        Main->>Main: User triggers WM_CLOSE -> on_close()
        Main->>Main: Save placement (if Shown), set WindowState::Closing & ShowWindow(SW_HIDE)
        Note over Main: Saves before hiding so GetWindowPlacement records<br/>the real showCmd#59; hides immediately for instant exit
        Main-->>STA: address_bar.close() posts WM_APP_CLOSE to dlg_hwnd (returns true, defer destroy)
        STA->>STA: Dismiss popup (EndMenu()) & unwind modal loop (IFileDialog -> IDCANCEL) -> dialog.Show(None) returns
        STA->>STA: Unadvise events & drop(dialog) while host_hwnd is still alive
        STA-->>Main: PostMessageW(host_hwnd, WM_APP_DIALOG_CLOSED) & exit thread

        Main->>Main: on_app_message(WM_APP_DIALOG_CLOSED)
        Main->>Main: address_bar.take() -> Drop calls handle.join() (blocks until STA thread exits)
        Main->>Main: shell_browser.destroy() tears down IExplorerBrowser
        Main->>Main: DestroyWindow(hwnd) -> triggers WM_DESTROY
        Main->>Main: on_destroy() fallback save (if WindowState::Shown) -> PostQuitMessage(0)
        Main-->>Main: PostMessageW(ipc_hwnd, WM_APP_WINDOW_EXITED, window_id) & exit thread
    end
```

---

## Key Invariants

1. **Why `WM_APP_LAYOUT` lays out controls before `reveal_window` (and why `reveal_window` cloaks the window)**:
   Even though `ShowWindow` triggers `WM_SIZE`, laying out both controls while the host window is still hidden ensures they already have the restored placement and exact child bounds before the window is revealed. Wrapping `ShowWindow` + `UpdateWindow` + `DwmFlush` inside `DWMWA_CLOAK` ensures DWM does not present the unpainted initial surface before the first synchronous `WM_PAINT` completes, eliminating the startup white flash.
2. **Why `WM_CLOSE` does not call `DestroyWindow` directly**:
   The `IFileOpenDialog` child window lives on the `"address-bar-sta"` thread. Destroying `host_hwnd` while `dialog.Show(None)` is still running would leave the child dialog with a dangling parent. Instead, `on_close()` saves placement while visible, sets `WindowState::Closing`, hides the window immediately via `ShowWindow(SW_HIDE)` for instant visual exit, posts `WM_APP_CLOSE` to unwind the modal loop, waits for `WM_APP_DIALOG_CLOSED`, joins the STA thread, tears down `ShellBrowser`, and only then calls `DestroyWindow(hwnd)`.
3. **Why `wait_for_init()` pumps UI messages instead of a plain sleep/wait**:
   Inside [`wait_for_init`](../src/shell/dialog.rs#L292), the main thread waits with `MsgWaitForMultipleObjects(..., QS_ALLINPUT)` and pumps `PeekMessageW` / `DispatchMessageW` instead of sleeping. If COM initialization on the STA thread sends a `SendMessage` to `host_hwnd`, Windows pauses the STA thread until `host_hwnd` (on the main thread) handles that message and replies:

```mermaid
sequenceDiagram
    participant STA as Background STA Thread
    participant Main as Main Thread (host_hwnd)

    Note over Main: Inside on_create() -> wait_for_init()
    STA->>STA: CoCreateInstance(IFileOpenDialog)
    STA->>Main: Synchronous SendMessageW(host_hwnd, ...)
    Note over STA: Suspended by Windows!<br/>Cannot proceed until Main replies.

    alt If Main Thread simply slept / blocked on WaitForSingleObject
        Main->>Main: Blocked without pumping queue (never replies)
        STA--xMain: DEADLOCK: STA waits for reply#59; Main waits for init_signal
    else Actual implementation: MsgWaitForMultipleObjects(..., QS_ALLINPUT)
        Main->>Main: PeekMessageW / DispatchMessageW delivers message to host_hwnd
        Main-->>STA: Returns reply from SendMessageW
        Note over STA: Unblocked! Finishes init and sets init_signal.
    end
```
