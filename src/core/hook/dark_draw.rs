//! Dark-mode system color, GDI border/control painting, `DefWindowProcW`, and `DefDlgProcW` hooks.

use crate::core::hook::install_detour;
use crate::core::theme;
use retour::RawDetour;
use std::sync::OnceLock;
use windows::Win32::Foundation::{COLORREF, FALSE, HWND, LPARAM, LRESULT, RECT, TRUE, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BDR_RAISEDINNER, BDR_RAISEDOUTER, BDR_SUNKENINNER, BDR_SUNKENOUTER, BF_ADJUST, BF_BOTTOM,
    BF_DIAGONAL, BF_DIAGONAL_ENDBOTTOMLEFT, BF_DIAGONAL_ENDBOTTOMRIGHT, BF_DIAGONAL_ENDTOPLEFT,
    BF_DIAGONAL_ENDTOPRIGHT, BF_FLAT, BF_LEFT, BF_MIDDLE, BF_MONO, BF_RECT, BF_RIGHT, BF_SOFT,
    BF_TOP, BITMAP, BS_PATTERN, COLOR_3DDKSHADOW, COLOR_3DLIGHT, COLOR_BTNFACE, COLOR_BTNHIGHLIGHT,
    COLOR_BTNSHADOW, COLOR_BTNTEXT, COLOR_GRAYTEXT, COLOR_SCROLLBAR, COLOR_WINDOW,
    COLOR_WINDOWFRAME, COLOR_WINDOWTEXT, DFC_BUTTON, DFC_SCROLL, DFC_TYPE, DFCS_ADJUSTRECT,
    DFCS_BUTTONPUSH, DFCS_CHECKED, DFCS_FLAT, DFCS_INACTIVE, DFCS_MONO, DFCS_PUSHED,
    DFCS_SCROLLCOMBOBOX, DFCS_SCROLLDOWN, DFCS_SCROLLLEFT, DFCS_SCROLLRIGHT, DFCS_SCROLLSIZEGRIP,
    DFCS_SCROLLSIZEGRIPRIGHT, DFCS_SCROLLUP, DFCS_STATE, DRAW_EDGE_FLAGS, DRAWEDGE_FLAGS,
    DT_CALCRECT, ERROR, FillRect, GDI_REGION_TYPE, GetBkColor, GetBkMode, GetClipBox,
    GetCurrentObject, GetObjectW, GetPixel, GetTextColor, GetWindowDC, HBRUSH, HDC, LOGBRUSH,
    OBJ_BITMAP, OPAQUE, PATINVERT, PatBlt, ReleaseDC, SelectObject, SetBkColor, SetTextColor,
    TRANSPARENT, WindowFromDC,
};
use windows::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::{
    GCLP_HBRBACKGROUND, GWL_EXSTYLE, GetClassLongPtrW, GetClassNameW, GetClientRect,
    GetWindowLongW, GetWindowRect, PRF_NONCLIENT, WM_CTLCOLORBTN, WM_CTLCOLORDLG, WM_CTLCOLOREDIT,
    WM_CTLCOLORLISTBOX, WM_CTLCOLORSTATIC, WM_ERASEBKGND, WM_NCDESTROY, WM_NCPAINT, WM_PAINT,
    WM_PRINT, WS_EX_CLIENTEDGE, WS_EX_STATICEDGE,
};
use windows::core::{BOOL, Result, s, w};

