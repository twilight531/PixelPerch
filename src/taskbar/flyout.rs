//! A glass popup beside the dock: the windows of an app with several, the
//! dock's menus, and later the hidden tray icons. It springs out of the
//! button that opened it, takes focus, and closes (fading) as soon as it
//! loses focus, or on Esc. The host owns it and draws its content.

use std::sync::Once;

use windows::Foundation::Numerics::Vector2;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Dwm::{DWMWA_USE_HOSTBACKDROPBRUSH, DwmSetWindowAttribute};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::VK_ESCAPE;
use windows::Win32::UI::WindowsAndMessaging::{
    CS_DBLCLKS, CreateWindowExW, DefWindowProcW, DestroyWindow, HWND_TOPMOST, IDC_ARROW, LoadCursorW, PostMessageW, RegisterClassExW,
    SWP_NOMOVE, SWP_NOSIZE, SWP_SHOWWINDOW, SetForegroundWindow, SetWindowPos, WA_INACTIVE, WM_ACTIVATE, WM_CLOSE, WM_KEYDOWN, WNDCLASSEXW,
    WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};
use windows::core::{BOOL, PCWSTR, Result, w};

use super::geometry::{self, Side};
use super::tray::parse::TrayId;
use crate::config::{Rgba, Theme};
use crate::layout::{RectF, RectI};
use crate::monitors::MonitorInfo;
use crate::render::device::RenderDevice;
use crate::render::island::IslandVisual;
use crate::ui::painter::{Painter, TextCache, draw_on};

pub const CLASS: PCWSTR = w!("PixelPerchFlyout");

/// Corner radius and the gap from the dock (DIP).
const RADIUS: f32 = 12.0;
const GAP: f32 = 8.0;
/// A second click on the button that opened it, this soon after it
/// closed, means "close", not "open again" (ms).
const REOPEN_MS: u64 = 300;
/// The windows list (DIP): padding, row height and the close button.
pub const PAD: f32 = 6.0;
pub const ROW_H: f32 = 36.0;
pub const CLOSE_W: f32 = 32.0;
pub const LIST_W: f32 = 280.0;
/// How long a closed flyout takes to fade before it is dropped (ms); a
/// little longer than the fade itself.
pub const FADE_MS: u32 = 160;
/// A glass menu (DIP): its width and row heights.
pub const MENU_W: f32 = 220.0;
pub const MENU_TASK_W: f32 = 260.0;
pub const MENU_ROW_H: f32 = 32.0;
pub const MENU_HEADER_H: f32 = 26.0;
pub const MENU_SEP_H: f32 = 9.0;
/// The hover highlight, as on the dock.
const HOVER_RADIUS: f32 = 8.0;
const HOVER_ALPHA: u8 = 0x24;

/// What a flyout shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FlyoutKind {
    /// The windows of the app with this group key.
    Windows(String),
    Menu(MenuOf),
    TrayOverflow,
}

/// Which menu a flyout is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MenuOf {
    /// Right click on the app with this group key.
    Task(String),
    /// Secondary right-click submenu on the app row inside `Task`.
    TaskApp(String),
    /// The apps that didn't fit.
    More,
    /// Right click on the dock itself.
    Dock,
    /// Right click on a tray icon whose app can't be reached.
    Tray(TrayId),
    /// The keyboard languages.
    Lang,
    /// Right click on the network status button.
    Net,
    /// Right click on the volume/speaker button.
    Sound,
    /// Right click on the battery button.
    Battery,
    /// Right click on the clock/date button.
    Clock,
}

/// Whether a click should open `kind`, given when a flyout last closed.
pub fn should_reopen(last_close: Option<(&FlyoutKind, u64)>, kind: &FlyoutKind, now_ms: u64) -> bool {
    !matches!(last_close, Some((k, t)) if k == kind && now_ms.saturating_sub(t) < REOPEN_MS)
}

/// The rows of a windows list `w` DIP wide.
pub fn row_rects(n: usize, w: f32) -> Vec<RectF> {
    (0..n).map(|i| RectF { x: PAD, y: PAD + i as f32 * ROW_H, w: w - 2.0 * PAD, h: ROW_H }).collect()
}

