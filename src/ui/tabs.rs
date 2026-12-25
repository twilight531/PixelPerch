//! The row of panel tabs at the top of the expanded island.

use crate::i18n::tr;
use crate::layout::RectF;
use crate::panels::PanelId;
use crate::ui::hit::{Action, HitRegion};
use crate::config::Rgba;
use std::collections::HashMap;
use std::time::Duration;

use windows::Foundation::Numerics::{Vector2, Vector3};
use windows::UI::Composition::{
    CompositionBorderMode, CompositionDrawingSurface, CompositionObject, CompositionStretch, Compositor, ContainerVisual, SpriteVisual, Visual,
};
use windows::core::Interface;

use crate::config::Theme;
use crate::render::device::RenderDevice;
use crate::taskbar::motion::{Spring, fade, glide, go, scale as mscale};
use crate::ui::painter::{Align, Painter, TextCache, TextStyle, draw_on};

pub const TAB_ROW_HEIGHT: f32 = 40.0;
const TAB_SIZE: f32 = 32.0;
/// The room between a tab's content and the island's sides and bottom.
const PANEL_INSET: f32 = 16.0;
const TAB_GAP: f32 = 4.0;
/// The corners of the light around a tab's icon.
const TAB_LIGHT_R: f32 = 9.0;

/// Kept free on both sides of the tabs: an arrow to update with fits there.
const SIDE: f32 = 44.0;

const UPDATE_W: f32 = 64.0;
const ARROW_W: f32 = 24.0;
const INK: Rgba = Rgba(0x10, 0x10, 0x12, 0xFF);

/// Where `tabs` tabs go: the first one's left edge, and how far it is from
/// one to the next. Many move closer together.
fn row(full: RectF, tabs: usize) -> (f32, f32) {
    let n = tabs.max(1) as f32;
    let step = ((full.w - 2.0 * SIDE) / n).min(TAB_SIZE + TAB_GAP);
    (full.x + (full.w - n * step) / 2.0, step)
}

/// The update button's place right of `tabs` tabs: a word, or only an arrow
/// where there is little room.
fn update_place(full: RectF, tabs: usize, word_w: f32) -> RectF {
    let free = row(full, tabs).0 - full.x - 14.0;
    let wide = word_w.max(UPDATE_W);
    let w = if free >= wide + 4.0 { wide } else { ARROW_W };
    RectF { x: full.x + full.w - 14.0 - w, y: full.y + 11.0, w, h: 24.0 }
}

/// A new version can be put in place.
pub fn draw_update(p: &mut Painter, full: RectF, tabs: usize, hits: &mut Vec<HitRegion>) {
    let st = TextStyle { size: 11.5, weight: 700, color: INK, align: Align::Center, ..TextStyle::default() };
    let word = tr("Update");
    let r = update_place(full, tabs, p.text_width(word, &st).ceil() + 20.0);
    let accent = p.theme.accent;
    p.round_rect(r, r.h / 2.0, accent);
    if r.w < UPDATE_W {
        p.icon('\u{E896}', r, 11.0, INK);
    } else {
        p.text(word, r, &st);
    }
    hits.push(HitRegion { rect: r, action: Action::Update, drag: false });
}

const SLIDE_MS: u64 = 180;

/// Position in tab slots, so the marker follows the row at any width.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Marker {
    slot: f32,
    stretch: f32,
}

impl Marker {
    fn resting(index: usize) -> Self {
        Self { slot: index as f32, stretch: 0.0 }
    }
}

#[derive(Default)]
pub struct TabSlide {
    slide: Option<(Marker, usize, u64)>,
}

impl TabSlide {
    pub fn start(&mut self, old: usize, new: usize, now: u64) {
        // A second wheel step can arrive before the first one finishes.
        let from = self.frame(now).unwrap_or_else(|| Marker::resting(old));
        self.slide = Some((from, new, now));
    }

    pub fn frame(&mut self, now: u64) -> Option<Marker> {
        let (from, to, start) = self.slide?;
        let elapsed = now.saturating_sub(start);
        if elapsed >= SLIDE_MS {
            self.slide = None;
            return None;
        }
        let t = elapsed as f32 / SLIDE_MS as f32;
        let ease = t * t * (3.0 - 2.0 * t);
        let slot = from.slot + (to as f32 - from.slot) * ease;
        let stretch = (4.0 * t * (1.0 - t)).max(from.stretch * (1.0 - ease));
        Some(Marker { slot, stretch })
    }