type FnGetSysColor = unsafe extern "system" fn(index: i32) -> u32;
type FnGetSysColorBrush = unsafe extern "system" fn(index: i32) -> HBRUSH;
type FnGetThemeSysColor = unsafe extern "system" fn(htheme: isize, color_id: i32) -> u32;
type FnGetThemeSysColorBrush = unsafe extern "system" fn(htheme: isize, color_id: i32) -> HBRUSH;
type FnDrawEdge = unsafe extern "system" fn(
    hdc: HDC,
    qrc: *mut RECT,
    edge: DRAWEDGE_FLAGS,
    grf_flags: DRAW_EDGE_FLAGS,
) -> BOOL;
type FnDrawFrameControl = unsafe extern "system" fn(
    hdc: HDC,
    lprc: *mut RECT,
    u_type: DFC_TYPE,
    u_state: DFCS_STATE,
) -> BOOL;
type FnFillRect = unsafe extern "system" fn(hdc: HDC, lprc: *const RECT, hbr: HBRUSH) -> i32;
type FnInvertRect = unsafe extern "system" fn(hdc: HDC, lprc: *const RECT) -> BOOL;
type FnDefWindowProcW =
    unsafe extern "system" fn(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT;
type FnDrawTextW = unsafe extern "system" fn(
    hdc: HDC,
    lpch_text: *const u16,
    cch_text: i32,
    lprc: *mut RECT,
    format: u32,
) -> i32;
type FnExtTextOutW = unsafe extern "system" fn(
    hdc: HDC,
    x: i32,
    y: i32,
    options: u32,
    lprect: *const RECT,
    lpstring: *const u16,
    c: u32,
    lpdx: *const i32,
) -> BOOL;
type FnDefDlgProcW =
    unsafe extern "system" fn(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT;

static HOOK_GET_SYS_COLOR: OnceLock<RawDetour> = OnceLock::new();
static HOOK_GET_SYS_COLOR_BRUSH: OnceLock<RawDetour> = OnceLock::new();
static HOOK_GET_THEME_SYS_COLOR: OnceLock<RawDetour> = OnceLock::new();
static HOOK_GET_THEME_SYS_COLOR_BRUSH: OnceLock<RawDetour> = OnceLock::new();
static HOOK_DRAW_EDGE: OnceLock<RawDetour> = OnceLock::new();
static HOOK_DRAW_FRAME_CONTROL: OnceLock<RawDetour> = OnceLock::new();
static HOOK_FILL_RECT: OnceLock<RawDetour> = OnceLock::new();
static HOOK_INVERT_RECT: OnceLock<RawDetour> = OnceLock::new();
static HOOK_DEF_WINDOW_PROC_W: OnceLock<RawDetour> = OnceLock::new();
static HOOK_DRAW_TEXT_W: OnceLock<RawDetour> = OnceLock::new();
static HOOK_EXT_TEXT_OUT_W: OnceLock<RawDetour> = OnceLock::new();
static HOOK_DEF_DLG_PROC_W: OnceLock<RawDetour> = OnceLock::new();

pub(super) fn install() -> Result<()> {
    install_detour(
        w!("user32.dll"),
        s!("GetSysColor"),
        hooked_get_sys_color as *const (),
        &HOOK_GET_SYS_COLOR,
    )?;
    install_detour(
        w!("user32.dll"),
        s!("GetSysColorBrush"),
        hooked_get_sys_color_brush as *const (),
        &HOOK_GET_SYS_COLOR_BRUSH,
    )?;
    install_detour(
        w!("uxtheme.dll"),
        s!("GetThemeSysColor"),
        hooked_get_theme_sys_color as *const (),
        &HOOK_GET_THEME_SYS_COLOR,
    )?;
    install_detour(
        w!("uxtheme.dll"),
        s!("GetThemeSysColorBrush"),
        hooked_get_theme_sys_color_brush as *const (),
        &HOOK_GET_THEME_SYS_COLOR_BRUSH,
    )?;
    install_detour(
        w!("user32.dll"),
        s!("DrawEdge"),
        hooked_draw_edge as *const (),
        &HOOK_DRAW_EDGE,
    )?;
    install_detour(
        w!("user32.dll"),
        s!("DrawFrameControl"),
        hooked_draw_frame_control as *const (),
        &HOOK_DRAW_FRAME_CONTROL,
    )?;
    install_detour(
        w!("user32.dll"),
        s!("FillRect"),
        hooked_fill_rect as *const (),
        &HOOK_FILL_RECT,
    )?;
    install_detour(
        w!("user32.dll"),
        s!("InvertRect"),
        hooked_invert_rect as *const (),
        &HOOK_INVERT_RECT,
    )?;
    install_detour(
        w!("user32.dll"),
        s!("DefWindowProcW"),
        hooked_def_window_proc_w as *const (),
        &HOOK_DEF_WINDOW_PROC_W,
    )?;
    install_detour(
        w!("user32.dll"),
        s!("DrawTextW"),
        hooked_draw_text_w as *const (),
        &HOOK_DRAW_TEXT_W,
    )?;
    install_detour(
        w!("gdi32.dll"),
        s!("ExtTextOutW"),
        hooked_ext_text_out_w as *const (),
        &HOOK_EXT_TEXT_OUT_W,
    )?;
    install_detour(
        w!("user32.dll"),
        s!("DefDlgProcW"),
        hooked_def_dlg_proc_w as *const (),
        &HOOK_DEF_DLG_PROC_W,
    )?;
    Ok(())
}

/// Intercepts the 4 core Win32 system color & brush queries (`GetSysColor*` / `GetThemeSysColor*`).
///
/// Acts as the global blanket layer for dark mode: whenever any UI component (menus, text, list views,
/// or dialogs) asks Windows for a standard color or brush, we return our Classic Dark palette instead
/// of the default light theme.
unsafe extern "system" fn hooked_get_sys_color(index: i32) -> u32 {
    if theme::is_dark_mode()
        && let Some(color) = theme::dark_sys_color(index)
    {
        return color;
    }

    if let Some(detour) = HOOK_GET_SYS_COLOR.get() {
        let original: FnGetSysColor = unsafe { std::mem::transmute(detour.trampoline()) };
        return unsafe { original(index) };
    }

    0
}

unsafe extern "system" fn hooked_get_sys_color_brush(index: i32) -> HBRUSH {
    if theme::is_dark_mode()
        && let Some(brush) = theme::dark_sys_color_brush(index)
    {
        return brush;
    }

    if let Some(detour) = HOOK_GET_SYS_COLOR_BRUSH.get() {
        let original: FnGetSysColorBrush = unsafe { std::mem::transmute(detour.trampoline()) };
        return unsafe { original(index) };
    }

    HBRUSH::default()
}

unsafe extern "system" fn hooked_get_theme_sys_color(htheme: isize, color_id: i32) -> u32 {
    if theme::is_dark_mode()
        && let Some(color) = theme::dark_sys_color(color_id)
    {
        return color;
    }

    if let Some(detour) = HOOK_GET_THEME_SYS_COLOR.get() {
        let original: FnGetThemeSysColor = unsafe { std::mem::transmute(detour.trampoline()) };
        return unsafe { original(htheme, color_id) };
    }

    0
}

unsafe extern "system" fn hooked_get_theme_sys_color_brush(htheme: isize, color_id: i32) -> HBRUSH {
    if theme::is_dark_mode()
        && let Some(brush) = theme::dark_sys_color_brush(color_id)
    {
        return brush;
    }

    if let Some(detour) = HOOK_GET_THEME_SYS_COLOR_BRUSH.get() {
        let original: FnGetThemeSysColorBrush = unsafe { std::mem::transmute(detour.trampoline()) };
        return unsafe { original(htheme, color_id) };
    }

    HBRUSH::default()
}

/// Intercepts `user32!DrawEdge` during dark mode to manually paint 3D borders with our dark palette.
///
/// # Why hook this?
/// Windows' native `DrawEdge` hardcodes its own system-wide light-gray/white brushes directly into
/// borders (bypassing normal theme queries). By hijacking this API, we prevent the system
/// from drawing harsh white highlights and paint subdued dark 3D borders instead.
///
/// # Scope & Simplicity
/// Typically called for non-interactive or static borders (such as scrollbar thumbs/tracks, status bar
/// dividers, group frames, and tab corners) without hover (`DFCS_HOT`) or dynamic press tracking:
/// - `BF_DIAGONAL` set   -> delegates 45° diagonal corners (e.g. `SysTabControl32` tabs) to `draw_dark_diagonal_edge`.
/// - `BF_DIAGONAL` clear -> delegates standard borders and optional `BF_MIDDLE` fill to `draw_dark_edge`.
unsafe extern "system" fn hooked_draw_edge(
    hdc: HDC,
    qrc: *mut RECT,
    edge: DRAWEDGE_FLAGS,
    grf_flags: DRAW_EDGE_FLAGS,
) -> BOOL {
    if theme::is_dark_mode()
        && !hdc.is_invalid()
        && let Some(rect_ref) = unsafe { qrc.as_mut() }
    {
        if (grf_flags & BF_DIAGONAL).0 != 0 {
            draw_dark_diagonal_edge(hdc, *rect_ref, edge, grf_flags);
            return TRUE;
        }

        let mut rc = *rect_ref;
        draw_dark_edge(hdc, &mut rc, edge, grf_flags);

        // If the caller requested `BF_ADJUST`, write back the shrunken interior bounding box
        // (excluding painted 1px/2px borders) so subsequent text/icon layout won't overlap the 3D border lines.
        //
        // "If this flag is passed, shrink the rectangle pointed to by the qrc parameter to exclude the edges that were drawn.
        //  If this flag is not passed, then do not change the rectangle pointed to by the qrc parameter."
        // REF: https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-drawedge#parameters
        if (grf_flags & BF_ADJUST).0 != 0 {
            *rect_ref = rc;
        }

        return TRUE;
    }

    if let Some(detour) = HOOK_DRAW_EDGE.get() {
        let original: FnDrawEdge = unsafe { std::mem::transmute(detour.trampoline()) };
        return unsafe { original(hdc, qrc, edge, grf_flags) };
    }

    FALSE
}

/// Intercepts `user32!DrawFrameControl` during dark mode to manually render push buttons and
/// scrollbar controls (`DFC_BUTTON` / `DFC_SCROLL`) with our dark palette.
///
/// # Why hook this?
/// Windows uses `DrawFrameControl` to paint complete native push buttons (e.g., dialog OK/Cancel buttons,
/// `DirectUIHWND` command bar buttons) and scrollbar arrow/grip controls. Native rendering hardcodes
/// light-gray button faces and white highlight bevels.
///
/// # Parameters Breakdown
/// - `u_type`: High-level control category (`DFC_BUTTON`, `DFC_SCROLL`, etc.). We intercept `DFC_BUTTON` and `DFC_SCROLL`.
/// - `u_state`: Single integer combining which part to draw with its current state/style:
///   ├── Control part (low bits): `DFCS_BUTTONPUSH`, `DFCS_SCROLLUP/DOWN/LEFT/RIGHT`...
///   ├── States (high bits):      `DFCS_PUSHED` / `DFCS_CHECKED` (sunken), `DFCS_HOT` (hover).
///   └── Styles (high bits):      `DFCS_FLAT` (flat card), `DFCS_MONO` (monochrome outline).
///
/// # Mechanics
/// - Routes `DFC_BUTTON` (`DFCS_BUTTONPUSH`) to `draw_dark_button_face` and `DFC_SCROLL` to `draw_dark_scroll_control`,
///   passing all other controls to native.
/// - `DFCS_ADJUSTRECT`: Same as `BF_ADJUST` in `hooked_draw_edge` (writes back the border-shrunken inner rect).
unsafe extern "system" fn hooked_draw_frame_control(
    hdc: HDC,
    lprc: *mut RECT,
    u_type: DFC_TYPE,
    u_state: DFCS_STATE,
) -> BOOL {
    if theme::is_dark_mode()
        && !hdc.is_invalid()
        && let Some(rect_ref) = unsafe { lprc.as_mut() }
    {
        if u_type == DFC_BUTTON && (u_state & DFCS_BUTTONPUSH).0 != 0 {
            let mut rc = *rect_ref;
            draw_dark_button_face(hdc, &mut rc, u_state);
            if (u_state & DFCS_ADJUSTRECT).0 != 0 {
                *rect_ref = rc;
            }

            return TRUE;
        }

        if u_type == DFC_SCROLL {
            let mut rc = *rect_ref;
            draw_dark_scroll_control(hdc, &mut rc, u_state);
            if (u_state & DFCS_ADJUSTRECT).0 != 0 {
                *rect_ref = rc;
            }

            return TRUE;
        }
    }

    if let Some(detour) = HOOK_DRAW_FRAME_CONTROL.get() {
        let original: FnDrawFrameControl = unsafe { std::mem::transmute(detour.trampoline()) };
        return unsafe { original(hdc, lprc, u_type, u_state) };
    }

    FALSE
}

/// Color pairs for the two 1px border rings drawn by `DrawEdge`.
///
/// Each ring is `(top_left, bottom_right)`: the first color paints the top & left
/// sides, and the second color paints the bottom & right sides.
struct EdgeColors {
    /// Outer 1px ring: `(top_left_color, bottom_right_color)`.
    outer: Option<(i32, i32)>,
    /// Inner 1px ring: `(top_left_color, bottom_right_color)`.
    inner: Option<(i32, i32)>,
}

/// Resolves the `(outer, inner)` `(top_left, bottom_right)` Win32 `COLOR_*` pairs for a
/// `DrawEdge` call in Classic Dark mode, shared by `draw_dark_edge` and `draw_dark_diagonal_edge`.
///
/// REF: <https://github.com/reactos/reactos/blob/master/win32ss/user/user32/windows/draw.c>
fn resolve_edge_colors(edge: DRAWEDGE_FLAGS, flags: DRAW_EDGE_FLAGS) -> EdgeColors {
    // `BF_SOFT`: Low-contrast attribute present on toolbar buttons, status bars, and header dividers.
    //
    // - Without BF_SOFT:
    //   Outer = glaring pure white, Inner = shadow/gray. The sharp contrast creates two distinct
    //   steps, making the heavy 2px 3D bevel glaringly obvious.
    // - With BF_SOFT:
    //   Outer is dimmed and Inner is balanced. By collapsing the contrast across both rings,
    //   the two steps blend together, tricking the eye into seeing an apparent 1px-thin frame.
    let bf_soft = (flags & BF_SOFT).0 != 0;

    // 1. Monochrome mode (`BF_MONO`): zero 3D regardless of raised/sunken/etched/bump.
    //    Single 1px solid outline (`COLOR_WINDOWFRAME`) on all sides; no inner ring.
    if (flags & BF_MONO).0 != 0 {
        return EdgeColors {
            outer: Some((COLOR_WINDOWFRAME.0, COLOR_WINDOWFRAME.0)),
            inner: None,
        };
    }
    // 2. Flat mode (`BF_FLAT`): zero 3D regardless of raised/sunken/etched/bump.
    //    Outer 1px ring (`COLOR_BTNSHADOW`) + inner 1px ring (`COLOR_BTNFACE`, blends into the
    //    background, so visually it looks like a softer/lighter 1px line than `BF_MONO`).
    if (flags & BF_FLAT).0 != 0 {
        let outer = ((edge & (BDR_RAISEDOUTER | BDR_SUNKENOUTER)).0 != 0)
            .then_some((COLOR_BTNSHADOW.0, COLOR_BTNSHADOW.0));
        let inner = ((edge & (BDR_RAISEDINNER | BDR_SUNKENINNER)).0 != 0)
            .then_some((COLOR_BTNFACE.0, COLOR_BTNFACE.0));
        return EdgeColors { outer, inner };
    }
    // 3. Default 3D mode: classic raised / sunken bevel with light-source physics
    //
    // Palette contrast map (Top-Left `tl` vs. Bottom-Right `br`):
    // ├── Unpressed (Raised Bevel):
    // │   ├── Outer (pass 1): tl = COLOR_BTNHIGHLIGHT (white) / br = COLOR_3DDKSHADOW (black)
    // │   └── Inner (pass 2): tl = COLOR_3DLIGHT (gray)       / br = COLOR_BTNSHADOW (shadow)
    // │       (Creates an outward-protruding 3D button illusion)
    // │
    // └── Pressed (Sunken Bevel): Colors are inverted!
    //     ├── Outer (pass 1): tl = COLOR_3DDKSHADOW (black) / br = COLOR_BTNHIGHLIGHT (white)
    //     └── Inner (pass 2): tl = COLOR_BTNSHADOW (shadow) / br = COLOR_3DLIGHT (gray)
    //         (Creates an inward-depressed cavity illusion)
    let outer = if (edge & BDR_RAISEDOUTER).0 != 0 {
        let tl_color = if bf_soft {
            COLOR_3DLIGHT.0
        } else {
            COLOR_BTNHIGHLIGHT.0
        };
        Some((tl_color, COLOR_3DDKSHADOW.0))
    } else if (edge & BDR_SUNKENOUTER).0 != 0 {
        let tl_color = if bf_soft {
            COLOR_BTNSHADOW.0
        } else {
            COLOR_3DDKSHADOW.0
        };
        Some((tl_color, COLOR_BTNHIGHLIGHT.0))
    } else {
        None
    };

    let inner = if (edge & BDR_RAISEDINNER).0 != 0 {
        let tl_color = if bf_soft {
            COLOR_BTNHIGHLIGHT.0
        } else {
            COLOR_3DLIGHT.0
        };
        Some((tl_color, COLOR_BTNSHADOW.0))
    } else if (edge & BDR_SUNKENINNER).0 != 0 {
        let tl_color = if bf_soft {
            COLOR_3DDKSHADOW.0
        } else {
            COLOR_BTNSHADOW.0
        };
        Some((tl_color, COLOR_3DLIGHT.0))
    } else {
        None
    };

    EdgeColors { outer, inner }
}

/// Draws a 45° diagonal border in dark mode for `DrawEdge(..., BF_DIAGONAL*)`
/// (e.g., the slanted top-left `/` and top-right `\` corners of tabs in
/// Properties dialogs' `SysTabControl32`).
///
/// REF: <https://github.com/reactos/reactos/blob/master/win32ss/user/user32/windows/draw.c>
fn draw_dark_diagonal_edge(hdc: HDC, rc: RECT, edge: DRAWEDGE_FLAGS, flags: DRAW_EDGE_FLAGS) {
    // 1. steps = min(width, height) -> max 1px dots that fit inside `rc`
    //    (The diagonal is always drawn inside the bounding rect `rc`.)
    //    Example: 4x5 rect (steps = min(4, 5) = 4):
    //         0 1 2 3
    //       ┌─────────┐
    //     0 │ ■       │
    //     1 │   ■     │
    //     2 │     ■   │
    //     3 │       ■ │  <- hits the right edge at step 4
    //     4 │         │  X  (step 5 would go outside `rc`)
    //       └─────────┘
    let steps = (rc.right - rc.left).min(rc.bottom - rc.top);
    if steps <= 0 {
        return;
    }

    // 2. Keep only diagonal + direction bits (ignore BF_SOFT / BF_FLAT / BF_MONO / etc.)
    //    so extra flags don't break matching. The original `flags` is still passed to
    //    `resolve_edge_colors` below.
    //
    //        /─────────\   <- normal tab (up):   ENDTOPRIGHT `/`    | ENDBOTTOMRIGHT `\`
    //       │           │
    //        \─────────/   <- bottom tab (down): ENDTOPLEFT  `\`    | ENDBOTTOMLEFT  `/`
    //       (left: lit `tl`)                                         (right: shadow `br`)
    //
    //    ├── BF_DIAGONAL_ENDTOPRIGHT    -> ends at top-right    `/` (e.g. tab top-left corner, lit `tl`)
    //    ├── BF_DIAGONAL_ENDBOTTOMRIGHT -> ends at bottom-right `\` (e.g. tab top-right corner, shadow `br`)
    //    ├── BF_DIAGONAL_ENDBOTTOMLEFT  -> ends at bottom-left  `/` (e.g. box bottom-right corner, shadow `br`)
    //    └── BF_DIAGONAL_ENDTOPLEFT     -> ends at top-left     `\` (e.g. box bottom-left corner, lit `tl`)
    let dir = flags & (BF_DIAGONAL | BF_RECT);

    // 3. `resolve_edge_colors` returns a `(tl, br)` pair for each ring, but a single diagonal
    //    line only needs ONE color: left-side corners are lit (`tl`), right-side corners are shadow (`br`).
    let pick = |(tl, br)| match dir {
        // `/`
        // `\`
        BF_DIAGONAL_ENDTOPRIGHT | BF_DIAGONAL_ENDTOPLEFT => Some(tl),
        // `\`
        // `/`
        BF_DIAGONAL_ENDBOTTOMRIGHT | BF_DIAGONAL_ENDBOTTOMLEFT => Some(br),
        _ => None, // invalid direction -> skip drawing
    };
    let colors = resolve_edge_colors(edge, flags);

    // 4. Draw a 45° line pixel-by-pixel with 1x1 `FillRect` dots.
    let draw_diag = |color_id, offset| {
        let Some(brush) = theme::dark_sys_color_brush(color_id) else {
            return;
        };
        // Step-by-step example: `BF_DIAGONAL_ENDTOPRIGHT` (`/`, here it's ENDTOPRIGHT so the start point is bottom-left)
        // on a 3x3 box (`rc.left=0, rc.top=0, rc.right=3, rc.bottom=3`, `steps=3`, ■ = outer, □ = inner).
        // Formula: `(x, y) = (rc.left + offset + index, rc.bottom - 1 - index)`
        //
        // Pass 1: outer (`offset = 0`, loop `0..(3 - 0)` -> 3 dots)
        //   index=0: (0+0+0, 3-1-0) = (0, 2)    index=1: (0+0+1, 3-1-1) = (1, 1)    index=2: (0+0+2, 3-1-2) = (2, 0)
        //        0   1   2                           0   1   2                           0   1   2
        //      ┌───┬───┬───┐                       ┌───┬───┬───┐                       ┌───┬───┬───┐
        //    0 │   │   │   │                     0 │   │   │   │                     0 │   │   │ ■ │
        //      ├───┼───┼───┤                       ├───┼───┼───┤                       ├───┼───┼───┤
        //    1 │   │   │   │                     1 │   │ ■ │   │                     1 │   │ ■ │   │
        //      ├───┼───┼───┤                       ├───┼───┼───┤                       ├───┼───┼───┤
        //    2 │ ■ │   │   │                     2 │ ■ │   │   │                     2 │ ■ │   │   │
        //      └───┴───┴───┘                       └───┴───┴───┘                       └───┴───┴───┘
        //
        // Pass 2: inner (`offset = 1`, loop `0..(3 - 1)` -> 2 dots, shifted 1px right)
        //   index=0: (0+1+0, 3-1-0) = (1, 2)    index=1: (0+1+1, 3-1-1) = (2, 1)
        //        0   1   2                           0   1   2
        //      ┌───┬───┬───┐                       ┌───┬───┬───┐
        //    0 │   │   │ ■ │                     0 │   │   │ ■ │
        //      ├───┼───┼───┤                       ├───┼───┼───┤
        //    1 │   │ ■ │   │                     1 │   │ ■ │ □ │
        //      ├───┼───┼───┤                       ├───┼───┼───┤
        //    2 │ ■ │ □ │   │                     2 │ ■ │ □ │   │
        //      └───┴───┴───┘                       └───┴───┴───┘
        //
        // (The other 3 directions follow the exact same pattern.)
        for index in 0..(steps - offset) {
            let (x, y) = match dir {
                // `/`
                BF_DIAGONAL_ENDTOPRIGHT => (rc.left + offset + index, rc.bottom - 1 - index),
                // `\`
                BF_DIAGONAL_ENDBOTTOMRIGHT => (rc.left + index, rc.top + offset + index),
                // `/`
                BF_DIAGONAL_ENDBOTTOMLEFT => (rc.right - 1 - offset - index, rc.top + index),
                // `\`
                BF_DIAGONAL_ENDTOPLEFT => (rc.right - 1 - index, rc.bottom - 1 - offset - index),
                _ => return,
            };
            let px = RECT {
                left: x,
                top: y,
                right: x + 1,
                bottom: y + 1,
            };
            unsafe { FillRect(hdc, &raw const px, brush) };
        }
    };

    if let Some(pair) = colors.outer
        && let Some(color_id) = pick(pair)
    {
        draw_diag(color_id, 0); // outer ring
    }
    if let Some(pair) = colors.inner
        && let Some(color_id) = pick(pair)
    {
        draw_diag(color_id, 1); // inner ring (1px inward)
    }
}

/// Custom dark-mode drawing engine for classic Win32 borders (`DrawEdge`).
/// Paints 1px pixel strips using the Classic Dark palette to avoid glaring white lines.
///
/// # Architecture of `flags` (Border Options)
/// ```text
/// flags
/// ├── 1. Primary Style (Choose one of three modes):
/// │    ├── `BF_MONO`  ──► Flat monochrome outline (same color on all 4 sides)
/// │    ├── `BF_FLAT`  ──► Flat 2D card style (no 3D lighting)
/// │    └── (Default)  ──► Classic 3D relief (governed by `edge`: raised vs. sunken)
/// │
/// └── 2. Modifiers & Add-ons:
///      ├── Sides:     `BF_RECT`, `BF_TOP`, `BF_LEFT`... (which edges to draw)
///      ├── Lighting:  `BF_SOFT` (for 3D: softens highlights for a subtle 1px feel)
///      ├── Fill:      `BF_MIDDLE` (fills the inside core with background color)
///      └── Geometry:  `BF_ADJUST` (shrinks the input rect by painted border thickness)
/// ```
///
/// REF: <https://github.com/reactos/reactos/blob/master/win32ss/user/user32/windows/draw.c>
fn draw_dark_edge(hdc: HDC, rc: &mut RECT, edge: DRAWEDGE_FLAGS, flags: DRAW_EDGE_FLAGS) {
    let fill_line = |left: i32, top: i32, right: i32, bottom: i32, color_id: i32| {
        // Ensure strictly positive dimensions (`left < right` && `top < bottom`).
        // Repeated edge padding or zero-sized controls can cause inverted coordinates
        // (width/height <= 0), which would trigger visual glitches or GDI render bugs.
        if left < right
            && top < bottom
            && let Some(brush) = theme::dark_sys_color_brush(color_id)
        {
            let line = RECT {
                left,
                top,
                right,
                bottom,
            };
            unsafe { FillRect(hdc, &raw const line, brush) };
        }
    };

    // Draws a single 1px-thick rectangular ring and shrinks `rc` inward by 1px.
    //
    // # Why 2px & why shrink?
    // Classic Win32 3D borders consist of two 1px rings (Outer + Inner). Each pass works like
    // a moving cursor: it paints the current outermost edge FIRST, then steps `rc` inward by 1px
    // so the next ring (or the `BF_MIDDLE` background fill) never overwrites what was just drawn.
    //
    // ```text
    // Example: 100x100 rect ([0 .. 100])
    //
    //   ■ ■ ■ ■ ■ ▓   <-- Pass 1 (Outer): ■ = Top/Left (tl_color), ▓ = Bottom/Right (br_color)
    //   ■ □ □ □ ▒ ▓       Paints [0..1] & [99..100], then shrinks rc to [1..99]
    //   ■ □ · · ▒ ▓   <-- Pass 2 (Inner): □ = Top/Left (tl_color), ▒ = Bottom/Right (br_color)
    //   ■ □ · · ▒ ▓       Paints [1..2] & [98..99],  then shrinks rc to [2..98]
    //   ■ ▒ ▒ ▒ ▒ ▓   <-- Core (·): remaining [2..98] is left untouched for `BF_MIDDLE` / text
    //   ▓ ▓ ▓ ▓ ▓ ▓
    // ```
    //
    // # Parameters
    // - `tl_color` (Top-Left):     Color for Top & Left sides (bright when raised, dark when sunken).
    // - `br_color` (Bottom-Right): Color for Bottom & Right sides (dark when raised, bright when sunken).
    //
    // - `+1` vs `-1` bounds: Top/Left start at `0` and step inward (`+1`), while Bottom/Right sit
    //   at the far boundary (`100`) and step backward (`-1`) so lines stay strictly inside `rc`.
    let mut draw_pass = |tl_color: i32, br_color: i32| {
        if (flags & BF_TOP).0 != 0 {
            fill_line(rc.left, rc.top, rc.right, rc.top + 1, tl_color);
        }
        if (flags & BF_LEFT).0 != 0 {
            fill_line(rc.left, rc.top, rc.left + 1, rc.bottom, tl_color);
        }
        if (flags & BF_BOTTOM).0 != 0 {
            fill_line(rc.left, rc.bottom - 1, rc.right, rc.bottom, br_color);
        }
        if (flags & BF_RIGHT).0 != 0 {
            fill_line(rc.right - 1, rc.top, rc.right, rc.bottom, br_color);
        }

        if (flags & BF_TOP).0 != 0 {
            rc.top += 1;
        }
        if (flags & BF_LEFT).0 != 0 {
            rc.left += 1;
        }
        if (flags & BF_BOTTOM).0 != 0 {
            rc.bottom -= 1;
        }
        if (flags & BF_RIGHT).0 != 0 {
            rc.right -= 1;
        }
    };

    // Pick dark-mode (top_left, bottom_right) colors for each 1px ring, then paint
    // outer first and inner second (each `draw_pass` shrinks `rc` inward by 1px).
    let colors = resolve_edge_colors(edge, flags);
    if let Some((tl, br)) = colors.outer {
        draw_pass(tl, br);
    }
    if let Some((tl, br)) = colors.inner {
        draw_pass(tl, br);
    }

    // NOTE:
    // Unlike modern drawing engines with clipping masks, Win32 `DrawEdge` operates
    // sequentially from the outer edges inward.
    //
    // During the previous outer (`BDR_OUTER`) and inner (`BDR_INNER`) border drawing passes,
    // each active side (left/top/right/bottom) incrementally shrinks (deflates) `rc` by 1px
    // (e.g. `rc.left += 1`, `rc.right -= 1`).
    //
    // By the time execution reaches this point, all edge border pixels have already been
    // stripped away. `rc` now points strictly to the remaining "cavity" (the interior bounds).
    // Therefore, directly filling `*rc` paints only the button face background without
    // overwriting any previously drawn borders.
    if (flags & BF_MIDDLE).0 != 0
        && rc.left < rc.right
        && rc.top < rc.bottom
        && let Some(brush) = theme::dark_sys_color_brush(COLOR_BTNFACE.0)
    {
        unsafe { FillRect(hdc, &raw const *rc, brush) };
    }
}

/// Draws a dark-mode 3D button base (border + background fill).
///
/// - Border: sunken if pressed/checked, raised otherwise (via `draw_dark_edge`).
/// - Body: always filled with `COLOR_BTNFACE` to match `WM_CTLCOLORBTN` text backgrounds.
///   `user32` still passes `DFCS_HOT` into `DrawFrameControl` (even when not hovered, as part
///   of its unified hot-tracking/themed state), while native Classic rendering ignores it;
///   brightening the face on `DFCS_HOT` here would mismatch the `COLOR_BTNFACE` text background.
fn draw_dark_button_face(hdc: HDC, rc: &mut RECT, u_state: DFCS_STATE) {
    let pressed: bool = (u_state & (DFCS_PUSHED | DFCS_CHECKED)).0 != 0;
    let edge = if pressed {
        BDR_SUNKENOUTER | BDR_SUNKENINNER
    } else {
        BDR_RAISEDOUTER | BDR_RAISEDINNER
    };

    // Default to a full 4-sided frame (`BF_RECT`) with subtle 1px-feel highlights (`BF_SOFT`).
    // If `DFCS_FLAT` or `DFCS_MONO` is set in the `if` checks below, `draw_dark_edge` handles
    // those modes first and simply ignores `BF_SOFT`.
    let mut flags = BF_RECT | BF_SOFT;
    if (u_state & DFCS_FLAT).0 != 0 {
        flags |= BF_FLAT;
    }
    if (u_state & DFCS_MONO).0 != 0 {
        flags |= BF_MONO;
    }
    draw_dark_edge(hdc, rc, edge, flags);

    if rc.left < rc.right
        && rc.top < rc.bottom
        && let Some(brush) = theme::dark_sys_color_brush(COLOR_BTNFACE.0)
    {
        unsafe { FillRect(hdc, &raw const *rc, brush) };
    }
}

/// Paints a classic Win32 `DFC_SCROLL` control (scrollbar arrow button or size grip) in dark mode.
///
/// REF: <https://github.com/reactos/reactos/blob/master/win32ss/user/user32/windows/draw.c>
fn draw_dark_scroll_control(hdc: HDC, rc: &mut RECT, u_state: DFCS_STATE) {
    // Figure out which scrollbar part to draw (up/down/left/right arrow, or corner size grip)
    // by keeping only the right-most 5 bits (`0x1F`, binary `...0001_1111`).
    //
    // # Why `0x1F` (31) instead of 16?
    // With `&`, a `1` bit keeps the original value and a `0` bit wipes it out.
    // To keep all right-most bits intact without accidentally erasing anything in the middle,
    // the mask must be a solid block of `1`s:
    //   - `1111`  (0x0F, max 15) -> TOO SMALL! Chops off `DFCS_SCROLLSIZEGRIPRIGHT` (16 / 0x10).
    //   - `11111` (0x1F, max 31) -> Smallest mask that fits 0..=16 while wiping out all high bits.
    //
    // # What's inside `u_state`?
    // ├── Low bits (0..=16, KEPT):
    // │     0 = UP, 1 = DOWN, 2 = LEFT, 3 = RIGHT, 5 = COMBOBOX, 8 = SIZEGRIP, 16 = SIZEGRIPRIGHT.
    // └── High bits (>= 256 / 0x0100, WIPED TO 0):
    //       `DFCS_INACTIVE` (256), `DFCS_PUSHED` (512), `DFCS_HOT` (4096), `DFCS_FLAT` (16384)...
    let subtype = DFCS_STATE(u_state.0 & 0x1F);
    // Corner size grip (the little diagonal resize box where vertical & horizontal scrollbars meet):
    // Too lazy to hand-draw the classic 3 diagonal grip lines — just fill it solid dark to keep it
    // clean, returning early so it doesn't get mistakenly painted as a 3D arrow button below.
    if subtype == DFCS_SCROLLSIZEGRIP || subtype == DFCS_SCROLLSIZEGRIPRIGHT {
        if rc.left < rc.right
            && rc.top < rc.bottom
            && let Some(brush) = theme::dark_sys_color_brush(COLOR_BTNFACE.0)
        {
            unsafe { FillRect(hdc, &raw const *rc, brush) };
        }
        return;
    }

    // Both corner size grips were already handled and returned above.
    // Anything reaching here is a clickable arrow button (UP / DOWN / LEFT / RIGHT / COMBOBOX);
    // paint its 3D button base first.
    draw_dark_button_face(hdc, rc, u_state);

    // Skip drawing the arrow if the remaining interior is too tiny (<= 2px) to fit even the smallest triangle.
    let w = rc.right - rc.left;
    let h = rc.bottom - rc.top;
    if w <= 2 || h <= 2 {
        return;
    }

    let arrow_color = if (u_state & DFCS_INACTIVE).0 != 0 {
        COLOR_GRAYTEXT.0
    } else {
        COLOR_BTNTEXT.0
    };
    let Some(arrow_brush) = theme::dark_sys_color_brush(arrow_color) else {
        return;
    };

    // When pressed, shift the arrow 1px down-right (`offset = 1`, `true as i32 == 1`)
    // to produce the classic 3D depressed visual feedback.
    let pressed = (u_state & (DFCS_PUSHED | DFCS_CHECKED)).0 != 0;
    let offset = pressed as i32;
    // `arrow_span`: Uses the shortest side of the box to calculate a size that the triangle
    // is 100% guaranteed to fit in (with matching width/height proportion).
    let arrow_span = (w.min(h) / 4).max(2);
    // Target bullseye (cx, cy): the center point of the button interior
    // (+1px press offset shifts the whole point down-right when clicked):
    //
    //   ┌───────────┐
    //   │           │
    //   │     + <───┼── (cx, cy) is on +
    //   │           │
    //   └───────────┘
    let cx = rc.left + w / 2 + offset;
    let cy = rc.top + h / 2 + offset;

    let fill_strip = |left: i32, top: i32, right: i32, bottom: i32| {
        let strip = RECT {
            left,
            top,
            right,
            bottom,
        };
        unsafe { FillRect(hdc, &raw const strip, arrow_brush) };
    };

    if subtype == DFCS_SCROLLUP {
        // Back up by half of the triangle's size (`arrow_span / 2`) from center `+` (`cy`)
        // to locate the exact top tip where we start drawing:
        //
        //   ┌── Button rect (w x h) ────────┐
        //   │                               │
        //   │       ┌─ Inner box ─┐         │
        //   │       │      ▲ <────┼─────────┼── top_y (top tip of inner box)
        //   │       │      │      │         │
        //   │       │      + <────┼─────────┼── cy (center bullseye)
        //   │       │             │         │
        //   │       └─────────────┘         │
        //   │                               │
        //   └───────────────────────────────┘
        let top_y = cy - arrow_span / 2;
        // Paint row-by-row like stacked building blocks:
        // Every new row steps 1px down (bottom - top = 1) and stretches 1px outward to both sides:
        //
        //          (left: cx - row) ◄───[cx]───► (right: cx + row + 1)
        //                                │
        //   ┌─ Inner box ────────────────┼──────────────────────────────┐
        //   │                (cx-0) ◄── [■] ──► (cx+1)                  │ <── row 0: 1px wide tip
        //   │          (cx-1) ◄────── [■ ■ ■] ──────► (cx+2)            │ <── row 1: 3px wide (stretched 1px both sides)
        //   │    (cx-2) ◄────────── [■ ■ ■ ■ ■] ──────────► (cx+3)      │ <── row 2: 5px wide base (stretched 2px both sides)
        //   └───────────────────────────────────────────────────────────┘
        //
        // NOTE: each row's height is always 1px: top is `top_y + row`, bottom is `top_y + row + 1`.
        for row in 0..arrow_span {
            fill_strip(cx - row, top_y + row, cx + row + 1, top_y + row + 1);
        }
    } else if subtype == DFCS_SCROLLDOWN || subtype == DFCS_SCROLLCOMBOBOX {
        let top_y = cy - arrow_span / 2;
        // Paint in reverse (down arrow ▼):
        // Each new row steps 1px down while shrinking inward from both sides:
        //
        //         (left: cx - span) ───►[cx]◄─── (right: cx + span + 1)
        //                                │
        //   ┌─ Inner box ────────────────┼──────────────────────────────┐
        //   │    (cx-2) ──────────► [■ ■ ■ ■ ■] ◄────────── (cx+3)      │ <── row 0: 5px wide base (span = 2)
        //   │          (cx-1) ──────► [■ ■ ■] ◄────── (cx+2)            │ <── row 1: 3px wide strip(span = 1)
        //   │               (cx-0) ───► [■] ◄─── (cx+1)                 │ <── row 2: 1px wide tip  (span = 0)
        //   └───────────────────────────────────────────────────────────┘
        for row in 0..arrow_span {
            // Because indexing starts at 0, the open range (0..arrow_span) finishes counting at `arrow_span - 1`.
            // Without the `- 1`, we would count one extra index beyond the bounds.
            //
            // We take this maximum end-index (`arrow_span - 1`) and subtract `row` as it increments,
            // countdown-shrinking `span` (2 -> 1 -> 0) so the triangle renders wide-to-narrow (down arrow ▼).
            let span = arrow_span - 1 - row;
            fill_strip(cx - span, top_y + row, cx + span + 1, top_y + row + 1);
        }
    } else if subtype == DFCS_SCROLLLEFT {
        // Paint column-by-column (left arrow ◀):
        // Each new column steps 1px right (right - left = 1 fixed) and widens vertically:
        //
        //          (top: cy - col) ◄───[cy]───► (bottom: cy + col + 1)
        //                                │
        //   ┌─ Inner box ────────────────┼──────────────────────────────┐
        //   │                      .     .   [■]                        │ <── (cy-2)
        //   │                      .    [■]  [■]                        │ <── (cy-1)
        //   │  left_x ───────────►[■]   [■]  [■]                        │ <── (cy-0)
        //   │                      .    [■]  [■]                        │ <── (cy+1)
        //   │                      .     .   [■]                        │ <── (cy+2)
        //   └──────────────────────┼─────┼────┼─────────────────────────┘
        //                          ▲     ▲    ▲
        //                          │     │    └── col 2: 5px tall base (left: left_x+2, top: cy-2..bottom: cy+3)
        //                          │     └─────── col 1: 3px tall strip(left: left_x+1, top: cy-1..bottom: cy+2)
        //                          └───────────── col 0: 1px tall tip  (left: left_x+0, top: cy-0..bottom: cy+1)
        let left_x = cx - arrow_span / 2;
        for col in 0..arrow_span {
            fill_strip(left_x + col, cy - col, left_x + col + 1, cy + col + 1);
        }
    } else if subtype == DFCS_SCROLLRIGHT {
        // Paint column-by-column in reverse (right arrow ▶):
        // Each new column steps 1px right (fixed width) while shrinking vertically to the right tip:
        //
        //          (top: cy - span) ───►[cy]◄─── (bottom: cy + span + 1)
        //                                 │
        //   ┌─ Inner box ─────────────────┼─────────────────────────────┐
        //   │                     [■]     .     .                       │ <── (cy-2)
        //   │                     [■]    [■]    .                       │ <── (cy-1)
        //   │  left_x ──────────► [■]    [■]   [■]                      │ <── (cy-0)
        //   │                     [■]    [■]    .                       │ <── (cy+1)
        //   │                     [■]     .     .                       │ <── (cy+2)
        //   └──────────────────────┼──────┼─────┼───────────────────────┘
        //                          ▲      ▲     ▲
        //                          │      │     └── col 2: 1px tall tip  (span = 0)
        //                          │      └──────── col 1: 3px tall strip(span = 1)
        //                          └─────────────── col 0: 5px tall base (span = 2)
        let left_x = cx - arrow_span / 2;
        for col in 0..arrow_span {
            // Same countdown-shrinking logic as `DFCS_SCROLLDOWN` above.
            let span = arrow_span - 1 - col;
            fill_strip(left_x + col, cy - span, left_x + col + 1, cy + span + 1);
        }
    }
}

/// Intercepts `user32!FillRect` during dark mode to replace `user32`'s internal
/// `BS_PATTERN` dithered scrollbar-track brush (`gpsi->hbrGray`) with our dark `COLOR_SCROLLBAR` brush.
unsafe extern "system" fn hooked_fill_rect(hdc: HDC, lprc: *const RECT, hbr: HBRUSH) -> i32 {
    let brush = if theme::is_dark_mode() && !hbr.is_invalid() {
        let mut lb = LOGBRUSH::default();
        let got = unsafe {
            GetObjectW(
                hbr.into(),
                std::mem::size_of::<LOGBRUSH>() as i32,
                Some((&raw mut lb).cast()),
            )
        };
        if got > 0
            && lb.lbStyle == BS_PATTERN
            && let Some(dark_scroll) = theme::dark_sys_color_brush(COLOR_SCROLLBAR.0)
        {
            dark_scroll
        } else {
            hbr
        }
    } else {
        hbr
    };

    if let Some(detour) = HOOK_FILL_RECT.get() {
        let original: FnFillRect = unsafe { std::mem::transmute(detour.trampoline()) };
        return unsafe { original(hdc, lprc, brush) };
    }

    0
}

/// Returns `true` when `hdc` belongs to a Win32 `"ScrollBar"` control.
fn is_scrollbar_dc(hdc: HDC) -> bool {
    let hwnd = unsafe { WindowFromDC(hdc) };
    if hwnd.0.is_null() {
        return false;
    }

    let mut cls = [0u16; 16];
    let len = unsafe { GetClassNameW(hwnd, &mut cls) } as usize;
    let scrollbar_cls = w!("ScrollBar");

    len > 0 && &cls[..len] == unsafe { scrollbar_cls.as_wide() }
}

/// Intercepts `user32!InvertRect` during dark mode so pressed scrollbar tracks
/// dim-highlight via `PATINVERT` instead of inverting to bright white.
///
/// # Why `#222222` + `PATINVERT` instead of a solid fill?
///
/// Windows calls `InvertRect` both when you press AND when you release the mouse button.
/// If we just painted a solid color, releasing the mouse wouldn't restore the original track.
/// Using `PATINVERT` (XOR) works like a toggle switch because `XORing` twice restores the original
/// color (`(A ^ B) ^ B == A`), turning `#1A1A1A` into a subtle `#383838` instead of glaring `#FFFFFF`:
///
/// ```text
/// ├── 1. Track painted earlier by hooked_fill_rect -> hdc already holds #1A1A1A (COLOR_SCROLLBAR)
/// │
/// ├── 2. Mouse pressed -> system calls InvertRect() -> enters hooked_invert_rect
/// │    ├──> SelectObject(hdc, #222222) borrows our dim brush (saving old_brush)
/// │    ├──> PatBlt(..., PATINVERT) reads #1A1A1A from hdc and XORs it with #222222:
/// │    │    #1A1A1A ^ #222222 = #383838 (subtle dark-gray highlight, no white flash)
/// │    └──> SelectObject(hdc, old_brush) returns the original brush & exits
/// │
/// └── 3. Mouse released -> system calls InvertRect() again -> re-enters hooked_invert_rect
///      ├──> SelectObject(hdc, #222222) borrows our dim brush again
///      ├──> PatBlt(..., PATINVERT) XORs the #383838 pixels on hdc a second time:
///      │    #383838 ^ #222222 = #1A1A1A (snaps cleanly back to original color via (A ^ B) ^ B == A)
///      └──> SelectObject(hdc, old_brush) returns the original brush & exits
/// ```
unsafe extern "system" fn hooked_invert_rect(hdc: HDC, lprc: *const RECT) -> BOOL {
    if theme::is_dark_mode()
        && !hdc.is_invalid()
        && is_scrollbar_dc(hdc)
        && let Some(rc) = unsafe { lprc.as_ref() }
        && let Some(brush) = theme::dark_scroll_invert_brush()
    {
        let w = rc.right - rc.left;
        let h = rc.bottom - rc.top;
        let old_brush = unsafe { SelectObject(hdc, brush.into()) };
        let ok = unsafe { PatBlt(hdc, rc.left, rc.top, w, h, PATINVERT) };
        if !old_brush.is_invalid() {
            unsafe { SelectObject(hdc, old_brush) };
        }
        return ok;
    }

    if let Some(detour) = HOOK_INVERT_RECT.get() {
        let original: FnInvertRect = unsafe { std::mem::transmute(detour.trampoline()) };
        return unsafe { original(hdc, lprc) };
    }

    FALSE
}

/// Erases the dirty background region of `hdc` using a dark-mode brush mapped from
/// the window class's `hbrBackground`.
///
/// Returns `Some(LRESULT(1))` if the background was successfully erased (indicating
/// to Win32 that `WM_ERASEBKGND` is handled to prevent white flickering), or `None`
/// to let default processing take over.
fn erase_dark_background(hwnd: HWND, hdc: HDC) -> Option<LRESULT> {
    const SYS_COLOR_COUNT: usize = 31;

    let raw_hbr = unsafe { GetClassLongPtrW(hwnd, GCLP_HBRBACKGROUND) } as usize;
    if raw_hbr == 0 {
        return None;
    }

    // In Win32, when a window class is registered (`WNDCLASS(EX).hbrBackground`),
    // developers can specify either a real `HBRUSH` handle or a standard system color.
    //
    // If a system color index is used, Windows convention requires it to be offset by +1
    // (e.g., `(HBRUSH)(COLOR_WINDOW + 1)`). This is because `0` represents `NULL` (meaning
    // the window handles its own background erasing), but the 0th system color index is
    // valid (`COLOR_SCROLLBAR == 0`).
    //
    // Since we hooked `DefWindowProcW`, `win32k` has not yet unpacked this value. We query
    // the raw class value directly via `GetClassLongPtrW`, so any value in the range [1, 31]
    // is a biased system color index. We must manually subtract 1 to recover the true
    // `COLOR_*` index before requesting its dark-mode counterpart.
    if !(1..=SYS_COLOR_COUNT).contains(&raw_hbr) {
        return None;
    }
    let dark_brush = theme::dark_sys_color_brush((raw_hbr - 1) as i32)?;

    let mut rect = RECT::default();
    // Path A (Patch exposed areas only):
    // In modern DWM, top-level window overlaps are composited, but `GetClipBox` is still
    // vital for newly exposed strips during RESIZING (WM_SIZE), scrolling, or child-control
    // relayouts. Patching only this exposed dirty slice avoids violent full-window flickers.
    let got_clip = unsafe { GetClipBox(hdc, &raw mut rect) } != GDI_REGION_TYPE(ERROR);
    // Path B (Full repaint fallback):
    // If we fail to spot the exposed slice, fall back to `GetClientRect` and paint the whole
    // canvas blindly. If we can't even get the window bounds, the window is dead—bail out.
    if !got_clip && unsafe { GetClientRect(hwnd, &raw mut rect) }.is_err() {
        return None;
    }

    unsafe { FillRect(hdc, &raw const rect, dark_brush) };

    Some(LRESULT(1))
}

struct WindowDcGuard {
    hwnd: HWND,
    hdc: HDC,
}

impl WindowDcGuard {
    fn acquire(hwnd: HWND) -> Option<Self> {
        let hdc = unsafe { GetWindowDC(Some(hwnd)) };
        (!hdc.is_invalid()).then_some(Self { hwnd, hdc })
    }
}

impl Drop for WindowDcGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = ReleaseDC(Some(self.hwnd), self.hdc);
        }
    }
}

