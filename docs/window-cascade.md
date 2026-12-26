# Window Cascade & Anchor Tracking

When an Explorer Lite window is already open, new windows cascade diagonally down-right by **1 step** from the **last activated surviving window**'s normal (restored) position and size—even if that window is maximized or minimized—instead of offsetting from the saved registry placement.

---

## Cross-Thread Anchor Tracking

`CoordinatorState.threads` doubles as an **activation-ordered roster**: when a window is first revealed (`ShowWindow` with `SW_SHOW` / `SW_SHOWMAXIMIZED`) and whenever it is later activated/focused, `WM_ACTIVATE` (`!= WA_INACTIVE`) fires, recording its `HWND` and moving it to the back of the `Vec`. When a window closes, it is removed, so the previous most recently activated surviving window automatically becomes the next anchor.

```mermaid
sequenceDiagram
    autonumber
    participant WinA as Window A UI Thread<br/>(window_id = 1)
    participant Coord as Coordinator Thread<br/>(ExplorerLiteIpcWClass)
    participant WinB as Window B UI Thread<br/>(window_id = 2)

    WinA->>WinA: WM_ACTIVATE (state != WA_INACTIVE)
    WinA-->>Coord: PostMessageW(WM_APP_WINDOW_ACTIVATED, id = 1, hwnd_a)
    Coord->>Coord: Record hwnd_a & move entry 1 to back of threads

    Note over Coord: Later, user launches another window
    Coord->>Coord: spawn_window_thread(): threads is non-empty -> is_duplicate = true
    Coord->>Coord: anchor = last entry in threads with hwnd_raw != 0 (hwnd_a)
    Coord->>WinB: run_window_thread(..., is_duplicate = true, anchor = Some(hwnd_a))
    WinB->>WinB: AppController::new(..., is_duplicate, anchor_hwnd_raw)
    Note right of WinB: Hidden window & AddressBar init -> posts WM_APP_LAYOUT
    WinB->>WinB: on_app_message(WM_APP_LAYOUT) -> self.cascade_mode()
    WinB->>WinB: restore_window_placement(hwnd_b, CascadeMode::FromAnchor(Some(hwnd_a)))
    WinB->>WinB: Read hwnd_a normal rect (GetWindowPlacement) & apply to hwnd_b (SetWindowPlacement, SW_HIDE)
    WinB->>WinB: cascade_window(hwnd_b): x += step_size, y += step_size in rcWork, or wrap to (work.left + step_size, work.top + step_size) (see Edge-Case Wrap Rule below)

    Note over WinA,Coord: If Window B is later activated, it moves to the back<br/>If Window B closes, Window A automatically becomes the back again
```

---

## Placement & Cascade Decision Flow

```mermaid
flowchart TD
    Start["restore_window_placement(hwnd, cascade_mode)"] --> Mode{"cascade_mode"}

    Mode -- "CascadeMode::None (first window)" --> TryReg1["try_restore_window_placement(hwnd)"]
    TryReg1 -- "Found in registry" --> RetSaved["Return saved show_cmd (SW_SHOW / SW_SHOWMAXIMIZED)"]
    TryReg1 -- "No saved WindowPlacement in registry (first run) / invalid data" --> Center1["center_window(hwnd) -> return SW_SHOW"]

    Mode -- "CascadeMode::FromAnchor(anchor)" --> HasAnchor{"anchor is Some(hwnd)<br/>and Get/SetWindowPlacement ok?"}
    HasAnchor -- "Yes" --> Cascade1["cascade_window(hwnd): +1 step_size"]
    Cascade1 --> RetShow["Return SW_SHOW"]

    HasAnchor -- "No (anchor missing or closed)" --> TryReg2["Fallback: try_restore_window_placement(hwnd)"]
    TryReg2 -- "Found in registry" --> CheckMax{"Is show_cmd == SW_SHOWMAXIMIZED"}
    TryReg2 -- "No saved WindowPlacement in registry (first run) / invalid data" --> Center2["center_window(hwnd)"]
    Center2 --> Cascade2["cascade_window(hwnd): +1 step_size"]
    CheckMax -- "No" --> Cascade2
    CheckMax -- "Yes" --> RetMax["Return SW_SHOWMAXIMIZED"]
    Cascade2 --> RetFallback["Return SW_SHOW"]
```

### Edge-Case Wrap Rule (`cascade_window`)

```mermaid
flowchart LR
    Rect["GetWindowRect(hwnd) -> (left, top, width, height)"] --> Step["step_size = SM_CYCAPTION + SM_CYSIZEFRAME + SM_CXPADDEDBORDER (at window DPI)"]
    Step --> Bounds["max_x = (work.right - width).max(work.left)<br/>max_y = (work.bottom - height).max(work.top)"]
    Bounds --> Try["x = left + step_size<br/>y = top + step_size"]
    Try --> Overflow{"x > max_x or y > max_y?"}
    Overflow -- "No" --> Apply["SetWindowPos(hwnd, x, y, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE)"]
    Overflow -- "Yes" --> Wrap["x = (work.left + step_size).min(max_x)<br/>y = (work.top + step_size).min(max_y)"]
    Wrap --> Apply
```