    pub fn running(&self) -> bool {
        self.slide.is_some()
    }
}

/// Draws tab icons centred in the top row (the active one bright with a dot
/// under it) and returns the remaining area.
/// Where the active tab's resting indicator dot sits (DIPs, relative to content).
pub fn dot_rect(full: RectF, tabs: usize, index: usize) -> RectF {
    let (left, step) = row(full, tabs);
    let y = full.y + (TAB_ROW_HEIGHT - TAB_SIZE) / 2.0 + 4.0;
    let center = left + (index as f32 + 0.5) * step;
    RectF { x: center - 2.0, y: y + TAB_SIZE - 6.0, w: 4.0, h: 4.0 }
}

/// Computes tab icon slots & hit regions without painting icons onto `content`
/// (the GPU compositor `IslandTabs` layer renders and animates them independently).
pub fn layout_tabs(full: RectF, order: &[PanelId], hits: &mut Vec<HitRegion>) -> (Vec<(PanelId, RectF)>, RectF) {
    let (mut x, step) = row(full, order.len());
    let y = full.y + (TAB_ROW_HEIGHT - TAB_SIZE) / 2.0 + 4.0;
    let mut slots = Vec::with_capacity(order.len());
    for &id in order {
        let r = RectF { x, y, w: step, h: TAB_SIZE };
        let icon = RectF { h: TAB_SIZE - 6.0, ..r };
        slots.push((id, icon));
        hits.push(HitRegion { rect: r, action: Action::SelectTab(id), drag: false });
        x += step;
    }
    let area = RectF {
        x: full.x + PANEL_INSET,
        y: full.y + TAB_ROW_HEIGHT + 6.0,
        w: full.w - 2.0 * PANEL_INSET,
        h: full.h - TAB_ROW_HEIGHT - 6.0 - PANEL_INSET,
    };
    (slots, area)
}

const TAB_HOVER_SCALE: f32 = 1.18;
const TAB_HOVER_LIFT_DIP: f32 = 1.5;
const TAB_PRESS_SCALE: f32 = 0.86;
const TAB_INACTIVE_OPACITY: f32 = 0.58;

struct TabSprite {
    holder: ContainerVisual,
    inner: SpriteVisual,
    surface: CompositionDrawingSurface,
    rect_px: RectF,
    color: Rgba,
    scale_bits: u32,
}

/// GPU-composited top tab icon row for the expanded Dynamic Island.
/// Stays stationary during horizontal panel-body slides, glides smoothly on
/// drag-reorder, lifts/scales cleanly on hover (no gray backdrop box), and
/// squashes/bounces on click.
pub struct IslandTabs {
    c: Compositor,
    layer: ContainerVisual,
    items: HashMap<PanelId, TabSprite>,
    hovered: Option<PanelId>,
    pressed: Option<PanelId>,
    active: Option<PanelId>,
    visible: bool,
    first_sync: bool,
}

impl IslandTabs {
    pub fn new(c: &Compositor, layer: &ContainerVisual) -> Self {
        let _ = layer.SetIsVisible(false);
        Self {
            c: c.clone(),
            layer: layer.clone(),
            items: HashMap::new(),
            hovered: None,
            pressed: None,
            active: None,
            visible: false,
            first_sync: true,
        }
    }

    pub fn set_visible(&mut self, on: bool) {
        if self.visible != on {
            self.visible = on;
            let _ = self.layer.SetIsVisible(on);
        }
        if !on {
            self.hovered = None;
            self.pressed = None;
        }
    }