/// Subclasses a `ComboLBox` / `Auto-Suggest Dropdown` popup to repaint its 1px `WS_BORDER`
/// frame in dark mode.
///
/// Windows animates combo dropdowns via `WM_PRINT` (`PRF_NONCLIENT`) instead of `WM_NCPAINT`,
/// and `win32k` paints the outer border with light-mode `gpsi` brushes in both paths.
const COMBO_LBOX_SUBCLASS_ID: usize = 100;
pub(super) fn subclass_combo_lbox(hwnd: HWND) {
    unsafe {
        let _ = SetWindowSubclass(hwnd, Some(combo_lbox_proc), COMBO_LBOX_SUBCLASS_ID, 0);
    }
}

unsafe extern "system" fn combo_lbox_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    uid_subclass: usize,
    _dw_ref_data: usize,
) -> LRESULT {
    // # Why handle `WM_NCPAINT`, `WM_PAINT`, and `WM_PRINT`?
    //
    // Windows picks a different painting path depending on whether combo animation is enabled:
    // ├── Animation OFF (e.g., "Slide open combo boxes" disabled, RDP, or best performance):
    // │    Win32 sends `WM_NCPAINT` -> `WM_ERASEBKGND` -> `WM_PAINT`. Because `WS_BORDER` is only
    // │    1px thick, `x = 1` and `x = width - 2` lie inside the client area, so `WM_PAINT` overwrites
    // │    those inner 1px vertical lines back to white after `WM_NCPAINT` runs.
    // └── Animation ON (Windows default):
    //      `AnimateWindow` sends `WM_PRINT` (`PRF_NONCLIENT`) into an offscreen `HDC`, painting
    //      client and border in one pass before returning.
    //
    // Repainting via `paint_dark_border` after `DefSubclassProc` on all three messages keeps
    // both the outer 1px border and inner left/right lines dark regardless of animation settings.
    if matches!(msg, WM_NCPAINT | WM_PAINT) && theme::is_dark_mode() {
        // Let the default handler paint items and any `WS_VSCROLL` scrollbar first, then overwrite
        // the light border (and inner left/right 1px lines) via `paint_dark_border`.
        let res = unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) };
        if let Some(dc) = WindowDcGuard::acquire(hwnd) {
            paint_dark_border(hwnd, dc.hdc);
        }
        return res;
    }
    if msg == WM_PRINT
        && theme::is_dark_mode()
        && (lparam.0 & PRF_NONCLIENT as isize) != 0
        && wparam.0 != 0
    {
        let res = unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) };
        paint_dark_border(hwnd, HDC(wparam.0 as *mut _));
        return res;
    }

    if msg == WM_NCDESTROY {
        unsafe {
            let _ = RemoveWindowSubclass(hwnd, Some(combo_lbox_proc), uid_subclass);
        }
    }

    unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) }
}

