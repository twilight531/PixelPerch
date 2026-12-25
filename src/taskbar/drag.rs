//! Dragging app buttons, and tray icons, along the dock to put them in
//! another order. The others make way as the pointer passes them. Pinned
//! apps and tray icons keep their new order for good; the rest, until they
//! close.

use std::sync::Once;

use windows::Foundation::Numerics::Vector2;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Direct2D::ID2D1Bitmap1;
use windows::Win32::Graphics::Dwm::{DWMWA_USE_HOSTBACKDROPBRUSH, DwmSetWindowAttribute};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetCursorPos, GetSystemMetrics, HTTRANSPARENT, HWND_TOPMOST, RegisterClassExW, SM_CXDRAG,
    SWP_NOACTIVATE, SWP_NOSIZE, SWP_SHOWWINDOW, SetWindowPos, WM_NCHITTEST, WNDCLASSEXW, WS_EX_NOACTIVATE, WS_EX_NOREDIRECTIONBITMAP,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};
use windows::core::{BOOL, PCWSTR, Result, w};

use super::Host;
use super::bar::{BarHit, centred};
use super::tray::order_key;
use crate::config::Theme;
use crate::layout::{RectF, RectI};
use crate::render::device::RenderDevice;
use crate::render::island::IslandVisual;
use crate::ui::painter::{TextCache, draw_on};

const GHOST_CLASS: PCWSTR = w!("PixelPerchDragGhost");
const GHOST_SIZE_DIP: f32 = 34.0;
const GHOST_ICON_DIP: f32 = 20.0;
const GHOST_RADIUS_DIP: f32 = 10.0;

fn register_ghost_class() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| unsafe {
        let Ok(instance) = GetModuleHandleW(None) else { return };
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(ghost_wndproc),
            hInstance: instance.into(),
            lpszClassName: GHOST_CLASS,
            ..Default::default()
        };
        RegisterClassExW(&wc);
    });
}

unsafe extern "system" fn ghost_wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if msg == WM_NCHITTEST {
        return LRESULT(HTTRANSPARENT as isize);
    }
    unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
}

/// Click-through floating glass pill showing the dragged tray icon under the cursor.
pub(super) struct DragGhost {
    hwnd: HWND,
    _visual: IslandVisual,
    w: i32,
    h: i32,
}

impl DragGhost {
    fn open(dev: &RenderDevice, cache: &TextCache, theme: &Theme, bmp: &ID2D1Bitmap1, scale: f32, cx: i32, cy: i32) -> Result<Self> {
        register_ghost_class();
        let side = (GHOST_SIZE_DIP * scale).round().max(16.0) as i32;
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_TRANSPARENT | WS_EX_NOREDIRECTIONBITMAP,
                GHOST_CLASS,
                w!("PixelPerch drag ghost"),
                WS_POPUP,
                cx - side / 2,
                cy - side / 2,
                side,
                side,
                None,
                None,
                Some(GetModuleHandleW(None)?.into()),
                None,
            )?
        };
        let built = (|| {
            let on = BOOL(1);
            unsafe {
                let _ = DwmSetWindowAttribute(hwnd, DWMWA_USE_HOSTBACKDROPBRUSH, (&on as *const BOOL).cast(), size_of::<BOOL>() as u32);
            }
            let mut visual = IslandVisual::new(dev, hwnd)?;
            visual.set_theme(theme)?;
            visual.resize_content(dev, side as f32, side as f32)?;
            let sz = Vector2 { x: side as f32, y: side as f32 };
            visual.set_shape(sz, Vector2 { x: 0.0, y: 0.0 }, (GHOST_RADIUS_DIP * scale).round(), None, 0.0, false)?;
            let cell = RectF { x: 0.0, y: 0.0, w: GHOST_SIZE_DIP, h: GHOST_SIZE_DIP };
            let icon_rect = centred(cell, GHOST_ICON_DIP);
            draw_on(visual.content_surface(), &dev.dwrite, cache, theme, scale, |p| {
                p.scaled_image_alpha(bmp, icon_rect, 0.92);
            })?;
            Ok(visual)
        })();
        match built {
            Ok(visual) => {
                unsafe {
                    let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), cx - side / 2, cy - side / 2, side, side, SWP_NOACTIVATE | SWP_SHOWWINDOW);
                }
                Ok(Self { hwnd, _visual: visual, w: side, h: side })
            }
            Err(e) => {
                unsafe {
                    let _ = DestroyWindow(hwnd);
                }
                Err(e)
            }
        }
    }

    fn move_to(&self, cx: i32, cy: i32) {
        unsafe {
            let _ = SetWindowPos(self.hwnd, Some(HWND_TOPMOST), cx - self.w / 2, cy - self.h / 2, 0, 0, SWP_NOSIZE | SWP_NOACTIVATE);
        }
    }
}