pub fn list_height(n: usize) -> f32 {
    2.0 * PAD + n as f32 * ROW_H
}

/// Kind of row inside a glass menu.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MenuRowKind {
    Item,
    Header,
    Separator,
}

impl MenuRowKind {
    pub fn height(self) -> f32 {
        match self {
            MenuRowKind::Item => MENU_ROW_H,
            MenuRowKind::Header => MENU_HEADER_H,
            MenuRowKind::Separator => MENU_SEP_H,
        }
    }
}

/// The rows of a menu of `n` items.
pub fn menu_rows(n: usize) -> Vec<RectF> {
    (0..n).map(|i| RectF { x: PAD, y: PAD + i as f32 * MENU_ROW_H, w: MENU_W - 2.0 * PAD, h: MENU_ROW_H }).collect()
}

/// A menu's size (DIP).
pub fn menu_size(n: usize) -> (f32, f32) {
    (MENU_W, 2.0 * PAD + n as f32 * MENU_ROW_H)
}

/// Computes row rectangles and total `(width, height)` in DIP for mixed menu rows.
pub fn menu_layout(kinds: &[MenuRowKind], width: f32) -> (Vec<RectF>, (f32, f32)) {
    let mut rects = Vec::with_capacity(kinds.len());
    let mut y = PAD;
    let w = width - 2.0 * PAD;
    for kind in kinds {
        let h = kind.height();
        rects.push(RectF { x: PAD, y, w, h });
        y += h;
    }
    (rects, (width, y + PAD))
}

/// Hit-tests menu rows, ignoring non-interactive headers and separators.
pub fn menu_hit_kinds(rows: &[RectF], kinds: &[MenuRowKind], x: f32, y: f32) -> Option<usize> {
    rows.iter()
        .zip(kinds)
        .position(|(r, k)| *k == MenuRowKind::Item && r.contains(x, y))
}

/// Maximum menu height in DIP between `anchor` and the screen's `monitor` edge
/// along `side`, keeping a `GAP` on both ends.
pub fn menu_max_height(anchor: RectI, monitor: RectI, scale: f32, side: Side) -> f32 {
    let px = match side {
        Side::Bottom => anchor.top - monitor.top,
        Side::Top => monitor.bottom - anchor.bottom,
        Side::Left | Side::Right => monitor.bottom - monitor.top,
    };
    (px as f32 / scale - 2.0 * GAP).max(0.0)
}

/// Trims Jump List `sections` (`(item_count, is_tasks, has_header)`) so the menu fits
/// within `max_h` DIP alongside `fixed_items`. Drops lines from the longest
/// non-Tasks section first, dropping Tasks only when nothing else remains.
pub fn fit_jump_sections(sections: &[(usize, bool, bool)], fixed_items: usize, max_h: f32) -> Vec<usize> {
    let mut keep: Vec<usize> = sections.iter().map(|s| s.0).collect();
    let total_h = |k: &[usize]| -> f32 {
        let mut jump_h = 0.0;
        for (i, &n) in k.iter().enumerate() {
            if n > 0 {
                jump_h += MENU_SEP_H + if sections[i].2 { MENU_HEADER_H } else { 0.0 } + n as f32 * MENU_ROW_H;
            }
        }
        2.0 * PAD + fixed_items as f32 * MENU_ROW_H + jump_h
    };
    while total_h(&keep) > max_h {
        let longest = |tasks: bool| {
            (0..keep.len())
                .filter(|&i| sections[i].1 == tasks && keep[i] > 0)
                .max_by_key(|&i| (keep[i], i))
        };
        let Some(i) = longest(false).or_else(|| longest(true)) else { break };
        keep[i] -= 1;
    }
    keep
}

/// The tray icons kept off the dock: a grid of square cells.
pub const OVERFLOW_COLS: usize = 5;
pub const OVERFLOW_CELL: f32 = 36.0;

/// The cells of `n` icons under "^", row by row.
pub fn overflow_cells(n: usize) -> Vec<RectF> {
    (0..n)
        .map(|i| {
            let (col, row) = ((i % OVERFLOW_COLS) as f32, (i / OVERFLOW_COLS) as f32);
            RectF { x: PAD + col * OVERFLOW_CELL, y: PAD + row * OVERFLOW_CELL, w: OVERFLOW_CELL, h: OVERFLOW_CELL }
        })
        .collect()
}

