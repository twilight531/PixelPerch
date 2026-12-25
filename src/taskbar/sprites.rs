//! GPU-composited Dock sprite tree (`above` the glass clip):
//! - Double-layer app icons (`holder` glides + GPU lens magnification, `inner` squashes/hops/dips)
//! - Morphing running/active indicator dots (`ShapeVisual` / clipped `SpriteVisual`)
//! - Backdrop-free status & tray sprites (smooth hover pop + press squash + click radial bloom)
//! - Auto-hide wave emerge cascade & smooth enter/exit transitions

use std::collections::HashMap;
use std::time::{Duration, Instant};

use windows::Foundation::Numerics::{Vector2, Vector3};
use windows::UI::Composition::{
    CompositionBorderMode, CompositionDrawingSurface, CompositionObject, CompositionPropertySet,
    CompositionRoundedRectangleGeometry, CompositionStretch, Compositor, ContainerVisual, SpriteVisual, Visual,
};
use windows::core::{HSTRING, Interface, Result};

use super::geometry::Side;
use super::motion::{self, Motion, fade, glide, go, scale, ui_color, zoom};
use crate::config::{Rgba, Theme};
use crate::layout::RectF;
use crate::render::device::RenderDevice;
use crate::ui::painter::{Painter, TextCache, draw_on};

/// Restrained macOS-style GPU magnification right under the pointer (`1.25x`).
pub const LENS_MAX: f32 = 1.25;
/// Magnification reach along the dock axis (DIP).
pub const LENS_REACH_DIP: f32 = 76.0;
/// Big hop height when launching an app (DIP).
pub const LEAP_DIP: f32 = 15.0;
/// Subtle hop height when activating/focusing an existing window (DIP).
pub const STEP_DIP: f32 = 6.0;
/// Dip depth when minimizing or closing a window (DIP).
pub const DIP_DIP: f32 = 7.0;
/// Subtle hover pop for status/tray elements (replaces the old gray hover box).
const STATUS_HOVER_SCALE: f32 = 1.08;
const STATUS_PRESS_SCALE: f32 = 0.88;
const APP_PRESS_SCALE: f32 = 0.80;

/// What physical reaction to trigger on an app/system icon.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Poke {
    Down,
    Up,
    Hop(f32),
    Dip,
}

/// GPU compositor expression-driven magnification lens (`1.0` -> `LENS_MAX`).
struct GpuLens {
    props: CompositionPropertySet,
    on: bool,
    vertical: bool,
}

impl GpuLens {
    fn new(c: &Compositor, vertical: bool) -> Result<Self> {
        let props = c.CreatePropertySet()?;
        props.InsertScalar(&HSTRING::from("x"), 0.0)?;
        props.InsertScalar(&HSTRING::from("k"), 0.0)?;
        Ok(Self { props, on: false, vertical })
    }

    fn attach(&self, v: &Visual, reach_px: f32, max_scale: f32) -> Result<()> {
        let c = v.Compositor()?;
        let center = if self.vertical {
            "this.Target.Offset.Y + this.Target.Size.Y / 2"
        } else {
            "this.Target.Offset.X + this.Target.Size.X / 2"
        };
        let near = format!("Max(0, 1 - Abs({center} - l.x) / r)");
        let expr = format!(
            "Vector3(1 + l.k * m * {near} * {near} * (3 - 2 * {near}), 1 + l.k * m * {near} * {near} * (3 - 2 * {near}), 1)"
        );
        let e = c.CreateExpressionAnimationWithExpression(&HSTRING::from(expr))?;
        e.SetReferenceParameter(&HSTRING::from("l"), &self.props)?;
        e.SetScalarParameter(&HSTRING::from("r"), reach_px.max(1.0))?;
        e.SetScalarParameter(&HSTRING::from("m"), (max_scale - 1.0).max(0.0))?;
        let obj: CompositionObject = v.cast()?;
        obj.StartAnimation(&HSTRING::from("Scale"), &e)
    }

    fn detach(&self, v: &Visual) -> Result<()> {
        let obj: CompositionObject = v.cast()?;
        obj.StopAnimation(&HSTRING::from("Scale"))?;
        v.SetScale(Vector3 { x: 1.0, y: 1.0, z: 1.0 })
    }

    fn follow(&self, pos_px: f32) -> Result<()> {
        self.props.InsertScalar(&HSTRING::from("x"), pos_px)
    }