    pub fn sync(
        &mut self,
        dev: &RenderDevice,
        text: &TextCache,
        theme: &Theme,
        scale_dpi: f32,
        active: PanelId,
        slots: &[(PanelId, RectF)],
        animate: bool,
    ) {
        self.active = Some(active);
        let first = self.first_sync;
        let Ok(kids) = self.layer.Children() else { return };
        let mut old = std::mem::take(&mut self.items);
        let follow = animate.then_some(Spring::new(22.0, 0.82));
        let scale_bits = scale_dpi.to_bits();

        for &(id, slot_dip) in slots {
            let r_px = RectF {
                x: slot_dip.x * scale_dpi,
                y: slot_dip.y * scale_dpi,
                w: slot_dip.w * scale_dpi,
                h: slot_dip.h * scale_dpi,
            };
            let existing = old.remove(&id);
            let fresh = existing.is_none();
            let mut sp = match existing {
                Some(sp) => sp,
                None => {
                    let Ok(holder) = self.c.CreateContainerVisual() else { continue };
                    let Ok(inner) = self.c.CreateSpriteVisual() else { continue };
                    let _ = inner.SetBorderMode(CompositionBorderMode::Soft);
                    let _ = holder.Children().and_then(|k| k.InsertAtTop(&inner));
                    let _ = kids.InsertAtTop(&holder);
                    let Ok(surf) = dev.create_surface((r_px.w * 2.0).ceil().max(1.0), (r_px.h * 2.0).ceil().max(1.0)) else { continue };
                    if let Ok(brush) = self.c.CreateSurfaceBrushWithSurface(&surf) {
                        let _ = brush.SetStretch(CompositionStretch::Fill);
                        let _ = inner.SetBrush(&brush);
                    }
                    TabSprite { holder, inner, surface: surf, rect_px: RectF::default(), color: Rgba(0, 0, 0, 0), scale_bits: 0 }
                }
            };

            let size_changed = (sp.rect_px.w - r_px.w).abs() > 0.5 || (sp.rect_px.h - r_px.h).abs() > 0.5;
            if fresh || size_changed || sp.color != theme.text || sp.scale_bits != scale_bits {
                if fresh || size_changed {
                    if let Ok(surf) = dev.create_surface((r_px.w * 2.0).ceil().max(1.0), (r_px.h * 2.0).ceil().max(1.0))
                        && let Ok(brush) = self.c.CreateSurfaceBrushWithSurface(&surf)
                    {
                        let _ = brush.SetStretch(CompositionStretch::Fill);
                        let _ = sp.inner.SetBrush(&brush);
                        sp.surface = surf;
                    }
                    let _ = sp.holder.SetSize(Vector2 { x: r_px.w, y: r_px.h });
                    let _ = sp.inner.SetSize(Vector2 { x: r_px.w, y: r_px.h });
                    let cp = Vector3 { x: r_px.w / 2.0, y: r_px.h / 2.0, z: 0.0 };
                    let _ = sp.holder.SetCenterPoint(cp);
                    let _ = sp.inner.SetCenterPoint(cp);
                }
                let col = theme.text;
                let local = RectF { x: 0.0, y: 0.0, w: slot_dip.w, h: slot_dip.h };
                let _ = draw_on(&sp.surface, &dev.dwrite, text, theme, scale_dpi * 2.0, |p| {
                    p.icon(id.glyph(), local, 15.0, col);
                });
                sp.color = col;
                sp.scale_bits = scale_bits;
            }

            let moved = (sp.rect_px.x - r_px.x).abs() > 0.25 || (sp.rect_px.y - r_px.y).abs() > 0.25;
            if fresh || moved {
                if let Ok(hv) = sp.holder.cast::<Visual>() {
                    let sp_glide = if fresh || first { None } else { follow };
                    let _ = glide(&hv, r_px.x, r_px.y, sp_glide);
                }
                sp.rect_px = r_px;
            }

            let bright = id == active || self.hovered == Some(id);
            let target_op = if bright { 1.0 } else { TAB_INACTIVE_OPACITY };
            if let Ok(iv) = sp.inner.cast::<Visual>() {
                let dur = if fresh || !animate { Duration::from_millis(1) } else { Duration::from_millis(110) };
                let _ = fade(&iv, None, target_op, dur, Duration::ZERO);
            }

            self.items.insert(id, sp);
        }

        for (_, sp) in old {
            let _ = kids.Remove(&sp.holder);
        }
        self.first_sync = false;
    }

