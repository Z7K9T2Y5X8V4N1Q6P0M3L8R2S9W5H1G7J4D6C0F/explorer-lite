# System Theme Hot-Switch Flow

When Windows toggles between Light and Dark mode while `explorer-lite` is running, standard Win32 controls (address bar, toolbar, navigation tree, status bar) can repaint via broadcast messages, but `IExplorerBrowser`'s file view (`SHELLDLL_DefView` / `DirectUIHWND`) caches its system color palette at view creation time.

Because `IShellView::Refresh()` and `BrowseToObject()` to the same folder reuse the existing `IShellView` (`DirectUIHWND`), `AppController` debounces rapid toggles and safely tears down and recreates `ShellBrowser` only when no navigation is in flight.

---

## Hot-Switch & Debounced Rebuild Flow

```mermaid
flowchart TD
    A["WM_SETTINGCHANGE (ImmersiveColorSet)"] --> B0["theme::refresh_dark_mode_state() (update global DARK_MODE)"]
    B0 --> B{"WINDOW_DARK_MODE changed on this thread?"}
    B -- No --> Z1["Ignore"]
    B -- Yes --> C["refresh_window_theme(hwnd, lparam)"]
    C --> C1["Update GCLP_HBRBACKGROUND & forward WM_SYSCOLORCHANGE / WM_THEMECHANGED / WM_SETTINGCHANGE to children"]
    C1 --> D["on_theme_changed(hwnd): SetTimer 300ms"]

    D --> E["on_timer(THEME_REBUILD_TIMER_ID): KillTimer"]
    E --> K["rebuild_shell_browser_if_needed(hwnd)"]
    K --> F{"shell_browser_dark_mode == theme::is_dark_mode()"}
    F -- Yes --> Z2["Clear pending_theme_rebuild & skip"]
    F -- No --> G{"shell_browser.is_navigating()"}

    G -- Yes --> H["Set pending_theme_rebuild = true (defer)"]
    H --> I["Async navigation finishes -> drain_events() -> flush_pending_browse()"]
    I --> J{"!is_navigating && pending_theme_rebuild"}
    J --> |"Yes"| K

    G -- No --> L["target = pending_browse.take().or_else(current_folder)"]
    L --> M["old_browser.destroy() -> create_shell_browser()"]
    M --> N["Update shell_browser_dark_mode & silent browse_to_item(target)"]
```

---

## Key Invariants

1. **Why we need BOTH `DARK_MODE` (global) and `WINDOW_DARK_MODE` (per-thread)**:
   - `DARK_MODE` tells painting hooks (`hook.rs`) what theme the system is using **now**.
   - It does **not** track whether each individual window has already repainted for it.
   - Without `WINDOW_DARK_MODE`, we would either:
     - **Trust `refresh_dark_mode_state()`'s return value**: in multi-window processes, the first window flips `DARK_MODE` and gets `true`, while later windows see the already-updated value, get `false`, and never refresh.
     - **Refresh unconditionally**: duplicate broadcasts where dark/light mode did not actually change would flicker and needlessly rebuild `ShellBrowser`.
   - Storing each window thread's last applied state in `WINDOW_DARK_MODE` (initialized in `WM_CREATE`) lets every window check `old != Some(current)` on its own.
2. **Why `ShellBrowser` must be recreated instead of refreshed**:
   `DirectUIHWND` caches `GetSysColor*` values when `IShellView` is created. Sending `WM_SYSCOLORCHANGE` / `WM_THEMECHANGED` / `WM_SETTINGCHANGE`, calling `IShellView::Refresh()`, or calling `BrowseToObject()` on the same folder all reuse the existing `IShellView` without rebuilding its palette.
3. **Why `SetTimer` (300ms) debouncing is required**:
   Rapidly toggling system themes fires back-to-back `WM_SETTINGCHANGE` events. Rapidly and repeatedly destroying and recreating `IExplorerBrowser` while its internal COM worker threads are mid-initialization can crash inside Windows shell DLLs. The timer collapses bursts and skips rebuilds when the user toggles back to the original theme.
4. **Why `pending_theme_rebuild` gates on `!is_navigating()`**:
   On slow disks or network folders where an async `BrowseToObject` takes longer than 300ms, `on_timer` must not destroy `IExplorerBrowser` mid-navigation. Deferring via `pending_theme_rebuild` until `flush_pending_browse()` guarantees teardown only happens in a quiescent state, while still honoring any queued `pending_browse` target.