    fn set_strength(&mut self, on: bool, time: Duration) -> Result<()> {
        if self.on == on {
            return Ok(());
        }
        self.on = on;
        let c = self.props.Compositor()?;
        let a = c.CreateScalarKeyFrameAnimation()?;
        a.InsertKeyFrame(1.0, if on { 1.0 } else { 0.0 })?;
        a.SetDuration(motion::span(time.max(Duration::from_millis(1))))?;
        let obj: CompositionObject = self.props.cast()?;
        obj.StartAnimation(&HSTRING::from("k"), &a)
    }
}

/// One double-layer icon or status element in the compositor tree.
struct LiveSprite {
    holder: ContainerVisual,
    inner: SpriteVisual,
    surface: CompositionDrawingSurface,
    /// Last painted content signature so unchanged sprites never touch D2D.
    sig: u64,
    /// Last placed rectangle in `above` physical pixels.
    rect_px: RectF,
    /// Whether this sprite participates in the GPU magnification lens.
    magnify: bool,
    lens_attached: bool,
    /// Supersampling factor used for `surface`.
    oversample: f32,
}

/// Morphing running / active indicator pill under a running app.
struct LiveDot {
    visual: SpriteVisual,
    geo: CompositionRoundedRectangleGeometry,
    color: Rgba,
    rect_px: RectF,
}

/// Specification for one sprite to sync in a `DockSprites::sync` pass.
pub struct SpriteSpec<'a> {
    pub key: String,
    /// Slot rectangle in `above` physical pixels.
    pub rect_px: RectF,
    /// Logical DIP size of the slot (`rect_px.w / scale`, `rect_px.h / scale`).
    pub size_dip: (f32, f32),
    /// Content hash; surface is repainted only when this changes.
    pub sig: u64,
    /// True for Start/Search/Task app icons (lens + edge anchor + hop/dip).
    /// False for status/tray elements (centered hover pop + press squash).
    pub magnify: bool,
    /// Painter callback (draws in local `(0..size_dip.0, 0..size_dip.1)` coordinates).
    pub draw: Box<dyn FnOnce(&mut Painter) + 'a>,
}

/// Specification for one running-app indicator pill.
pub struct DotSpec {
    pub key: String,
    pub rect_px: RectF,
    pub radius_px: f32,
    pub color: Rgba,
}

pub struct DockSprites {
    c: Compositor,
    above: ContainerVisual,
    dots_layer: ContainerVisual,
    icons_layer: ContainerVisual,
    bloom_layer: ContainerVisual,
    lens: GpuLens,
    sprites: HashMap<String, LiveSprite>,
    dots: HashMap<String, LiveDot>,
    gone: Vec<(ContainerVisual, Visual, Instant)>,
    side: Side,
    zoom_enabled: bool,
    hovered_status: Option<String>,
    pressed_key: Option<(String, bool)>, // (key, is_app_icon)
    first_sync: bool,
}

impl DockSprites {
    pub fn new(c: &Compositor, above: &ContainerVisual, side: Side, zoom_enabled: bool) -> Result<Self> {
        let dots_layer = c.CreateContainerVisual()?;
        let bloom_layer = c.CreateContainerVisual()?;
        let icons_layer = c.CreateContainerVisual()?;
        above.Children()?.InsertAtTop(&dots_layer)?;
        above.Children()?.InsertAtTop(&bloom_layer)?;
        above.Children()?.InsertAtTop(&icons_layer)?;
        Ok(Self {
            c: c.clone(),
            above: above.clone(),
            dots_layer,
            icons_layer,
            bloom_layer,
            lens: GpuLens::new(c, side.is_vertical())?,
            sprites: HashMap::new(),
            dots: HashMap::new(),
            gone: Vec::new(),
            side,
            zoom_enabled,
            hovered_status: None,
            pressed_key: None,
            first_sync: true,
        })
    }

    pub fn set_side(&mut self, side: Side, scale: f32) -> Result<()> {
        if self.side == side {
            return Ok(());
        }
        self.side = side;
        self.lens.vertical = side.is_vertical();
        let reach = LENS_REACH_DIP * scale;
        for sp in self.sprites.values_mut() {
            let cp = anchor_point(sp.rect_px.w, sp.rect_px.h, side, sp.magnify);
            sp.holder.SetCenterPoint(cp)?;
            sp.inner.SetCenterPoint(cp)?;
            if sp.magnify && self.zoom_enabled {
                let v: Visual = sp.holder.cast()?;
                self.lens.attach(&v, reach, LENS_MAX)?;
                sp.lens_attached = true;
            }
        }
        Ok(())
    }