fn paint_dark_border(hwnd: HWND, hdc: HDC) {
    let mut rect = RECT::default();
    if unsafe { GetWindowRect(hwnd, &raw mut rect) }.is_ok() {
        let mut border_rect = RECT {
            left: 0,
            top: 0,
            right: rect.right - rect.left,
            bottom: rect.bottom - rect.top,
        };
        // # Why call `draw_dark_edge` twice?
        //
        // `ComboLBox` only has one real border (`WS_BORDER`), but also leaves a 1px white gap
        // along `x = 1` and `x = w - 2` inside the client area (invisible in light mode, glaring
        // on a dark background). We reuse `draw_dark_edge`'s built-in 1px-shrink behavior to
        // cover both layers without manually computing `FillRect` coordinates:
        // ├── Pass 1 (`BF_RECT`): paints the outer 1px `WS_BORDER` ring (`COLOR_WINDOWFRAME` =
        // │    `#646464` in light mode) with `COLOR_BTNSHADOW` and shrinks `border_rect` by 1px.
        // └── Pass 2 (`BF_LEFT | BF_RIGHT`): using the shrunken rect, paints only the inner
        //      left/right 1px white lines (`x = 1`, `x = width - 2`) with `COLOR_BTNFACE` so top
        //      and bottom rows are not clipped.
        //
        // Example for width `w = 100` (0-based pixel columns `0..=99`):
        // ```text
        // col:    0       1     2  ...  97    98      99
        //        x=0     x=1                 x=w-2   x=w-1
        //         │       │                    │       │
        //         ▼       ▼                    ▼       ▼
        //       ┌───┐   ┌───┐                ┌───┐   ┌───┐
        //       │Gry│   │Wht│  ...items...   │Wht│   │Gry│
        //       └───┘   └───┘                └───┘   └───┘
        //       Pass 1  Pass 2               Pass 2  Pass 1
        // ```
        draw_dark_edge(hdc, &mut border_rect, BDR_SUNKENOUTER, BF_RECT | BF_FLAT);
        draw_dark_edge(
            hdc,
            &mut border_rect,
            BDR_SUNKENINNER,
            BF_LEFT | BF_RIGHT | BF_FLAT,
        );
    }
}