/// The "^" flyout's size (DIP) for `n` icons.
pub fn overflow_size(n: usize) -> (f32, f32) {
    let cols = n.clamp(1, OVERFLOW_COLS) as f32;
    let rows = n.div_ceil(OVERFLOW_COLS).max(1) as f32;
    (2.0 * PAD + cols * OVERFLOW_CELL, 2.0 * PAD + rows * OVERFLOW_CELL)
}

pub fn menu_hit(rows: &[RectF], x: f32, y: f32) -> Option<usize> {
    rows.iter().position(|r| r.contains(x, y))
}

/// Where a flyout grows from (px, from its corner): the middle of the
/// button that opened it, brought onto the flyout's nearest edge.
pub fn pop_origin(flyout: RectI, anchor: RectI) -> (f32, f32) {
    let cx = (anchor.left + anchor.right) as f32 / 2.0 - flyout.left as f32;
    let cy = (anchor.top + anchor.bottom) as f32 / 2.0 - flyout.top as f32;
    (cx.clamp(0.0, flyout.width() as f32), cy.clamp(0.0, flyout.height() as f32))
}

/// A part of a windows-list row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RowHit {
    Open(usize),
    Close(usize),
}

pub fn row_hit(rows: &[RectF], x: f32, y: f32) -> Option<RowHit> {
    let i = rows.iter().position(|r| r.contains(x, y))?;
    let r = rows[i];
    Some(if x >= r.x + r.w - CLOSE_W { RowHit::Close(i) } else { RowHit::Open(i) })
}

/// The part of a row a hover lights up.
pub fn hit_rect(rows: &[RectF], h: RowHit) -> Option<RectF> {
    match h {
        RowHit::Open(i) => rows.get(i).map(|r| RectF { w: r.w - CLOSE_W, ..*r }),
        RowHit::Close(i) => rows.get(i).map(|r| RectF { x: r.x + r.w - CLOSE_W, w: CLOSE_W, ..*r }),
    }
}

fn register_class() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| unsafe {
        let Ok(instance) = GetModuleHandleW(None) else { return };
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            // Double clicks on tray icons in the "^" flyout.
            style: CS_DBLCLKS,
            lpfnWndProc: Some(wndproc),
            hInstance: instance.into(),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            lpszClassName: CLASS,
            ..Default::default()
        };
        RegisterClassExW(&wc);
    });
}

/// Places a secondary context menu right near the cursor `(cursor.left, cursor.top)`,
/// opening upward when room allows (matching Windows 11 taskbar Jump List submenus)
/// and clamped within `mon`.
fn cursor_popup_rect(cursor: RectI, w: i32, h: i32, mon: RectI) -> RectI {
    let left = if cursor.left + w <= mon.right {
        cursor.left
    } else {
        cursor.left - w
    }
    .clamp(mon.left, (mon.right - w).max(mon.left));
    let top = if cursor.top - h >= mon.top {
        cursor.top - h
    } else {
        cursor.top
    }
    .clamp(mon.top, (mon.bottom - h).max(mon.top));
    RectI { left, top, right: left + w, bottom: top + h }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_ACTIVATE if (wp.0 & 0xFFFF) as u32 == WA_INACTIVE => {
            unsafe {
                let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(lp.0 as usize), LPARAM(0));
            }
            return LRESULT(0);
        }
        WM_KEYDOWN if wp.0 as u16 == VK_ESCAPE.0 => {
            unsafe {
                let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(1));
            }
            return LRESULT(0);
        }
        _ => {}
    }
    if let Some(r) = super::route(hwnd, msg, wp, lp) {
        return r;
    }
    // The host owns the window: never let Windows destroy it on its own.
    if msg == WM_CLOSE {
        return LRESULT(0);
    }
    unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
}

pub struct Flyout {
    pub hwnd: HWND,
    pub kind: FlyoutKind,
    pub rect: RectI,
    /// Transparent shadow padding (px) around `rect` inside the Win32 window.
    pad: i32,
    visual: IslandVisual,
    scale: f32,
    /// Its size (DIP).
    pub size: (f32, f32),
    /// Where it grows from and shrinks back to (px, from its corner).
    origin: Vector2,
}