    pub fn set_zoom(&mut self, enabled: bool, scale: f32) -> Result<()> {
        if self.zoom_enabled == enabled {
            return Ok(());
        }
        self.zoom_enabled = enabled;
        let reach = LENS_REACH_DIP * scale;
        for sp in self.sprites.values_mut() {
            if !sp.magnify {
                continue;
            }
            let v: Visual = sp.holder.cast()?;
            if enabled {
                self.lens.attach(&v, reach, LENS_MAX)?;
                sp.lens_attached = true;
            } else if sp.lens_attached {
                self.lens.detach(&v)?;
                sp.lens_attached = false;
            }
        }
        if !enabled {
            self.lens.set_strength(false, Duration::from_millis(120))?;
        }
        Ok(())
    }

    /// Updates pointer position along the dock axis (`above` physical px) for the GPU lens.
    pub fn move_pointer(&mut self, along_px: Option<f32>, motion: Motion) {
        if !self.zoom_enabled || motion.reduced {
            let _ = self.lens.set_strength(false, Duration::from_millis(1));
            return;
        }
        match along_px {
            Some(x) => {
                let _ = self.lens.follow(x);
                let _ = self.lens.set_strength(true, motion.content_in());
            }
            None => {
                let _ = self.lens.set_strength(false, motion.popover());
            }
        }
    }

    /// Smooth hover scale feedback on non-magnified status/tray elements (replaces gray hover boxes).
    pub fn hover_status(&mut self, key: Option<&str>, motion: Motion) {
        if self.hovered_status.as_deref() == key {
            return;
        }
        let prev = self.hovered_status.take();
        if let Some(old) = prev
            && let Some(sp) = self.sprites.get(&old)
            && !sp.magnify
            && let Ok(v) = sp.holder.cast::<Visual>()
        {
            let _ = scale(&v, None, 1.0, motion.follow(), Duration::ZERO);
        }
        if let Some(new_key) = key {
            self.hovered_status = Some(new_key.to_string());
            if let Some(sp) = self.sprites.get(new_key)
                && !sp.magnify
                && let Ok(v) = sp.holder.cast::<Visual>()
            {
                let _ = scale(&v, None, STATUS_HOVER_SCALE, motion.feedback(), Duration::ZERO);
            }
        }
    }

    /// Press-down / release / hop / dip reaction on a named icon sprite.
    pub fn poke(&mut self, key: &str, p: Poke, scale_dpi: f32, motion: Motion) {
        let Some(sp) = self.sprites.get(key) else { return };
        let Ok(v) = sp.inner.cast::<Visual>() else { return };
        match p {
            _ if motion.reduced => {}
            Poke::Down => {
                self.pressed_key = Some((key.to_string(), sp.magnify));
                let target = if sp.magnify { APP_PRESS_SCALE } else { STATUS_PRESS_SCALE };
                let _ = scale(&v, None, target, motion.feedback(), Duration::ZERO);
            }
            Poke::Up => {
                if self.pressed_key.as_ref().is_some_and(|(k, _)| k == key) {
                    self.pressed_key = None;
                }
                let _ = scale(&v, None, 1.0, motion.bounce(), Duration::ZERO);
            }
            Poke::Hop(dip) => {
                let dur = motion.hop();
                if dur.is_zero() {
                    let _ = scale(&v, None, 1.0, motion.bounce(), Duration::ZERO);
                } else {
                    let scaled_dur = dur.mul_f32((dip / LEAP_DIP).sqrt().clamp(0.45, 1.0));
                    let _ = motion::hop(&v, dip * scale_dpi, self.side, scaled_dur);
                }
            }
            Poke::Dip => {
                let _ = motion::dip(&v, DIP_DIP * scale_dpi, self.side, motion.bounce());
            }
        }
    }

    /// Releases whichever sprite is currently held down.
    pub fn release_pressed(&mut self, motion: Motion) {
        let Some((key, _)) = self.pressed_key.take() else { return };
        if let Some(sp) = self.sprites.get(&key)
            && let Ok(v) = sp.inner.cast::<Visual>()
        {
            let _ = scale(&v, None, 1.0, motion.bounce(), Duration::ZERO);
        }
    }