/// Overpaints non-client `WS_EX_STATICEDGE` (`msctls_progress32` address bars) and
/// `WS_EX_CLIENTEDGE` (`Edit`, `SysListView32`, `ListBox`, `SysTreeView32`) frames in dark mode
/// after `DefWindowProcW(WM_NCPAINT)`.
///
/// Win32's `win32k` paints these edges with kernel light-mode `gpsi` brushes (`#A0A0A0` / `#FFFFFF`),
/// bypassing user-mode `GetSysColor` / `DrawEdge` hooks. Overpainting after `original(...)`
/// preserves any other non-client chrome (such as scrollbars on multi-line `Edit` or list views).
fn paint_dark_nc_edge(hwnd: HWND) {
    let ex_style = unsafe { GetWindowLongW(hwnd, GWL_EXSTYLE) } as u32;
    let has_static = (ex_style & WS_EX_STATICEDGE.0) != 0;
    let has_client = (ex_style & WS_EX_CLIENTEDGE.0) != 0;
    // Only handle controls that have *either* a 1px edge (`STATICEDGE`) or a 2px edge
    // (`CLIENTEDGE`) — skip if it has neither, or if both are somehow set at once.
    // Otherwise, Windows stacks both into a 3px border, and our 1px/2px overpaint
    // would leave an ugly uncovered inner edge.
    if (!has_static && !has_client) || (has_static && has_client) {
        return;
    }

    let mut cls = [0u16; 32];
    let len = unsafe { GetClassNameW(hwnd, &mut cls) } as usize;
    if len == 0 {
        return;
    }
    let name = &cls[..len];

    // Address bar (`msctls_progress32`) uses a 1px sunken `WS_EX_STATICEDGE` frame.
    let edge = if has_static {
        let progress_cls = w!("msctls_progress32");
        if name != unsafe { progress_cls.as_wide() } {
            return;
        }
        BDR_SUNKENOUTER
    }
    // Common sunken controls use a 2px `WS_EX_CLIENTEDGE` frame (outer + inner rings).
    else {
        let edit_cls = w!("Edit");
        let listview_cls = w!("SysListView32");
        let listbox_cls = w!("ListBox");
        let treeview_cls = w!("SysTreeView32");
        if name == unsafe { edit_cls.as_wide() }
            || name == unsafe { listview_cls.as_wide() }
            || name == unsafe { listbox_cls.as_wide() }
            || name == unsafe { treeview_cls.as_wide() }
        {
            BDR_SUNKENOUTER | BDR_SUNKENINNER
        }
        // Skip `WS_EX_CLIENTEDGE` controls other than `Edit`, `SysListView32`, `ListBox`,
        // or `SysTreeView32`.
        else {
            return;
        }
    };

    let mut rect = RECT::default();
    if unsafe { GetWindowRect(hwnd, &raw mut rect) }.is_err() {
        return;
    }

    let Some(dc) = WindowDcGuard::acquire(hwnd) else {
        return;
    };
    let mut border_rect = RECT {
        left: 0,
        top: 0,
        right: rect.right - rect.left,
        bottom: rect.bottom - rect.top,
    };
    draw_dark_edge(dc.hdc, &mut border_rect, edge, BF_RECT);
}