impl Drop for DragGhost {
    fn drop(&mut self) {
        unsafe {
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

fn cursor_pos() -> (i32, i32) {
    let mut p = POINT::default();
    unsafe {
        let _ = GetCursorPos(&mut p);
    }
    (p.x, p.y)
}

fn rect_contains_pad(r: RectI, x: i32, y: i32, pad: i32) -> bool {
    x >= r.left - pad && x <= r.right + pad && y >= r.top - pad && y <= r.bottom + pad
}

/// A button held down, and dragged once the pointer has moved enough.
pub(super) struct Press {
    /// The dock (index), the app's group key, and where it was pressed (px).
    bar: usize,
    key: String,
    at: (i32, i32),
    dragging: bool,
    /// A tray icon, `key` its order key.
    tray: bool,
}

/// The button a pointer at `pos` (along the dock) is on, the ends reaching
/// to infinity.
pub fn slot_at(cells: &[RectF], pos: f32, vertical: bool) -> Option<usize> {
    let end = |r: &RectF| if vertical { r.y + r.h } else { r.x + r.w };
    let last = cells.len().checked_sub(1)?;
    Some(cells.iter().position(|r| pos < end(r)).unwrap_or(last))
}

/// The tray order after icon `from` is dragged to `to`, on the dock or (`in_more`)
/// in the "^" flyout: the dock's icons, then the flyout's, then those of apps
/// not running now, as `before` had them.
pub fn tray_order_after(dock: &[String], more: &[String], before: &[String], in_more: bool, from: usize, to: usize) -> Vec<String> {
    let (dock, more) = if in_more { (dock.to_vec(), moved(more, from, to)) } else { (moved(dock, from, to), more.to_vec()) };
    let mut all = [dock, more].concat();
    let away: Vec<String> = before.iter().filter(|k| !all.contains(k)).cloned().collect();
    all.extend(away);
    all
}

/// A press on an icon in the "^" flyout: which, where (px), and whether it
/// is being dragged.
#[derive(Clone, Copy)]
pub(super) struct FlyoutPress {
    icon: usize,
    at: (i32, i32),
    dragging: bool,
}

/// `list` with the item at `from` moved to `to`.
pub fn moved<T: Clone>(list: &[T], from: usize, to: usize) -> Vec<T> {
    let mut v = list.to_vec();
    if from < v.len() && to < v.len() {
        let item = v.remove(from);
        v.insert(to, item);
    }
    v
}

impl Host {
    /// The button went down on the "^" flyout's icon `icon`, at `at` (px).
    pub(super) fn flyout_press(&mut self, icon: Option<usize>, at: (i32, i32)) {
        self.flyout_press = icon.map(|icon| FlyoutPress { icon, at, dragging: false });
    }

    /// The pointer moved in the "^" flyout with the button down, over icon
    /// `over`; whether a drag is on.
    pub(super) fn flyout_drag(&mut self, hwnd: windows::Win32::Foundation::HWND, at: (i32, i32), over: Option<usize>) -> bool {
        let far = unsafe { GetSystemMetrics(SM_CXDRAG) }.max(4) * 2;
        let Some(mut p) = self.flyout_press else { return false };
        if !p.dragging {
            if (at.0 - p.at.0).abs().max((at.1 - p.at.1).abs()) < far {
                return false;
            }
            p.dragging = true;
            unsafe {
                SetCapture(hwnd);
            }
            self.tip.hide();
            let bar_idx = self.flyout.as_ref().map(|f| f.bar).unwrap_or(0);
            let scale = self.bars.get(bar_idx).map_or(1.0, |b| b.monitor.scale);
            if let Some(icon) = self.tray_view.more.get(p.icon).cloned()
                && let Some(bmp) = self.tray_bitmap(&icon, scale)
            {
                let (cx, cy) = cursor_pos();
                let t = self.bar_theme(bar_idx);
                self.drag_ghost = DragGhost::open(&self.dev, &self.text, &t, &bmp, scale, cx, cy).ok();
            }
        }
        if let Some(g) = &self.drag_ghost {
            let (cx, cy) = cursor_pos();
            g.move_to(cx, cy);
        }
        if let Some(to) = over.filter(|to| *to != p.icon) {
            self.move_tray_icon(true, p.icon, to);
            p.icon = to;
        }
        self.flyout_press = Some(p);
        true
    }

    /// The button came up in the "^" flyout; whether it ends a drag (and so
    /// isn't a click). When `commit` is true and the pointer was dropped onto
    /// the dock, promotes the icon from `^` onto the dock.
    pub(super) fn flyout_release(&mut self, commit: bool) -> bool {
        self.drag_ghost = None;
        let Some(p) = self.flyout_press.take().filter(|p| p.dragging) else { return false };
        unsafe {
            let _ = ReleaseCapture();
        }
        if commit {
            let (cx, cy) = cursor_pos();
            let in_flyout = self.flyout.as_ref().is_some_and(|f| rect_contains_pad(f.flyout.rect, cx, cy, 0));
            let over_bar = self.bars.iter().any(|b| rect_contains_pad(b.rect, cx, cy, 20));
            if !in_flyout && over_bar
                && let Some(icon) = self.tray_view.more.get(p.icon).cloned()
            {
                self.set_tray_promoted(&icon, true);
            }
        }
        self.save_tray_order();
        true
    }

    pub(super) fn save_tray_order(&self) {
        self.save("tray_order", &crate::settings::edit::toml_array(&self.cfg.tray_order));
    }

    pub(super) fn on_press(&mut self, i: usize, x: i32, y: i32) {
        self.press = match self.bars[i].hit(x, y) {
            Some(BarHit::Task(g)) => self.bar_groups(i).get(g).map(|g| Press { bar: i, key: g.key.clone(), at: (x, y), dragging: false, tray: false }),
            Some(BarHit::Tray(k)) => self.tray_view.shown.get(k).map(|ic| Press { bar: i, key: order_key(ic), at: (x, y), dragging: false, tray: true }),
            _ => None,
        };
    }

    /// The pointer moved with the button down; whether a drag is on.
    pub(super) fn on_drag(&mut self, i: usize, x: i32, y: i32) -> bool {
        let far = unsafe { GetSystemMetrics(SM_CXDRAG) }.max(4) * 2;
        let Some(p) = self.press.as_mut().filter(|p| p.bar == i) else { return false };
        if !p.dragging {
            if (x - p.at.0).abs().max((y - p.at.1).abs()) < far {
                return false;
            }
            p.dragging = true;
            let is_tray = p.tray;
            let key = p.key.clone();
            let hwnd = self.bars[i].hwnd;
            unsafe {
                SetCapture(hwnd);
            }
            self.tip.hide();
            self.close_peek();
            if is_tray {
                let scale = self.bars[i].monitor.scale;
                if let Some(icon) = self.tray_view.shown.iter().find(|ic| order_key(ic) == key).cloned()
                    && let Some(bmp) = self.tray_bitmap(&icon, scale)
                {
                    let (cx, cy) = cursor_pos();
                    let t = self.bar_theme(i);
                    self.drag_ghost = DragGhost::open(&self.dev, &self.text, &t, &bmp, scale, cx, cy).ok();
                }
            }
        }
        if let Some(g) = &self.drag_ghost {
            let (cx, cy) = cursor_pos();
            g.move_to(cx, cy);
        }
        self.drag_to(i, x, y);
        true
    }

    fn drag_to(&mut self, i: usize, x: i32, y: i32) {
        let Some((key, tray)) = self.press.as_ref().map(|p| (p.key.clone(), p.tray)) else { return };
        let vertical = self.side.is_vertical();
        let pos = if vertical { y } else { x } as f32 / self.bars[i].monitor.scale;
        if tray {
            return self.drag_tray_to(i, &key, pos, vertical);
        }
        let groups = self.bar_groups(i);
        let Some(to) = slot_at(&self.bars[i].parts.tasks, pos, vertical) else { return };
        let Some(from) = groups.iter().position(|g| g.key == key) else { return };
        let Some(target) = groups.get(to).filter(|_| to != from).cloned() else { return };
        match (groups[from].pin, target.pin) {
            (Some(a), Some(b)) => {
                let list = self.cfg.pinned.clone().unwrap_or_default();
                self.cfg.pinned = Some(moved(&list, a, b));
                // Pins without an app of their own are told apart by place.
                if groups.iter().any(|g| g.key.starts_with("pin:")) {
                    self.icons.clear();
                }
                // The same pins in another order: nothing to read again, which
                // could hold up the drag at every step (#183).
                self.tasks.move_pin(a, b);
            }
            (None, None) => self.tasks.move_group(&key, &target.key),
            // Pinned apps stay in front of the rest.
            _ => return,
        }
        self.redraw_all();
        self.set_hover(i, Some(BarHit::Task(to)));
    }

    fn drag_tray_to(&mut self, i: usize, key: &str, pos: f32, vertical: bool) {
        let Some(to) = slot_at(&self.bars[i].parts.tray, pos, vertical) else { return };
        let Some(from) = self.tray_view.shown.iter().position(|ic| order_key(ic) == key) else { return };
        if from == to {
            return;
        }
        self.move_tray_icon(false, from, to);
        self.redraw_tray_bars();
        self.set_hover(i, Some(BarHit::Tray(to)));
    }

    /// The button came up, or the drag was broken off. Whether it ends a
    /// drag (and so isn't a click). When `commit` is true and a tray icon is
    /// dropped onto `^`, the overflow flyout, or away from the dock, demotes it
    /// back into `^`.
    pub(super) fn end_press(&mut self, commit: bool) -> bool {
        self.drag_ghost = None;
        let Some(p) = self.press.take().filter(|p| p.dragging) else { return false };
        unsafe {
            let _ = ReleaseCapture();
        }
        if p.tray {
            if commit {
                let (cx, cy) = cursor_pos();
                let over_chevron = self.bars.get(p.bar).and_then(|b| b.part_on_screen(BarHit::Chevron)).is_some_and(|r| rect_contains_pad(r, cx, cy, 8));
                let over_overflow = self.flyout.as_ref().filter(|f| f.is_overflow()).is_some_and(|f| rect_contains_pad(f.flyout.rect, cx, cy, 8));
                let off_bar = self.bars.get(p.bar).is_some_and(|b| !rect_contains_pad(b.rect, cx, cy, 24));
                if (over_chevron || over_overflow || off_bar)
                    && let Some(icon) = self.tray_view.shown.iter().find(|ic| order_key(ic) == p.key).cloned()
                {
                    self.set_tray_promoted(&icon, false);
                }
            }
            self.save_tray_order();
            return true;
        }
        if self.tasks.groups().iter().any(|g| g.key == p.key && g.pin.is_some())
            && let Some(list) = self.cfg.pinned.clone()
        {
            self.save("pinned", &crate::settings::edit::toml_array(&list));
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_pointer_is_always_over_some_button() {
        let cells: Vec<RectF> = (0..3).map(|i| RectF { x: 0.0, y: 50.0 + 36.0 * i as f32, w: 36.0, h: 36.0 }).collect();
        assert_eq!(slot_at(&cells, 0.0, true), Some(0));
        assert_eq!(slot_at(&cells, 100.0, true), Some(1));
        assert_eq!(slot_at(&cells, 900.0, true), Some(2));
        assert_eq!(slot_at(&[], 10.0, true), None);
    }

    #[test]
    fn a_tray_drag_keeps_the_order_of_the_other_place_and_of_apps_not_running() {
        let v = |s: &[&str]| s.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        let (dock, more, before) = (v(&["a", "b"]), v(&["c", "d", "e"]), v(&["gone", "a", "b", "c", "d", "e"]));
        // In the "^" flyout: e goes first there.
        assert_eq!(tray_order_after(&dock, &more, &before, true, 2, 0), v(&["a", "b", "e", "c", "d", "gone"]));
        // On the dock.
        assert_eq!(tray_order_after(&dock, &more, &before, false, 0, 1), v(&["b", "a", "c", "d", "e", "gone"]));
    }

    #[test]
    fn the_others_make_way() {
        assert_eq!(moved(&["a", "b", "c", "d"], 0, 2), ["b", "c", "a", "d"]);
        assert_eq!(moved(&["a", "b", "c", "d"], 3, 1), ["a", "d", "b", "c"]);
        assert_eq!(moved(&["a"], 0, 4), ["a"]);
    }
}