    /// Spawns a click radial light bloom clipped inside `rect_px` at `at_px` (`above` physical px).
    pub fn bloom(&mut self, rect_px: RectF, radius_px: f32, at_px: (f32, f32), theme: &Theme, motion: Motion) {
        let dur = motion.bloom();
        if dur.is_zero() {
            return;
        }
        let is_light = (u16::from(theme.tint.0) + u16::from(theme.tint.1) + u16::from(theme.tint.2)) > 384;
        let col = if is_light {
            Rgba(theme.text.0, theme.text.1, theme.text.2, 0x36)
        } else {
            Rgba(0xFF, 0xFF, 0xFF, 0x46)
        };
        if let Ok(spot) = motion::bloom(&self.c, rect_px, radius_px, at_px, col, dur)
            && self.bloom_layer.Children().and_then(|k| k.InsertAtTop(&spot)).is_ok()
            && let Ok(vis) = spot.cast::<Visual>()
        {
            self.gone.push((self.bloom_layer.clone(), vis, Instant::now() + dur + Duration::from_millis(40)));
        }
    }

    /// Wave emerge cascade from `cursor_along_px` (`above` physical px) when an auto-hidden dock appears.
    pub fn emerge(&self, cursor_along_px: f32, scale_dpi: f32, motion: Motion) {
        if motion.reduced {
            return;
        }
        let (prop, start_off) = match self.side {
            Side::Bottom => ("Offset.Y", 26.0 * scale_dpi),
            Side::Top => ("Offset.Y", -26.0 * scale_dpi),
            Side::Left => ("Offset.X", -26.0 * scale_dpi),
            Side::Right => ("Offset.X", 26.0 * scale_dpi),
        };
        for sp in self.sprites.values() {
            let center = if self.side.is_vertical() {
                sp.rect_px.y + sp.rect_px.h / 2.0
            } else {
                sp.rect_px.x + sp.rect_px.w / 2.0
            };
            let far_dip = (center - cursor_along_px).abs() / scale_dpi.max(0.5);
            let delay = motion.wave(far_dip * 1.8);
            let near = (1.0 - far_dip / 360.0).max(0.0);
            let spring = motion.emerge(near);
            if let Ok(obj) = sp.inner.cast::<CompositionObject>() {
                let _ = go(&obj, prop, Some(start_off), 0.0, spring, delay);
            }
            if let Ok(v) = sp.inner.cast::<Visual>() {
                let _ = scale(&v, Some(0.35), 1.0, spring, delay);
            }
        }
    }