/// Intercepts `user32!DefDlgProcW` (the default fallback handler for `#32770`
/// dialogs — the dialog equivalent of `DefWindowProcW`) in dark mode.
///
/// # Why hook this?
/// `#32770` dialogs (Properties, confirmation prompts, "Save search", etc.)
/// fall through to `DefDlgProcW` instead of `DefWindowProcW`, so we hook it
/// too to give them dark `WM_CTLCOLOR*` colors and brushes.
unsafe extern "system" fn hooked_def_dlg_proc_w(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if theme::is_dark_mode()
        && let Some(result) = handle_dark_ctlcolor(msg, wparam)
    {
        return result;
    }

    if let Some(detour) = HOOK_DEF_DLG_PROC_W.get() {
        let original: FnDefDlgProcW = unsafe { std::mem::transmute(detour.trampoline()) };
        return unsafe { original(hwnd, msg, wparam, lparam) };
    }

    LRESULT(0)
}

/// Intercepts `user32!DefWindowProcW` (the default fallback handler for regular
/// windows) in dark mode.
///
/// # Why hook this?
/// When a window or control doesn't handle these messages itself, they fall
/// through to `DefWindowProcW`, which reads hardcoded light colors from kernel
/// memory (`gpsi`) and skips our `GetSysColor*` hooks:
/// - `WM_ERASEBKGND` — e.g., newly exposed strips when resizing or relayouting
///   child containers registered with a `COLOR_* + 1` class brush.
/// - `WM_CTLCOLOR*`  — e.g., plain `Edit` boxes, `Static` labels, or `Button`
///   controls inside a regular container window (otherwise white background).
/// - `WM_NCPAINT`    — e.g., the 1px `WS_EX_STATICEDGE` frame around the
///   `msctls_progress32` address bar (otherwise drawn `#A0A0A0` / `#FFFFFF`),
///   and the 2px `WS_EX_CLIENTEDGE` frame around `Edit` controls.
unsafe extern "system" fn hooked_def_window_proc_w(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // 1. Background erase:
    // By default, `win32k` unpacks biased `hbrBackground` indices (`1..=31`) from its kernel
    // light-mode `gpsi` brush table (bypassing our `GetSysColorBrush` hook). Fill the dirty
    // region with the matching dark brush instead.
    if msg == WM_ERASEBKGND
        && theme::is_dark_mode()
        && wparam.0 != 0
        && let Some(result) = erase_dark_background(hwnd, HDC(wparam.0 as *mut _))
    {
        return result;
    }

    // 2. Control & dialog colors:
    if theme::is_dark_mode()
        && let Some(result) = handle_dark_ctlcolor(msg, wparam)
    {
        return result;
    }

    // 3. Address bar & edit control outer borders:
    // `win32k` paints `WS_EX_STATICEDGE` / `WS_EX_CLIENTEDGE` in `DefWindowProcW(WM_NCPAINT)` with
    // hardcoded light `gpsi` brushes (`#A0A0A0` / `#FFFFFF`). Repaint the 1px sunken frame ourselves
    // so `msctls_progress32` address bars stay dark (including in `#32770` dialogs like "Save search"),
    // and repaint the 2px sunken frame for `Edit` controls.
    if let Some(detour) = HOOK_DEF_WINDOW_PROC_W.get() {
        let original: FnDefWindowProcW = unsafe { std::mem::transmute(detour.trampoline()) };
        let res = unsafe { original(hwnd, msg, wparam, lparam) };
        if msg == WM_NCPAINT && theme::is_dark_mode() {
            paint_dark_nc_edge(hwnd);
        }
        return res;
    }

    LRESULT(0)
}