    pub fn set_hover(&mut self, id: Option<PanelId>, scale_dpi: f32, animate: bool) {
        if self.hovered == id {
            return;
        }
        let prev = std::mem::replace(&mut self.hovered, id);
        let up_sp = animate.then_some(Spring::new(28.0, 0.82));
        let dn_sp = animate.then_some(Spring::new(22.0, 0.84));
        if let Some(old) = prev
            && let Some(sp) = self.items.get(&old)
        {
            if let Ok(hv) = sp.holder.cast::<Visual>() {
                let _ = mscale(&hv, None, 1.0, dn_sp, Duration::ZERO);
            }
            if let Ok(obj) = sp.inner.cast::<CompositionObject>() {
                let _ = go(&obj, "Offset.Y", None, 0.0, dn_sp, Duration::ZERO);
            }
            if let Ok(iv) = sp.inner.cast::<Visual>() {
                let op = if self.active == Some(old) { 1.0 } else { TAB_INACTIVE_OPACITY };
                let _ = fade(&iv, None, op, Duration::from_millis(if animate { 110 } else { 1 }), Duration::ZERO);
            }
        }
        if let Some(new_id) = id
            && let Some(sp) = self.items.get(&new_id)
        {
            if let Ok(hv) = sp.holder.cast::<Visual>() {
                let _ = mscale(&hv, None, TAB_HOVER_SCALE, up_sp, Duration::ZERO);
            }
            if let Ok(obj) = sp.inner.cast::<CompositionObject>() {
                let _ = go(&obj, "Offset.Y", None, -TAB_HOVER_LIFT_DIP * scale_dpi, up_sp, Duration::ZERO);
            }
            if let Ok(iv) = sp.inner.cast::<Visual>() {
                let _ = fade(&iv, None, 1.0, Duration::from_millis(if animate { 80 } else { 1 }), Duration::ZERO);
            }
        }
    }

    pub fn set_pressed(&mut self, id: Option<PanelId>, animate: bool) {
        if self.pressed == id {
            return;
        }
        let prev = self.pressed.take();
        if let Some(old) = prev
            && let Some(sp) = self.items.get(&old)
            && let Ok(iv) = sp.inner.cast::<Visual>()
        {
            let _ = mscale(&iv, None, 1.0, animate.then_some(Spring::new(25.0, 0.45)), Duration::ZERO);
        }
        if let Some(new_id) = id {
            self.pressed = Some(new_id);
            if let Some(sp) = self.items.get(&new_id)
                && let Ok(iv) = sp.inner.cast::<Visual>()
            {
                let _ = mscale(&iv, None, TAB_PRESS_SCALE, animate.then_some(Spring::new(32.0, 1.0)), Duration::ZERO);
            }
        }
    }
}

pub fn draw_tabs(p: &mut Painter, full: RectF, order: &[PanelId], active: PanelId, marker: Option<Marker>, draw_dot: bool, hits: &mut Vec<HitRegion>) -> RectF {
    let (mut x, step) = row(full, order.len());
    let y = full.y + (TAB_ROW_HEIGHT - TAB_SIZE) / 2.0 + 4.0;
    let theme = p.theme.clone();
    let left = x;
    for (index, &id) in order.iter().enumerate() {
        let r = RectF { x, y, w: step, h: TAB_SIZE };
        let selected = id == active;
        let color = if selected { theme.text } else { theme.subtext };
        // The dot's room is below the icon, so the icon's middle is not the cell's.
        let icon = RectF { h: TAB_SIZE - 6.0, ..r };
        p.icon(id.glyph(), icon, 15.0, color);
        p.light_as(RectF { x: icon.x + 1.0, w: icon.w - 2.0, ..icon }, TAB_LIGHT_R);
        if selected && draw_dot {
            let dot = marker.unwrap_or_else(|| Marker::resting(index));
            let center = left + (dot.slot + 0.5) * step;
            let w = 4.0 + 10.0 * dot.stretch;
            let rect = RectF { x: center - w / 2.0, y: r.y + TAB_SIZE - 6.0, w, h: 4.0 };
            p.round_rect(rect, 1.0 + dot.stretch, theme.text);
        }
        hits.push(HitRegion { rect: r, action: Action::SelectTab(id), drag: false });
        x += step;
    }
    // The same room at the sides and below (#22).
    RectF { x: full.x + PANEL_INSET, y: full.y + TAB_ROW_HEIGHT + 6.0, w: full.w - 2.0 * PANEL_INSET, h: full.h - TAB_ROW_HEIGHT - 6.0 - PANEL_INSET }
}

/// One wheel notch (Windows' WHEEL_DELTA).
const NOTCH: i32 = 120;

/// Turns wheel and touchpad steps into tab moves: one tab per notch, so a
/// swipe goes as far as the fingers do.
#[derive(Default)]
pub struct TabWheel {
    acc: i32,
}