    /// Reconciles all sprites and running dots with the new layout, gliding moved
    /// items on springs, popping in newly added ones, and fading out removed ones.
    pub fn sync(
        &mut self,
        dev: &RenderDevice,
        text: &TextCache,
        theme: &Theme,
        scale_dpi: f32,
        motion: Motion,
        specs: Vec<SpriteSpec<'_>>,
        dot_specs: Vec<DotSpec>,
    ) -> Result<()> {
        self.sweep_gone();
        let first = self.first_sync;
        let reach = LENS_REACH_DIP * scale_dpi;
        let kids = self.icons_layer.Children()?;
        let mut old = std::mem::take(&mut self.sprites);

        for spec in specs {
            let existing = old.remove(&spec.key);
            let fresh = existing.is_none();
            let oversample = if spec.magnify { 2.0 } else { 1.5 };
            let mut sp = match existing {
                Some(sp) => sp,
                None => {
                    let holder = self.c.CreateContainerVisual()?;
                    let inner = self.c.CreateSpriteVisual()?;
                    inner.SetBorderMode(CompositionBorderMode::Soft)?;
                    holder.Children()?.InsertAtTop(&inner)?;
                    kids.InsertAtTop(&holder)?;
                    let surf = dev.create_surface(
                        (spec.rect_px.w * oversample).ceil().max(1.0),
                        (spec.rect_px.h * oversample).ceil().max(1.0),
                    )?;
                    let brush = self.c.CreateSurfaceBrushWithSurface(&surf)?;
                    brush.SetStretch(CompositionStretch::Fill)?;
                    inner.SetBrush(&brush)?;
                    LiveSprite {
                        holder,
                        inner,
                        surface: surf,
                        sig: 0,
                        rect_px: RectF::default(),
                        magnify: spec.magnify,
                        lens_attached: false,
                        oversample,
                    }
                }
            };

            let size_changed = (sp.rect_px.w - spec.rect_px.w).abs() > 0.5 || (sp.rect_px.h - spec.rect_px.h).abs() > 0.5;
            if fresh || size_changed || sp.sig != spec.sig {
                if size_changed || fresh {
                    let surf = dev.create_surface(
                        (spec.rect_px.w * sp.oversample).ceil().max(1.0),
                        (spec.rect_px.h * sp.oversample).ceil().max(1.0),
                    )?;
                    let brush = self.c.CreateSurfaceBrushWithSurface(&surf)?;
                    brush.SetStretch(CompositionStretch::Fill)?;
                    sp.inner.SetBrush(&brush)?;
                    sp.surface = surf;
                    sp.inner.SetSize(Vector2 { x: spec.rect_px.w, y: spec.rect_px.h })?;
                    sp.holder.SetSize(Vector2 { x: spec.rect_px.w, y: spec.rect_px.h })?;
                    let cp = anchor_point(spec.rect_px.w, spec.rect_px.h, self.side, spec.magnify);
                    sp.holder.SetCenterPoint(cp)?;
                    sp.inner.SetCenterPoint(cp)?;
                }
                let _ = draw_on(&sp.surface, &dev.dwrite, text, theme, scale_dpi * sp.oversample, spec.draw);
                sp.sig = spec.sig;
            }

            if fresh && spec.magnify && self.zoom_enabled && !motion.reduced {
                let hv: Visual = sp.holder.cast()?;
                let _ = self.lens.attach(&hv, reach, LENS_MAX);
                sp.lens_attached = true;
            }

            let moved = (sp.rect_px.x - spec.rect_px.x).abs() > 0.25 || (sp.rect_px.y - spec.rect_px.y).abs() > 0.25;
            if fresh || moved {
                let hv: Visual = sp.holder.cast()?;
                let spring = if fresh || first { None } else { motion.follow() };
                glide(&hv, spec.rect_px.x, spec.rect_px.y, spring)?;
            }

            if fresh && !first && !motion.reduced {
                let hv: Visual = sp.holder.cast()?;
                let iv: Visual = sp.inner.cast()?;
                let _ = fade(&hv, Some(0.0), 1.0, motion.content_in(), Duration::ZERO);
                let _ = scale(&iv, Some(0.35), 1.0, motion.bounce(), Duration::ZERO);
            }

            sp.rect_px = spec.rect_px;
            self.sprites.insert(spec.key, sp);
        }

        // Removed sprites zoom down & fade out smoothly.
        let out_dur = motion.popover();
        for (_, sp) in old {
            if let Ok(iv) = sp.inner.cast::<Visual>() {
                let _ = zoom(&iv, None, 0.4, out_dur);
            }
            if let Ok(hv) = sp.holder.cast::<Visual>() {
                let _ = fade(&hv, None, 0.0, out_dur, Duration::ZERO);
                self.gone.push((self.icons_layer.clone(), hv, Instant::now() + out_dur + Duration::from_millis(40)));
            }
        }

        // Sync morphing running/active indicator dots.
        let dot_kids = self.dots_layer.Children()?;
        let mut old_dots = std::mem::take(&mut self.dots);
        for d in dot_specs {
            let existing = old_dots.remove(&d.key);
            let fresh = existing.is_none();
            let mut dot = match existing {
                Some(dot) => dot,
                None => {
                    let visual = self.c.CreateSpriteVisual()?;
                    let geo = self.c.CreateRoundedRectangleGeometry()?;
                    visual.SetClip(&self.c.CreateGeometricClipWithGeometry(&geo)?)?;
                    let follow_sz = self.c.CreateExpressionAnimationWithExpression(&HSTRING::from("dot.Size"))?;
                    follow_sz.SetReferenceParameter(&HSTRING::from("dot"), &visual)?;
                    geo.StartAnimation(&HSTRING::from("Size"), &follow_sz)?;
                    visual.SetBrush(&self.c.CreateColorBrushWithColor(ui_color(d.color))?)?;
                    dot_kids.InsertAtTop(&visual)?;
                    LiveDot { visual, geo, color: d.color, rect_px: RectF::default() }
                }
            };
            if dot.color != d.color {
                dot.visual.SetBrush(&self.c.CreateColorBrushWithColor(ui_color(d.color))?)?;
                dot.color = d.color;
            }
            dot.geo.SetCornerRadius(Vector2 { x: d.radius_px, y: d.radius_px })?;
            let changed = (dot.rect_px.x - d.rect_px.x).abs() > 0.25
                || (dot.rect_px.y - d.rect_px.y).abs() > 0.25
                || (dot.rect_px.w - d.rect_px.w).abs() > 0.25
                || (dot.rect_px.h - d.rect_px.h).abs() > 0.25;
            if fresh || changed {
                let obj: CompositionObject = dot.visual.cast()?;
                let spring = if fresh || first { None } else { motion.follow() };
                if spring.is_none() {
                    dot.visual.SetOffset(Vector3 { x: d.rect_px.x, y: d.rect_px.y, z: 0.0 })?;
                    dot.visual.SetSize(Vector2 { x: d.rect_px.w, y: d.rect_px.h })?;
                }
                go(&obj, "Offset.X", None, d.rect_px.x, spring, Duration::ZERO)?;
                go(&obj, "Offset.Y", None, d.rect_px.y, spring, Duration::ZERO)?;
                go(&obj, "Size.X", None, d.rect_px.w, spring, Duration::ZERO)?;
                go(&obj, "Size.Y", None, d.rect_px.h, spring, Duration::ZERO)?;
                dot.rect_px = d.rect_px;
            }
            if fresh && !first && !motion.reduced {
                let dv: Visual = dot.visual.cast()?;
                let _ = fade(&dv, Some(0.0), 1.0, motion.content_in(), Duration::ZERO);
            }
            self.dots.insert(d.key, dot);
        }
        for (_, dot) in old_dots {
            if let Ok(dv) = dot.visual.cast::<Visual>() {
                let _ = fade(&dv, None, 0.0, out_dur, Duration::ZERO);
                self.gone.push((self.dots_layer.clone(), dv, Instant::now() + out_dur + Duration::from_millis(40)));
            }
        }

        self.first_sync = false;
        Ok(())
    }