/// Gives default `WM_CTLCOLOR*` messages dark text/background colors and a dark `HBRUSH`.
///
/// # Why this exists
/// Before painting an edit box, static text, button, or dialog background, Windows
/// asks its parent for colors via `WM_CTLCOLOR*`. If the parent doesn't handle it,
/// the message falls through to `DefWindowProcW` or `DefDlgProcW`, which read
/// hardcoded light colors from kernel memory (`gpsi`) and skip our `GetSysColor*`
/// hooks.
///
/// Shared by both `hooked_def_window_proc_w` and `hooked_def_dlg_proc_w`.
/// Returns `None` if this message isn't asking for control colors, so the caller
/// passes it back to Windows unchanged.
fn handle_dark_ctlcolor(msg: u32, wparam: WPARAM) -> Option<LRESULT> {
    // Pick (background, text) colors based on which control is asking:
    let (bg_idx, fg_idx) = match msg {
        WM_CTLCOLOREDIT | WM_CTLCOLORLISTBOX => (COLOR_WINDOW.0, COLOR_WINDOWTEXT.0), // edit boxes & dropdown listboxes (pure black bg)
        WM_CTLCOLORDLG | WM_CTLCOLORSTATIC => (COLOR_BTNFACE.0, COLOR_WINDOWTEXT.0), // dialog bg & labels
        WM_CTLCOLORBTN => (COLOR_BTNFACE.0, COLOR_BTNTEXT.0), // buttons / checkboxes / radios
        _ => return None, // not a WM_CTLCOLOR* message we handle -> let Windows handle it
    };
    let brush = theme::dark_sys_color_brush(bg_idx)?;
    let hdc = HDC(wparam.0 as *mut _);
    if !hdc.is_invalid() {
        if let Some(bg) = theme::dark_sys_color(bg_idx) {
            unsafe { SetBkColor(hdc, COLORREF(bg)) };
        }
        if let Some(fg) = theme::dark_sys_color(fg_idx) {
            unsafe { SetTextColor(hdc, COLORREF(fg)) };
        }
    }
    Some(LRESULT(brush.0 as isize))
}