impl TabWheel {
    /// Adds `delta` (positive: towards the next tab); returns how many tabs
    /// to move.
    pub fn turn(&mut self, delta: i32) -> i32 {
        // Turning back drops what was left of the other way.
        if delta.signum() == -self.acc.signum() {
            self.acc = 0;
        }
        self.acc += delta;
        let steps = self.acc / NOTCH;
        self.acc -= steps * NOTCH;
        steps
    }
}

/// The tab `step` away from `active` among `count`, stopping at the ends.
pub fn step_tab(active: usize, count: usize, step: i32) -> usize {
    (active as i64 + step as i64).clamp(0, count.saturating_sub(1) as i64) as usize
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_marker_stretches_then_returns_to_rest() {
        let mut slide = TabSlide::default();
        slide.start(1, 5, 100);
        assert_eq!(slide.frame(100), Some(Marker::resting(1)));
        assert_eq!(slide.frame(100 + SLIDE_MS / 2), Some(Marker { slot: 3.0, stretch: 1.0 }));
        assert_eq!(slide.frame(100 + SLIDE_MS), None);
        assert!(!slide.running());
    }

    #[test]
    fn a_quick_reversal_starts_where_the_marker_is() {
        let mut slide = TabSlide::default();
        slide.start(0, 4, 0);
        let now = SLIDE_MS / 2;
        let before = slide.frame(now);
        slide.start(4, 0, now);
        assert_eq!(slide.frame(now), before);
        assert_eq!(slide.frame(now + SLIDE_MS / 2).unwrap().slot, 1.0);
    }

    #[test]
    fn the_update_button_stays_clear_of_the_tabs() {
        let full = |w| RectF { x: 0.0, y: 0.0, w, h: 260.0 };
        for (w, n) in [(560.0, 14), (520.0, 14), (800.0, 14), (520.0, 6), (520.0, 1)] {
            let (x, step) = row(full(w), n);
            let r = update_place(full(w), n, UPDATE_W);
            assert!(r.x >= x + n as f32 * step && r.x + r.w <= w, "{w} {n}");
        }
        assert_eq!(update_place(full(560.0), 6, UPDATE_W).w, UPDATE_W);
    }

    #[test]
    fn many_tabs_move_together_and_few_dont_spread() {
        let full = RectF { x: 10.0, y: 0.0, w: 520.0, h: 260.0 };
        let (x, step) = row(full, 14);
        assert!(step > 28.0 && step < TAB_SIZE && x >= 10.0 + SIDE);
        assert_eq!(row(full, 4).1, TAB_SIZE + TAB_GAP);
    }

    #[test]
    fn one_wheel_notch_moves_one_tab_and_stops_at_the_ends() {
        let mut w = TabWheel::default();
        assert_eq!(w.turn(120), 1);
        assert_eq!(step_tab(0, 5, 1), 1);
        assert_eq!(step_tab(4, 5, 1), 4);
        assert_eq!(step_tab(0, 5, -1), 0);
        assert_eq!(step_tab(3, 5, -1), 2);
    }

    #[test]
    fn a_touchpad_swipe_moves_as_far_as_the_fingers_go() {
        let mut w = TabWheel::default();
        // 750 in small steps: six tabs, as six wheel notches would.
        let moved: i32 = (0..30).map(|_| w.turn(-25)).sum();
        assert_eq!(moved, -6);
        // Turning back starts afresh, without the rest of the last swipe.
        let back: i32 = (0..10).map(|_| w.turn(25)).sum();
        assert_eq!(back, 2);
    }

    #[test]
    fn a_fast_wheel_spin_moves_one_tab_per_notch() {
        let mut w = TabWheel::default();
        let moved: i32 = (0..5).map(|_| w.turn(120)).sum();
        assert_eq!(moved, 5);
        // Windows may join a fast spin's notches into one message.
        assert_eq!(w.turn(360), 3);
        assert_eq!(w.turn(-120), -1);
        // A wheel notch right after a touchpad swipe still counts.
        let mut w = TabWheel::default();
        let _: i32 = (0..8).map(|_| w.turn(25)).sum();
        assert_eq!(w.turn(120), 1);
    }

    #[test]
    fn a_small_nudge_moves_no_tab() {
        let mut w = TabWheel::default();
        assert_eq!(w.turn(40) + w.turn(40), 0);
    }
}
