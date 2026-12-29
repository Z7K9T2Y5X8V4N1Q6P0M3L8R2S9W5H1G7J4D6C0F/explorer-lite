# Navigation Synchronization & Anti-Reentrancy

`explorer-lite` embeds two independent Windows Shell controls:

- **Top Address Bar** ([`AddressBar`](../src/shell/dialog.rs)): an `IFileDialog` running on its own dedicated background STA thread.
- **Bottom File View** ([`ShellBrowser`](../src/shell/browser.rs)): an `IExplorerBrowser` hosted on the main UI thread.

Both controls share an annoying quirk: **neither can distinguish between a user-initiated action and a programmatic call (`SetFolder` / `BrowseToObject`)**. Whenever the folder changes, they unconditionally fire `OnFolderChange` / `OnNavigationComplete` once the change finishes. Without echo suppression, the two controls would keep notifying each other in an infinite ping-pong loop.

The sequence diagram and notes below explain both synchronization routes, explicit echo-token suppression, and how rapid-input race conditions are prevented.

---

## Synchronization & Anti-Reentrancy Flow

```mermaid
sequenceDiagram
    autonumber
    participant User
    participant Main as Main Thread<br/>(AppController / ShellBrowser)
    participant Queue as EventQueue<br/>(WM_APP_EVENT)
    participant STA as AddressBar STA Thread<br/>(IFileDialog)

    rect rgb(235, 245, 255)
        Note over User,STA: Route 1: Navigation from Address Bar (Path / Breadcrumb / Backspace & Alt+Arrows in View)
        opt Backspace or Alt+Left/Right/Up pressed in IShellView (translate_accelerator)
            User->>Main: Tap or hold Backspace / Alt+Left/Right/Up
            Main->>Main: Check NAV_KEY_COOLDOWN (180ms) && !is_navigating()
            Main->>STA: PostMessageW(WM_APP_GO_BACK / _FORWARD / _UP)
            STA->>STA: click_toolbar_button() -> WM_COMMAND
        end

        User->>STA: Type path / click breadcrumb (or handle WM_APP_GO_*)
        STA->>STA: DialogEvents::OnFolderChange() fires
        STA->>Queue: Push AddressBarNavigated(folder) + post WM_APP_EVENT

        Queue->>Main: drain_events() pops AddressBarNavigated
        Main->>Main: Call browse_or_defer(folder)
        alt ShellBrowser is busy (is_navigating() or ERROR_BUSY)
            Main->>Main: Store/overwrite in pending_browse (coalesce to latest)
        else ShellBrowser is idle
            Main->>Main: browse_to_item() -> OnNavigationPending (navigating = true)
            Main->>Main: Record ignore_next_browse_echo = Some(folder)
            Main->>Main: Update current_folder, appearance, play sound
            Main-->>Queue: OnNavigationComplete (navigating = false)<br/>pushes ShellBrowserNavigated(folder)
            Queue->>Main: drain_events() pops ShellBrowserNavigated
            Main->>Main: Matches & clears ignore_next_browse_echo (is_echo == true) -> drop
            Main->>Main: flush_pending_browse() -> dispatch pending_browse if set
        end
    end

    rect rgb(240, 250, 240)
        Note over User,STA: Route 2: Navigation from File View (Double-click / Tree / Back & Forward)
        User->>Main: Double-click folder (or shortcut) in IShellView
        Main->>Main: OnNavigationPending (navigating = true)
        Main-->>Queue: OnNavigationComplete (navigating = false)<br/>pushes ShellBrowserNavigated(item)

        Queue->>Main: drain_events() pops ShellBrowserNavigated
        Main->>Main: ignore_next_browse_echo does not match (is_echo == false)
        Main->>Main: Update current_folder, appearance, play sound
        opt Folder actually changed (!is_current_folder(item))
            Main->>STA: Call address_bar.set_folder(item)
            Note right of Main: Records item in ignore_next_folder_echo<br/>then posts WM_APP_SET_FOLDER
            STA->>STA: Execute IFileDialog::SetFolder(item)
            STA->>STA: DialogEvents::OnFolderChange() fires (echo)
            STA->>STA: Matches & clears ignore_next_folder_echo (is_echo == true) -> swallowed
        end
    end
```