impl Flyout {
    /// Computes the screen-space target rect for a flyout before creating it.
    pub fn target_rect(kind: &FlyoutKind, anchor: RectI, mon: &MonitorInfo, side: Side, size_dip: (f32, f32)) -> RectI {
        let s = mon.scale;
        let (w, h) = ((size_dip.0 * s).round() as i32, (size_dip.1 * s).round() as i32);
        let gap = (GAP * s).round() as i32;
        if matches!(kind, FlyoutKind::Menu(MenuOf::TaskApp(_))) {
            cursor_popup_rect(anchor, w, h, mon.rect)
        } else if matches!(kind, FlyoutKind::Menu(MenuOf::Task(_))) {
            geometry::beside(anchor, w, h, mon.rect, gap, side)
        } else {
            geometry::flyout_rect(anchor, w, h, mon.rect, gap, side)
        }
    }

    /// A hidden flyout beside `anchor` (screen px). `show` puts it up.
    pub fn open(dev: &RenderDevice, theme: &Theme, kind: FlyoutKind, anchor: RectI, mon: &MonitorInfo, side: Side, size_dip: (f32, f32)) -> Result<Flyout> {
        register_class();
        let s = mon.scale;
        let (w, h) = ((size_dip.0 * s).round() as i32, (size_dip.1 * s).round() as i32);
        let pad = (crate::render::island::SHADOW_PAD_DIP * s).round() as i32;
        let r = Self::target_rect(&kind, anchor, mon, side, size_dip);
        let (ox, oy) = pop_origin(r, anchor);
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOREDIRECTIONBITMAP,
                CLASS,
                w!("PixelPerch flyout"),
                WS_POPUP,
                r.left - pad,
                r.top - pad,
                w + 2 * pad,
                h + 2 * pad,
                None,
                None,
                Some(GetModuleHandleW(None)?.into()),
                None,
            )?
        };
        // From here, a failure destroys the window.
        let built = (|| {
            let on = BOOL(1);
            unsafe {
                let _ = DwmSetWindowAttribute(hwnd, DWMWA_USE_HOSTBACKDROPBRUSH, (&on as *const BOOL).cast(), size_of::<BOOL>() as u32);
            }
            let mut visual = IslandVisual::new(dev, hwnd)?;
            visual.content_from_island();
            visual.set_pace(super::pace());
            visual.set_theme(theme)?;
            let _ = visual.enable_shadow(dev, s, theme.is_light_surface());
            visual.resize_content(dev, w as f32, h as f32)?;
            let size = Vector2 { x: w as f32, y: h as f32 };
            visual.set_shape(size, Vector2 { x: pad as f32, y: pad as f32 }, RADIUS * s, None, 0.0, false)?;
            Ok(visual)
        })();
        match built {
            Ok(visual) => Ok(Flyout {
                hwnd,
                kind,
                rect: r,
                pad,
                visual,
                scale: s,
                size: size_dip,
                origin: Vector2 { x: ox + pad as f32, y: oy + pad as f32 },
            }),
            Err(e) => {
                unsafe {
                    let _ = DestroyWindow(hwnd);
                }
                Err(e)
            }
        }
    }

    /// Paints the content (DIP coordinates from the flyout's corner).
    pub fn draw(&self, dev: &RenderDevice, text: &TextCache, theme: &Theme, f: impl FnOnce(&mut Painter)) -> Result<()> {
        draw_on(self.visual.content_surface(), &dev.dwrite, text, theme, self.scale, f)
    }

    /// Shows it, springing out of its button, and takes focus so a click
    /// elsewhere closes it.
    pub fn show(&self) {
        if let Err(e) = self.visual.pop(self.origin, true) {
            crate::log::debug(&format!("taskbar flyout animation failed: {e}"));
        }
        unsafe {
            let _ = SetWindowPos(self.hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_SHOWWINDOW | SWP_NOMOVE | SWP_NOSIZE);
            let _ = SetForegroundWindow(self.hwnd);
        }
    }

    /// Shrinks it back toward its button and fades it out; the owner drops
    /// it once that is over (`FADE_MS`).
    pub fn fade_out(&self) {
        if let Err(e) = self.visual.pop(self.origin, false) {
            crate::log::debug(&format!("taskbar flyout animation failed: {e}"));
        }
    }

    /// Lights up `r` (DIP), or fades the light out.
    pub fn show_hover(&mut self, r: Option<RectF>, theme: &Theme) {
        let s = self.scale;
        let px = r.map(|r| RectF { x: r.x * s, y: r.y * s, w: r.w * s, h: r.h * s });
        let c = Rgba(theme.text.0, theme.text.1, theme.text.2, HOVER_ALPHA);
        // Like Windows' menus, the row lights up under the pointer at once.
        if let Err(e) = self.visual.set_highlight_now(px, HOVER_RADIUS * s, c) {
            crate::log::debug(&format!("taskbar flyout hover failed: {e}"));
        }
    }

    /// Its monitor's scale.
    pub fn scale(&self) -> f32 {
        self.scale
    }

    /// A client point (physical px) in DIP relative to the logical glass rect.
    pub fn to_dip(&self, x: i32, y: i32) -> (f32, f32) {
        ((x - self.pad) as f32 / self.scale, (y - self.pad) as f32 / self.scale)
    }

    /// Converts a client point (physical px) to screen coordinates.
    pub fn to_screen(&self, x: i32, y: i32) -> (i32, i32) {
        (self.rect.left + x - self.pad, self.rect.top + y - self.pad)
    }

    /// True if screen point `(sx, sy)` is in the transparent shadow margin outside `rect`.
    pub fn is_shadow_margin(&self, sx: i32, sy: i32) -> bool {
        sx < self.rect.left || sx >= self.rect.right || sy < self.rect.top || sy >= self.rect.bottom
    }
}

