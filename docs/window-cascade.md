# Window Cascade & Anchor Tracking

When an Explorer Lite window is already open, new windows cascade diagonally down-right by **1 step** from either:

1. the **reserved target rect (`pending_anchor`)** of the most recently spawned window that has not finished its first `ShowWindow` / `WM_ACTIVATE` yet (so rapid consecutive launches cascade strictly step-by-step without overlapping), or
2. the **last activated surviving window**'s normal (restored) position and size—even if that window is maximized or minimized—once no spawn is in flight.

---

## Coordinator-Side Planning & Anchor Tracking

All `WM_APP_NEW_WINDOW` requests are processed serially on the IPC coordinator thread. Computing `InitialPlacement` inside `spawn_window_thread()` before spawning each window thread eliminates the race where a second launch arrives before the previous window finishes `ShowWindow` and reports its `HWND`.

- `CoordinatorState.threads` doubles as an **activation-ordered roster** (the back is always the most recently activated surviving window). See `handle_window_activated()` in [`src/app/coordinator.rs`](../src/app/coordinator.rs#L111) for how first vs. later activations update `hwnd_raw` and `pending_anchor`.
- `CoordinatorState.pending_anchor` stores `Option<(window_id, RECT)>` for the most recently spawned window while it is still starting up. On `WM_APP_WINDOW_EXITED`, it is cleared if the exited window was the pending anchor.

The sequence diagram below walks through an asynchronous rapid launch burst (Window 2 spawns before Window 1 finishes `ShowWindow`):

- `rect_1`: target `RECT` computed for Window 1 (`window_id = 1`) from the saved registry placement (or centered on the primary monitor on first run).
- `rect_2`: target `RECT` computed for Window 2 (`window_id = 2`) by cascading `+1 step` down-right from `rect_1`.

```mermaid
sequenceDiagram
    autonumber
    participant Coord as Coordinator Thread<br/>(ExplorerLiteIpcWClass)
    participant Win1 as Window 1 UI Thread<br/>(window_id = 1)
    participant Win2 as Window 2 UI Thread<br/>(window_id = 2)

    Coord->>Coord: spawn_window_thread() (CoordinatorState.threads is empty) -> plan_first_window_placement() -> rect_1
    Coord->>Coord: pending_anchor = Some((1, rect_1))
    Coord->>Win1: run_window_thread(..., is_duplicate = false, InitialPlacement { rect_1, show_cmd })

    Note over Coord: Second launch arrives before Window 1 finishes ShowWindow
    Coord->>Coord: spawn_window_thread() (pending_anchor = Some((1, rect_1))) -> plan_cascaded_placement_from_rect(rect_1) -> rect_2
    Coord->>Coord: pending_anchor = Some((2, rect_2))
    Coord->>Win2: run_window_thread(..., is_duplicate = true, InitialPlacement { rect_2, SW_SHOW })

    Win1->>Win1: on_app_message(WM_APP_LAYOUT) -> apply_window_placement(hwnd_1, rect_1) -> reveal_window()
    Win1-->>Coord: PostMessageW(WM_APP_WINDOW_ACTIVATED, id = 1, hwnd_1)
    Coord->>Coord: entry 1 hwnd_raw = hwnd_1 (id=1 != pending id=2, keep pending_anchor)

    Win2->>Win2: on_app_message(WM_APP_LAYOUT) -> apply_window_placement(hwnd_2, rect_2) -> reveal_window()
    Win2-->>Coord: PostMessageW(WM_APP_WINDOW_ACTIVATED, id = 2, hwnd_2)
    Coord->>Coord: entry 2 hwnd_raw = hwnd_2 (id=2 == pending id=2, clear pending_anchor)
```

---

## Placement & Cascade Decision Flow

```mermaid
flowchart TD
    Start["spawn_window_thread()<br/>on Coordinator Thread"] --> Empty{"Is CoordinatorState<br/>.threads empty?"}

    Empty -- "Yes (first window)" --> First["plan_first_window_<br/>placement()<br/>Load HKCU registry<br/>(workspace -> screen,<br/>clamp to online monitor)<br/>or centered_default_rect()"]
    First --> Reserve["Save pending_anchor =<br/>Some((window_id, plan.rect))<br/>Pass InitialPlacement<br/>to run_window_thread()"]

    Empty -- "No (subsequent window)" --> Pending{"Is pending_anchor<br/>Some((_, pending_rect))?"}
    Pending -- "Yes (burst in flight)" --> FromRect["plan_cascaded_placement_<br/>from_rect(pending_rect)<br/>cascade_rect() -> SW_SHOW"]
    FromRect --> Reserve

    Pending -- "No (all windows shown)" --> FromAnchor["plan_cascaded_placement_<br/>from_anchor(last_live_hwnd)"]
    FromAnchor --> HasAnchor{"Did GetWindowPlacement<br/>succeed?"}
    HasAnchor -- "Yes" --> CascadeAnchor["plan_cascaded_placement_<br/>from_rect(normal_rect)<br/>-> SW_SHOW"]
    HasAnchor -- "No" --> Fallback["plan_first_window_<br/>placement()<br/>If SW_SHOWMAXIMIZED<br/>return it, else<br/>cascade_rect() -> SW_SHOW"]
    CascadeAnchor --> Reserve
    Fallback --> Reserve
```

### Edge-Case Wrap Rule (`cascade_rect`)

```mermaid
flowchart LR
    Rect["base_rect (screen coords)<br/>(left, top, width, height)"] --> Monitor["MonitorFromRect + GetMonitorInfoW<br/>dpi = monitor_dpi(monitor)"]
    Monitor --> Step["step_size = SM_CYCAPTION + SM_CYSIZEFRAME + SM_CXPADDEDBORDER (at monitor DPI)"]
    Step --> Bounds["max_x = (work.right - width).max(work.left)<br/>max_y = (work.bottom - height).max(work.top)"]
    Bounds --> Try["x = left + step_size<br/>y = top + step_size"]
    Try --> OverflowY{"Is y < work.top<br/>or y > max_y?"}
    OverflowY -- "Yes" --> WrapY["y = work.top<br/>(keep x advancing rightward)"]
    OverflowY -- "No" --> OverflowX{"Is x < work.left<br/>or x > max_x?"}
    WrapY --> OverflowX
    OverflowX -- "Yes" --> WrapBoth["x = work.left<br/>y = work.top"]
    OverflowX -- "No" --> Result["RECT { left: x, top: y,<br/>right: x + width,<br/>bottom: y + height }"]
    WrapBoth --> Result
```