---

## Key Design Rationale (With Concrete Examples)

### 1. Why Both Routes Use Explicit Echo Tokens (`ignore_next_*_echo`)

Simply put, without echo suppression, each side's programmatic sync call triggers the other side's callback and bounces back into an infinite loop:

- **Starting from Address Bar**:
  `AddressBar (click breadcrumb / enter path)` → `OnFolderChange` → `AddressBarNavigated` → `BrowseToObject` → `OnNavigationComplete` → `ShellBrowserNavigated` → _(would call `SetFolder` back on `AddressBar` → infinite loop!)_
- **Starting from File View**:
  `ShellBrowser (double-click folder)` → `OnNavigationComplete` → `ShellBrowserNavigated` → `SetFolder` → `OnFolderChange` → `AddressBarNavigated` → _(would call `BrowseToObject` back on `ShellBrowser` → infinite loop!)_

Both routes break the loop using explicit echo tokens (`ignore_next_browse_echo` and `ignore_next_folder_echo`) instead of guessing from `current_folder` or using a plain `bool` flag:

- **Why `ignore_next_browse_echo` instead of `is_current_folder()`, and why only Route 2 checks `is_current_folder()`**:
  - **Route 1 (`AddressBarNavigated` → `ShellBrowser`) intentionally has NO `is_current_folder()` check**:
    - **Example**: You are in `D:\Projects` and click `Projects` in the breadcrumbs. You _want_ the bottom file view to re-navigate to `D:\Projects`, so we always call `browse_to_item()`, record `ignore_next_browse_echo = Some("D:\Projects")`, and then drop the resulting `ShellBrowserNavigated` echo when `ignore_next_browse_echo` matches.
  - **Route 2 (`ShellBrowserNavigated` → `AddressBar`) DOES check `folder_changed = !is_current_folder()` — but only to skip redundant `SetFolder` calls, NOT to drop the event**:
    - **Example**: You are in `C:\TESTFOLDER` and double-click a shortcut `.lnk` pointing right back to `C:\TESTFOLDER`.
    - The bottom file view (`ShellBrowser`) **really did re-navigate** (`EBO_ALWAYSNAVIGATE`) and fired `OnNavigationComplete("C:\TESTFOLDER")`.
    - Because `ignore_next_browse_echo` is `None` (`is_echo == false`), `drain_events` knows this was a real user action (not an echo from `AddressBar`), so it **still plays the navigation click sound** as feedback.
    - Next, `!is_current_folder()` sees the top address bar is **already** showing `C:\TESTFOLDER`. Since the address bar is already in sync, we skip sending a redundant cross-thread `address_bar.set_folder("C:\TESTFOLDER")` message.
    - _(If we had used `is_current_folder()` to detect echoes instead of `ignore_next_browse_echo`, this shortcut navigation would have been mistaken for an echo and silently swallowed without even playing the sound.)_

- **Why `ignore_next_folder_echo` compares paths instead of using a simple `bool` flag (Route 2)**:
  - **Example**: Suppose you double-click `D:\Music` in the file view. The main thread calls `address_bar.set_folder("D:\Music")`, which posts `WM_APP_SET_FOLDER` to the background STA thread.
  - Imagine that during the ~10ms while that message is in flight, you quickly type `C:\Windows` in the address bar and press Enter. `IFileDialog` fires `OnFolderChange("C:\Windows")` _before_ processing `SetFolder("D:\Music")`.
  - If we only used a `bool` flag (`ignore_next_change = true`), that genuine user navigation to `C:\Windows` would be mistakenly swallowed as an echo, leaving the address bar at `C:\Windows` while the file view stays at `D:\Music`.
  - Storing the expected item in `ignore_next_folder_echo` and comparing via `SICHINT_CANONICAL` ensures `C:\Windows != D:\Music` is never swallowed, and only the matching `D:\Music` echo is suppressed.
  - **"Show libraries" edge case**: with that Explorer option on, `IFileDialog::SetFolder("C:\Users\User\Pictures")` would redirect to `::{031E4825-...}\Pictures.library-ms`, which never equals the expected item and would be mistaken for a user navigation (the view jumps around). Instead of guessing library membership, the `AddressBar` STA thread opts in via `enable_hide_libraries_for_current_thread()`, and the `NtQueryValueKey` hook in [`hook/nt.rs`](../src/core/hook/nt.rs) answers `System.IsPinnedToNameSpaceTree = 0` for the Libraries CLSID on that thread only, so no redirect ever happens. Other threads (navigation tree, file view) still see the real setting.

