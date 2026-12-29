# Architecture Overview

`explorer-lite` is a single-binary, single-process, multi-window Windows file manager built directly on Win32 and COM APIs.

This document is a lightweight map of `src/` and its module boundaries. For detailed cross-thread flows and edge cases, follow the links in [Deep-Dive Docs](#deep-dive-docs).

---

## Module Layout

```text
src/
├── main.rs            # Thin binary entry: logger init, app::run(), exit code
├── app.rs             # Process-level startup orchestration and IPC message loop
├── app/
│   ├── instance.rs    # Single-instance mutex/event guard and launch forwarding
│   ├── coordinator.rs # Hidden IPC window, window roster, cascade anchor, thread spawning
│   ├── controller.rs  # Per-window AppController & WindowHandler implementation
│   └── events.rs      # Thread-safe EventQueue waking the window via WM_APP_EVENT
├── core/
│   ├── com.rs         # RAII OLE/COM initialization guard (OleGuard)
│   ├── hook.rs        # HookGuard, install_detour, and WH_CALLWNDPROC preprocess hook
│   ├── hook/
│   │   ├── com.rs     # CoCreateInstance / CoGetClassObject CLSID redirection
│   │   ├── dark_draw.rs # SysColor, GDI border/control painting, and DefWindowProcW hooks
│   │   ├── menu.rs    # Classic menu hooks stripping MFT_OWNERDRAW
│   │   └── nt.rs      # NtOpenSection (\ThemeSection) & NtQueryValueKey
│   ├── iat.rs         # IAT hooking helper
│   ├── input.rs       # Keyboard modifier helpers
│   └── theme.rs       # System dark/light mode detection and dark color palette
├── shell/
│   ├── appearance.rs  # Window icon and title synchronization for the current folder
│   ├── browser.rs     # IExplorerBrowser wrapper, navigation state, and accelerators
│   ├── dialog.rs      # IFileOpenDialog-backed AddressBar on a dedicated STA thread
│   └── sound.rs       # Navigation sound playback
└── ui/
    ├── dpi.rs         # Per-monitor DPI helpers
    ├── placement.rs   # Window placement persistence, clamping, and cascading
    └── window.rs      # MainWindow wrapper, wnd_proc routing, and DWM-cloaked reveal_window
```

### Inside `src/app/`

| File                                          | Responsibility                                 | Key Types / Functions                                                                         |
| :-------------------------------------------- | :--------------------------------------------- | :-------------------------------------------------------------------------------------------- |
| [`app.rs`](../src/app.rs)                     | Process entry orchestration                    | `run()`                                                                                       |
| [`instance.rs`](../src/app/instance.rs)       | Single-instance enforcement and forwarding     | `HandleGuard`, `InstanceGuard`, `try_acquire_single_instance()`, `notify_existing_instance()` |
| [`coordinator.rs`](../src/app/coordinator.rs) | Multi-window lifecycle and thread coordination | `CoordinatorState`, `create_ipc_window()`, `ipc_wnd_proc()`, `run_window_thread()`            |
| [`controller.rs`](../src/app/controller.rs)   | Single-window business logic and UI routing    | `AppController`, `WindowHandler` impl                                                         |
| [`events.rs`](../src/app/events.rs)           | Cross-thread event delivery to `AppController` | `WM_APP_EVENT`, `AppEvent`, `EventQueue`                                                      |

Quick mental model: **`instance`** keeps one primary process, **`coordinator`** manages multiple windows, **`controller`** drives one window, **`events`** carries async callbacks back to the window thread, and **`app.rs`** wires them together.

---

## Startup & Collaboration Flow

```mermaid
flowchart TD
    Main["main.rs<br/>init logger"] --> Run["app.rs::run()"]
    Run --> Inst["instance.rs<br/>acquire mutex / ready event"]
    Inst -- "already running" --> Forward["post<br/>WM_APP_NEW_WINDOW<br/>to IPC window & exit"]
    Inst -- "primary" --> Hooks["HookGuard::install()<br/>process-wide hooks"]
    Hooks --> Coord["coordinator.rs<br/>create IPC window<br/>(HWND_MESSAGE)<br/>& spawn threads"]
    Coord --> WinThread["Window UI Thread<br/>(per top-level window)"]
    WinThread --> Ctrl["controller.rs<br/>AppController"]
    Ctrl --> Events["events.rs<br/>EventQueue<br/>(WM_APP_EVENT)"]
    Ctrl --> Shell["shell/<br/>AddressBar &<br/>ShellBrowser"]
    Ctrl --> UI["ui/<br/>MainWindow,<br/>reveal_window,<br/>placement"]
    Events -. "wake via PostMessageW" .-> Ctrl
```

---

## Deep-Dive Docs

- [`window-lifecycle.md`](./window-lifecycle.md) — Single-instance reuse, per-window UI threads, embedded `IFileOpenDialog` STA thread, startup/shutdown sequence, and DWM-cloaked reveal.
- [`window-cascade.md`](./window-cascade.md) — Activation-ordered window roster, `pending_anchor`, and rapid consecutive launch cascading.
- [`navigation-sync.md`](./navigation-sync.md) — Cross-thread synchronization between `AddressBar` and `ShellBrowser`, echo suppression, and busy-state coalescing.
- [`theme-hot-switch.md`](./theme-hot-switch.md) — Debounced `ShellBrowser` teardown and recreation on system dark/light theme changes.