/// Intercepts `user32!DrawTextW` in dark mode so light `COLOR_WINDOWTEXT` text drawn
/// transparently onto any hardcoded bright offscreen banner (such as the Shell copy-progress
/// header gradient, though it is not hardcoded to that dialog) switches to black for readability.
///
/// # Flow
///
/// ```text
/// hooked_draw_text_w(hdc, ..., lprc, format)
/// │
/// ├── 1. Guard checks (skip straight to original if any fails):
/// │    ├── Dark mode on, valid `hdc` & `lprc`
/// │    ├── `(format & DT_CALCRECT.0) == 0` -> no `DT_CALCRECT` means really drawing (with it, only measuring)
/// │    ├── `GetBkMode == TRANSPARENT`      -> text is overlaid directly on a background
/// │    ├── `WindowFromDC(hdc).is_null()`   -> offscreen memory bitmap in RAM (e.g. copy banner gradient;
/// │    │                                      fast & accurate GetPixel, no slow window-DC readback or
/// │    │                                      occlusion/clipping issues, and leaves normal window text untouched)
/// │    └── `fg == dark COLOR_WINDOWTEXT`   -> about to draw light-colored text
/// │        (`DrawTextW` has no color param — `fg` comes from `GetTextColor(hdc)`; `COLORREF` is `0xXXBBGGRR`,
/// │         so `& 0x00FF_FFFF` strips any high-byte palette flag and compares pure BGR)
/// │
/// ├── 2. Sample background pixel:
/// │    └── `GetPixel(hdc, rc.left, mid_y)` -> peek at the background right behind the text
/// │
/// └── 3. `is_bright_bg(pixel)`?
///      ├── true  (bright bg, luminance > 180) -> swap text color to black -> original(...) -> restore `fg`
///      └── false (dark bg / invalid pixel)    -> call original(...) untouched
/// ```
unsafe extern "system" fn hooked_draw_text_w(
    hdc: HDC,
    lpch_text: *const u16,
    cch_text: i32,
    lprc: *mut RECT,
    format: u32,
) -> i32 {
    let Some(detour) = HOOK_DRAW_TEXT_W.get() else {
        return 0;
    };
    let original: FnDrawTextW = unsafe { std::mem::transmute(detour.trampoline()) };

    if theme::is_dark_mode()
        && !hdc.is_invalid()
        && !lprc.is_null()
        && (format & DT_CALCRECT.0) == 0
        && unsafe { GetBkMode(hdc) } == TRANSPARENT.0 as i32
        && unsafe { WindowFromDC(hdc) }.0.is_null()
        && let Some(dark_fg) = theme::dark_sys_color(COLOR_WINDOWTEXT.0)
    {
        let fg = unsafe { GetTextColor(hdc) };
        if (fg.0 & 0x00FF_FFFF) == dark_fg {
            let rc = unsafe { *lprc };
            // Sample at `(rc.left, sample_y)` (left edge, vertical midpoint in canvas coords).
            // Example (copy-progress header gradient banner):
            //   ┌───────────────────────────┐   y = 0
            //   │  above (e.g. height 100)  │
            //   └─┬───────────────────────┬─┘   e.g. rc.top = 100
            //     │                       │
            //   20*  text rect            │40   sample_y = 100 + 40 / 2 = 120
            //     │                       │
            //     └───────────────────────┘     e.g. rc.bottom = 140
            //     ^ rc.left
            // Here `140 - 100 = 40` is the text rect's height, and `40 / 2 = 20` is only its
            // relative half-height. Because `GetPixel` takes an absolute Y coordinate on the
            // canvas, we add `rc.top` (`100`) to get `120`, hitting the text rect's true midpoint.
            let sample_y = rc.top + (rc.bottom - rc.top) / 2;
            let pixel = unsafe { GetPixel(hdc, rc.left, sample_y) };
            if is_bright_bg(pixel.0) {
                // Swap -> draw -> restore (same pattern as `hooked_ext_text_out_w` below).
                unsafe { SetTextColor(hdc, COLORREF(theme::rgb(0x00, 0x00, 0x00))) };
                let res = unsafe { original(hdc, lpch_text, cch_text, lprc, format) };
                unsafe { SetTextColor(hdc, fg) };

                return res;
            }
        }
    }

    unsafe { original(hdc, lpch_text, cch_text, lprc, format) }
}

/// Returns `true` when `pixel` (a GDI `COLORREF`) is valid and bright enough that light
/// dark-mode text (`COLOR_WINDOWTEXT`) would be hard to read on top of it.
fn is_bright_bg(pixel: u32) -> bool {
    const CLR_INVALID: u32 = 0xFFFF_FFFF;
    if pixel == CLR_INVALID {
        return false;
    }

    let r = pixel & 0xFF;
    let g = (pixel >> 8) & 0xFF;
    let b = (pixel >> 16) & 0xFF;
    // ITU-R BT.601 perceived luminance (0 = black, 255 = white).
    // Human eyes are most sensitive to green (58.7%), then red (29.9%), and least to blue (11.4%);
    // scaling by 299 / 587 / 114 and dividing by 1000 keeps it integer-only (299 + 587 + 114 = 1000).
    // `> 180` (~70% brightness) flags light backgrounds (e.g. pale blue banner, white) so the
    // caller switches light text to black; darker backgrounds keep the light text as-is.
    (r * 299 + g * 587 + b * 114) / 1000 > 180
}

/// Intercepts `gdi32!ExtTextOutW` in dark mode to catch text drawn with GDI's
/// default black-on-white colors.
///
/// # Why hook `ExtTextOutW`?
/// Some internal controls (like the search box placeholder text drawn by
/// `DirectUIHWND`) call `DrawTextExW` without calling `SetBkColor` / `SetBkMode`
/// first. Because GDI's default is hardcoded (opaque white background + black
/// text), our `GetSysColor` and `WM_CTLCOLOREDIT` hooks never see it.
///
/// `DrawTextExW` and other text APIs all end up calling `gdi32!ExtTextOutW`,
/// so we intercept it here and swap colors right before drawing.
///
/// # Note: What it checks (NOT text content)
/// It does not match any specific string. It only checks the `hdc` state:
/// - Dark mode is enabled
/// - Background mode is `OPAQUE` (fills a solid box behind the text)
/// - Not a 1bpp black-and-white bitmap (so disabled menu text via `GrayString`
///   isn't inverted)
/// - Background is pure white (`#FFFFFF`) and text is pure black (`#000000`)
unsafe extern "system" fn hooked_ext_text_out_w(
    hdc: HDC,
    x: i32,
    y: i32,
    options: u32,
    lprect: *const RECT,
    lpstring: *const u16,
    c: u32,
    lpdx: *const i32,
) -> BOOL {
    let Some(detour) = HOOK_EXT_TEXT_OUT_W.get() else {
        return FALSE;
    };
    let original: FnExtTextOutW = unsafe { std::mem::transmute(detour.trampoline()) };

    if theme::is_dark_mode()
        && !hdc.is_invalid()
        && unsafe { GetBkMode(hdc) } == OPAQUE.0 as i32
        && !is_monochrome_dc(hdc)
    {
        let bk = unsafe { GetBkColor(hdc) };
        let fg = unsafe { GetTextColor(hdc) };
        if bk.0 == theme::rgb(0xFF, 0xFF, 0xFF)
            && fg.0 == theme::rgb(0x00, 0x00, 0x00)
            && let Some(dark_bk) = theme::dark_sys_color(COLOR_WINDOW.0)
            && let Some(dark_fg) = theme::dark_sys_color(COLOR_WINDOWTEXT.0)
        {
            // # Why call SetBkColor / SetTextColor twice? (Swap -> Draw -> Restore)
            //
            // 1. Before `original(...)`: temporarily switch `hdc` to dark background / light text
            //    so this single text draw renders with dark colors.
            // 2. Call `original(...)`: actually draw the text using those swapped colors.
            // 3. After `original(...)`: immediately restore the original `bk` / `fg`.
            //
            // The caller owns this `hdc` and does not know we swapped its colors. Without
            // restoring them, whatever the caller draws next on this same `hdc` could be
            // affected by our leftover color state.
            unsafe {
                SetBkColor(hdc, COLORREF(dark_bk));
                SetTextColor(hdc, COLORREF(dark_fg));
            }
            let res = unsafe { original(hdc, x, y, options, lprect, lpstring, c, lpdx) };
            unsafe {
                SetBkColor(hdc, bk);
                SetTextColor(hdc, fg);
            }
            return res;
        }
    }

    unsafe { original(hdc, x, y, options, lprect, lpstring, c, lpdx) }
}

/// Checks whether `hdc` is a 1bpp black-and-white bitmap DC.
///
/// For example, when drawing disabled menu text (`GrayString`), Windows first
/// draws the text onto a pure black-and-white bitmap before turning it gray.
/// If we swap its colors here, the disabled text gets inverted and looks broken.
///
/// # Flow
///
/// ```text
/// is_monochrome_dc(hdc)
/// │
/// ├── 1. GetCurrentObject(hdc, OBJ_BITMAP) -> grab the HBITMAP currently selected into hdc
/// │    └── invalid handle (e.g. not a memory bitmap DC) -> return false
/// │
/// ├── 2. GetObjectW(hbm, ..., &mut bm) -> fill a BITMAP info struct (width, height, color depth)
/// │    └── got == 0 (query failed) -> return false
/// │
/// └── 3. bm.bmBitsPixel == 1?
///      ├── true  -> 1bpp pure black & white bitmap -> skip color swap
///      └── false -> normal color bitmap (e.g. 32bpp) -> safe to swap
/// ```
fn is_monochrome_dc(hdc: HDC) -> bool {
    let hbm = unsafe { GetCurrentObject(hdc, OBJ_BITMAP) };
    if hbm.is_invalid() {
        return false;
    }
    let mut bm = BITMAP::default();
    let got = unsafe {
        GetObjectW(
            hbm,
            std::mem::size_of::<BITMAP>() as i32,
            Some((&raw mut bm).cast()),
        )
    };
    got > 0 && bm.bmBitsPixel == 1
}