impl Drop for Flyout {
    fn drop(&mut self) {
        unsafe {
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flyout_reopens_only_after_a_real_close() {
        let k = FlyoutKind::TrayOverflow;
        assert!(should_reopen(None, &k, 1_000));
        assert!(!should_reopen(Some((&k, 900)), &k, 1_000));
        assert!(should_reopen(Some((&k, 500)), &k, 1_000));
        assert!(should_reopen(Some((&FlyoutKind::Windows("a".into()), 900)), &k, 1_000));
    }

    #[test]
    fn menu_rows_stack_inside_the_padding() {
        let rows = menu_rows(2);
        assert_eq!(rows[1], RectF { x: 6.0, y: 38.0, w: 208.0, h: 32.0 });
        assert_eq!(menu_size(2), (220.0, 76.0));
        assert_eq!(menu_hit(&rows, 20.0, 40.0), Some(1));
        assert_eq!(menu_hit(&rows, 2.0, 40.0), None);
        assert_eq!(menu_hit(&rows, 20.0, 71.0), None);
    }

    #[test]
    fn mixed_menu_layout_sizes_and_skips_headers_and_separators_on_hit() {
        let kinds = [MenuRowKind::Header, MenuRowKind::Item, MenuRowKind::Separator, MenuRowKind::Item];
        let (rows, size) = menu_layout(&kinds, MENU_TASK_W);
        assert_eq!(size, (MENU_TASK_W, 6.0 + 26.0 + 32.0 + 9.0 + 32.0 + 6.0));
        assert_eq!(rows[0], RectF { x: 6.0, y: 6.0, w: 248.0, h: 26.0 });
        assert_eq!(rows[1], RectF { x: 6.0, y: 32.0, w: 248.0, h: 32.0 });
        assert_eq!(rows[2], RectF { x: 6.0, y: 64.0, w: 248.0, h: 9.0 });
        assert_eq!(rows[3], RectF { x: 6.0, y: 73.0, w: 248.0, h: 32.0 });
        assert_eq!(menu_hit_kinds(&rows, &kinds, 20.0, 15.0), None, "header ignored");
        assert_eq!(menu_hit_kinds(&rows, &kinds, 20.0, 42.0), Some(1));
        assert_eq!(menu_hit_kinds(&rows, &kinds, 20.0, 68.0), None, "separator ignored");
        assert_eq!(menu_hit_kinds(&rows, &kinds, 20.0, 82.0), Some(3));
    }

    #[test]
    fn menu_max_height_respects_anchor_edge_and_scale() {
        let screen = RectI { left: 0, top: 0, right: 1920, bottom: 1080 };
        let bottom = RectI { left: 900, top: 1032, right: 948, bottom: 1080 };
        assert_eq!(menu_max_height(bottom, screen, 1.0, Side::Bottom), 1016.0);
        assert_eq!(menu_max_height(bottom, screen, 1.5, Side::Bottom), 672.0);
        let top = RectI { left: 900, top: 0, right: 948, bottom: 48 };
        assert_eq!(menu_max_height(top, screen, 1.0, Side::Top), 1016.0);
    }

    #[test]
    fn fit_jump_sections_drops_longest_non_tasks_first_and_tasks_last() {
        let sections = [(5, false, true), (5, false, true), (2, true, true)];
        // Full height: 12 + 3*32 + 3*(26+9) + 12*32 = 12 + 96 + 105 + 384 = 597
        assert_eq!(fit_jump_sections(&sections, 3, 600.0), vec![5, 5, 2], "fits");
        assert_eq!(fit_jump_sections(&sections, 3, 505.0), vec![4, 3, 2], "lower longest non-tasks trimmed first");
        // With 1 section (Tasks=2) + 3 fixed: 12 + 96 + 35 + 64 = 207
        assert_eq!(fit_jump_sections(&sections, 3, 210.0), vec![0, 0, 2], "tasks kept until last");
        assert_eq!(fit_jump_sections(&sections, 3, 180.0), vec![0, 0, 1], "tasks trimmed if still too tall");
        assert_eq!(fit_jump_sections(&sections, 3, 100.0), vec![0, 0, 0], "all trimmed on tiny space");

        // Headerless section omits MENU_HEADER_H (26): 12 + 3*32 + (9 + 2*32) = 181
        let headerless = [(2, false, false)];
        assert_eq!(fit_jump_sections(&headerless, 3, 181.0), vec![2], "headerless height skips header row");
        assert_eq!(fit_jump_sections(&headerless, 3, 180.0), vec![1]);
    }

    #[test]
    fn the_overflow_is_a_grid_of_five_columns() {
        let c = overflow_cells(7);
        assert_eq!(c.len(), 7);
        assert_eq!(c[0], RectF { x: 6.0, y: 6.0, w: 36.0, h: 36.0 });
        assert_eq!(c[5], RectF { x: 6.0, y: 42.0, w: 36.0, h: 36.0 });
        assert_eq!(c[6], RectF { x: 42.0, y: 42.0, w: 36.0, h: 36.0 });
        assert_eq!(overflow_size(7), (192.0, 84.0));
        assert_eq!(overflow_size(3), (120.0, 48.0));
        assert_eq!(menu_hit(&c, 50.0, 50.0), Some(6));
    }

    #[test]
    fn a_flyout_springs_out_of_the_button_that_opened_it() {
        let r = |left, top, right, bottom| RectI { left, top, right, bottom };
        // Left dock: the popup is to the right of the button, so it grows
        // from its left side, level with the button.
        assert_eq!(pop_origin(r(100, 300, 320, 420), r(0, 380, 60, 425)), (0.0, 102.5));
        // Bottom dock: the popup is above, so it grows from its bottom edge.
        assert_eq!(pop_origin(r(400, 880, 620, 1000), r(500, 1020, 545, 1080)), (122.5, 120.0));
    }

    #[test]
    fn window_rows_stack_and_tell_open_from_close() {
        let rows = row_rects(3, 280.0);
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[1], RectF { x: 6.0, y: 42.0, w: 268.0, h: 36.0 });
        assert_eq!(list_height(3), 120.0);
        assert_eq!(row_hit(&rows, 20.0, 50.0), Some(RowHit::Open(1)));
        assert_eq!(row_hit(&rows, 260.0, 10.0), Some(RowHit::Close(0)));
        assert_eq!(row_hit(&rows, 2.0, 2.0), None);
        assert_eq!(row_hit(&rows, 20.0, 119.0), None);
        assert_eq!(hit_rect(&rows, RowHit::Close(0)), Some(RectF { x: 242.0, y: 6.0, w: 32.0, h: 36.0 }));
    }
}