---

### 2. Why `pending_browse` Is Needed (Busy Deferral & Coalescing)

`IExplorerBrowser::BrowseToObject` switches views **asynchronously**. If a previous folder (for example, `C:\Windows\System32` or a slow network share) is still loading when `BrowseToObject` is called again, Windows rejects the call with:

> `HRESULT(0x800700AA)` / `ERROR_BUSY` (_"The requested resource is in use."_)

Worse, if `current_folder` were updated before `BrowseToObject` succeeded, the address bar and window title would show the new folder while the file list remained stuck on the old folder (or got corrupted).

To prevent this, [`ShellBrowser`](../src/shell/browser.rs) tracks in-flight navigation via an `AtomicBool` (`OnNavigationPending` sets `true`; `OnNavigationComplete` and `OnNavigationFailed` set `false`), and [`AppController::browse_or_defer`](../src/app/controller.rs) handles busy states in two steps:

1. **Defer instead of forcing**: When `is_navigating()` is `true` (or `BrowseToObject` returns `ERROR_BUSY`), it stores the target in `pending_browse` without touching `current_folder`.
2. **Coalesce to the latest target**: If rapid events `A -> B -> C` arrive while `ShellBrowser` is busy, `pending_browse` is overwritten each time so only `C` remains. Once the active navigation finishes (or fails), `flush_pending_browse()` dispatches `C`.

---

### 3. Why `180ms` `NAV_KEY_COOLDOWN` Is Needed Even With `is_navigating()`

A natural question is: _"If `!shell_browser.is_navigating()` already blocks navigation shortcuts while a folder is loading, why add a `180ms` cooldown at all?"_

The answer is the **async dispatch gap across threads**. Walking through a concrete timeline shows what happens without it:

- **t = 0 ms**: You press `Backspace` or `Alt+Left/Right/Up` in the file view. `translate_accelerator` runs on the main thread and calls `address_bar.go_back()`, `go_forward()`, or `go_up()`, which only posts `WM_APP_GO_BACK` / `WM_APP_GO_FORWARD` / `WM_APP_GO_UP` to the **AddressBar STA thread**. At this moment, `IExplorerBrowser` on the main thread **has not started navigating yet**, so `shell_browser.is_navigating()` is still `false`.
- **t = 1–15 ms (the async gap)**: The message is still in flight — the STA thread wakes up, triggers the matching toolbar button via `click_toolbar_button()` (`WM_COMMAND`), fires `OnFolderChange`, pushes `AddressBarNavigated` into `EventQueue`, and posts `WM_APP_EVENT` back to the main thread. Only when `drain_events` finally calls `BrowseToObject` does `is_navigating()` flip to `true`.
- **What goes wrong without a cooldown**: If you **hold down `Backspace` or `Alt+Left/Right/Up`** (Windows auto-repeats `WM_KEYDOWN` / `WM_SYSKEYDOWN` roughly every 30ms) or tap furiously, several `WM_APP_GO_*` messages get queued into the STA thread during that 1–15ms window while `is_navigating()` is still `false`, causing the address bar to jump multiple levels out of control.

With `NAV_KEY_COOLDOWN` (`180ms`, ~5 steps/sec max):

- **Single press**: First press responds with **zero delay**.
- **Rapid tapping or holding**: Extra keystrokes during the async gap are ignored, while `translate_accelerator` still returns `true` so raw `VK_BACK` / `Alt+Arrow` events never leak into the underlying list view.

---

### 4. Ghost-Event Defense

Events in `EventQueue` cross thread boundaries using `AgileReference<IShellItem>`.

- **Example**: You trigger a navigation in the address bar and immediately close the window (tearing down the `AddressBar` STA thread) or unplug a USB drive before `drain_events` runs.
- When the main thread pops the queued event and calls `resolve()`, the underlying COM object or shell item is already gone. `drain_events` catches the `Err` and discards the stale event cleanly instead of crashing.