    /// Compensates all sprite and dot positions when `visual_hwnd` shifts by
    /// `(dx, dy)` on screen so icons glide smoothly from their true prior
    /// screen positions instead of jumping for one frame when the dock grows.
    pub fn shift_origin(&mut self, dx: f32, dy: f32) {
        if dx.abs() < 0.25 && dy.abs() < 0.25 {
            return;
        }
        for sp in self.sprites.values_mut() {
            sp.rect_px.x += dx;
            sp.rect_px.y += dy;
            if let Ok(hv) = sp.holder.cast::<Visual>() {
                let _ = glide(&hv, sp.rect_px.x, sp.rect_px.y, None);
            }
        }
        for dot in self.dots.values_mut() {
            dot.rect_px.x += dx;
            dot.rect_px.y += dy;
            if let Ok(obj) = dot.visual.cast::<CompositionObject>() {
                let _ = dot.visual.SetOffset(Vector3 { x: dot.rect_px.x, y: dot.rect_px.y, z: 0.0 });
                let _ = motion::put(&obj, "Offset.X", dot.rect_px.x);
                let _ = motion::put(&obj, "Offset.Y", dot.rect_px.y);
            }
        }
    }

    /// Removes finished exit/bloom visuals from the compositor tree.
    pub fn sweep_gone(&mut self) {
        let now = Instant::now();
        self.gone.retain(|(parent, v, until)| {
            if now >= *until {
                let _ = parent.Children().and_then(|c| c.Remove(v));
                false
            } else {
                true
            }
        });
    }

    /// True if any exit or bloom visual is still awaiting cleanup.
    pub fn has_pending_gc(&self) -> bool {
        !self.gone.is_empty()
    }
}

/// CenterPoint for scaling/hopping:
/// - Magnified app icons anchor on the screen-edge side so they grow and leap inward.
/// - Status/tray buttons anchor at their geometric center for clean subtle hover/press feedback.
fn anchor_point(w: f32, h: f32, side: Side, magnify: bool) -> Vector3 {
    if !magnify {
        return Vector3 { x: w / 2.0, y: h / 2.0, z: 0.0 };
    }
    match side {
        Side::Bottom => Vector3 { x: w / 2.0, y: h * 0.82, z: 0.0 },
        Side::Top => Vector3 { x: w / 2.0, y: h * 0.18, z: 0.0 },
        Side::Left => Vector3 { x: w * 0.18, y: h / 2.0, z: 0.0 },
        Side::Right => Vector3 { x: w * 0.82, y: h / 2.0, z: 0.0 },
    }
}
