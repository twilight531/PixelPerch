//! Smooth compositor motion tokens and animation primitives, ported from
//! `fursonek/smooth` (`crates/motion` & `crates/compose/src/play.rs`, MIT/Apache-2.0).
//!
//! All animations run natively on Windows' compositor thread at the display's
//! refresh rate (60–360+ Hz) with zero per-frame CPU redraws.

use std::time::Duration;

use windows::Foundation::Numerics::{Vector2, Vector3};
use windows::Foundation::{IReference, TimeSpan};
use windows::UI::Color;
use windows::UI::Composition::{
    CompositionObject, CompositionRadialGradientBrush, Compositor, ContainerVisual, CubicBezierEasingFunction,
    SpriteVisual, Visual,
};
use windows::core::{HSTRING, Interface, Result};

use super::geometry::Side;
use crate::config::Rgba;
use crate::layout::RectF;

/// A mass-1 damped harmonic spring (`omega` in rad/s, `zeta` damping ratio).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Spring {
    pub omega: f32,
    pub zeta: f32,
}

impl Spring {
    pub const fn new(omega: f32, zeta: f32) -> Self {
        Self { omega, zeta }
    }

    /// Windows' `SpringScalarNaturalMotionAnimation::SetPeriod` expects `1 / omega`
    /// (empirically measured in `smooth`, not `2*pi / omega`).
    pub fn period(self) -> Duration {
        Duration::from_secs_f32(1.0 / self.omega.max(0.1))
    }
}

/// Shell-wide motion parameters modulated by the user's speed setting (`pace`)
/// and Windows' reduced-motion flag (`SPI_GETCLIENTAREAANIMATION`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Motion {
    /// PixelPerch's `BarSpeed::pace()`: `1.5` (Calm), `1.0` (Normal), `0.6` (Snappy).
    pub pace: f32,
    pub reduced: bool,
}

impl Motion {
    pub fn current(pace: f32) -> Self {
        Self { pace: pace.clamp(0.25, 4.0), reduced: !crate::ui::hover::animations_on() }
    }

    fn k(self) -> f32 {
        (1.0 / self.pace).clamp(0.4, 2.5)
    }

    fn spring(self, omega: f32, zeta: f32) -> Option<Spring> {
        (!self.reduced).then(|| Spring::new(omega * self.k(), zeta))
    }

    fn time(self, ms: f32) -> Duration {
        if self.reduced {
            Duration::ZERO
        } else {
            Duration::from_secs_f32(ms / 1000.0 / self.k())
        }
    }

    /// Growing / expanding: gentle under-damped spring.
    pub fn panel(self) -> Option<Spring> {
        self.spring(15.0, 0.78)
    }

    /// Shrinking / hiding: critically damped so it never bounces on the way out.
    pub fn retreat(self) -> Option<Spring> {
        self.spring(19.0, 1.0)
    }

    /// Icons gliding to new slots, running dots morphing, hover scales.
    pub fn follow(self) -> Option<Spring> {
        self.spring(22.0, 0.82)
    }

    /// Press-down / crisp UI feedback.
    pub fn feedback(self) -> Option<Spring> {
        self.spring(32.0, 1.0)
    }

    /// Release / fresh pop-in / dip recovery: playful springy bounce.
    pub fn bounce(self) -> Option<Spring> {
        self.spring(25.0, 0.42)
    }

    /// Auto-hide wave emerge: closer to cursor (`near` -> 1.0) swings livelier.
    pub fn emerge(self, near: f32) -> Option<Spring> {
        let near = near.clamp(0.0, 1.0);
        self.spring(23.0 + 4.0 * near, 0.78 - 0.24 * near)
    }

    /// Auto-hide retract: crisp critical damping.
    pub fn sink(self) -> Option<Spring> {
        self.spring(24.0, 1.0)
    }

    /// Wave stagger delay at `far` DIP from the pointer.
    pub fn wave(self, far: f32) -> Duration {
        self.time((far / 8.0).clamp(0.0, 120.0))
    }

    /// One full Squash & Stretch hop duration.
    pub fn hop(self) -> Duration {
        self.time(520.0)
    }

    /// Click radial light bloom duration.
    pub fn bloom(self) -> Duration {
        self.time(420.0)
    }

    pub fn content_in(self) -> Duration {
        self.time(150.0)
    }

    pub fn popover(self) -> Duration {
        self.time(140.0)
    }
}

pub fn span(d: Duration) -> TimeSpan {
    TimeSpan { duration: (d.as_nanos() / 100) as i64 }
}

pub fn ui_color(c: Rgba) -> Color {
    Color { A: c.3, R: c.0, G: c.1, B: c.2 }
}

/// Immediately sets an animated scalar property via a 1ms keyframe so active
/// compositor springs never override or ignore the value.
pub fn put(obj: &CompositionObject, prop: &str, to: f32) -> Result<()> {
    let c = obj.Compositor()?;
    let a = c.CreateScalarKeyFrameAnimation()?;
    a.InsertKeyFrame(1.0, to)?;
    a.SetDuration(TimeSpan { duration: 10_000 })?;
    obj.StartAnimation(&HSTRING::from(prop), &a)
}

/// Animates a scalar property with a compositor spring (or sets it at once if `spring` is `None`).
pub fn go(obj: &CompositionObject, prop: &str, from: Option<f32>, to: f32, spring: Option<Spring>, delay: Duration) -> Result<()> {
    let Some(s) = spring else {
        return put(obj, prop, to);
    };
    let c = obj.Compositor()?;
    let a = c.CreateSpringScalarAnimation()?;
    if let Some(v) = from {
        a.SetInitialValue(&IReference::from(v))?;
    }
    a.SetFinalValue(&IReference::from(to))?;
    a.SetDampingRatio(s.zeta)?;
    a.SetPeriod(span(s.period()))?;
    if !delay.is_zero() {
        a.SetDelayTime(span(delay))?;
    }
    obj.StartAnimation(&HSTRING::from(prop), &a)
}

/// Uniformly scales a visual on X and Y with a spring.
pub fn scale(v: &Visual, from: Option<f32>, to: f32, spring: Option<Spring>, delay: Duration) -> Result<()> {
    let obj: CompositionObject = v.cast()?;
    go(&obj, "Scale.X", from, to, spring, delay)?;
    go(&obj, "Scale.Y", from, to, spring, delay)
}

/// Smoothly zooms a visual with a keyframe animation (for exit fade-out).
pub fn zoom(v: &Visual, from: Option<f32>, to: f32, time: Duration) -> Result<()> {
    let c = v.Compositor()?;
    let dur = span(time.max(Duration::from_millis(1)));
    let obj: CompositionObject = v.cast()?;
    for name in ["Scale.X", "Scale.Y"] {
        let a = c.CreateScalarKeyFrameAnimation()?;
        if let Some(f) = from {
            a.InsertKeyFrame(0.0, f)?;
        }
        a.InsertKeyFrame(1.0, to)?;
        a.SetDuration(dur)?;
        obj.StartAnimation(&HSTRING::from(name), &a)?;
    }
    Ok(())
}

/// Fades a visual's opacity over `time` after `delay`.
pub fn fade(v: &Visual, from: Option<f32>, to: f32, time: Duration, delay: Duration) -> Result<()> {
    let c = v.Compositor()?;
    let a = c.CreateScalarKeyFrameAnimation()?;
    if let Some(f) = from {
        a.InsertKeyFrame(0.0, f)?;
    }
    a.InsertKeyFrame(1.0, to)?;
    a.SetDuration(span(time.max(Duration::from_millis(1))))?;
    if !delay.is_zero() {
        a.SetDelayTime(span(delay))?;
    }
    let obj: CompositionObject = v.cast()?;
    obj.StartAnimation(&HSTRING::from("Opacity"), &a)
}

/// Glides a visual to `(x, y)` on a spring (or snaps it at once).
pub fn glide(v: &Visual, x: f32, y: f32, spring: Option<Spring>) -> Result<()> {
    let obj: CompositionObject = v.cast()?;
    match spring {
        Some(s) => {
            go(&obj, "Offset.X", None, x, Some(s), Duration::ZERO)?;
            go(&obj, "Offset.Y", None, y, Some(s), Duration::ZERO)
        }
        None => {
            v.SetOffset(Vector3 { x, y, z: 0.0 })?;
            put(&obj, "Offset.X", x)?;
            put(&obj, "Offset.Y", y)
        }
    }
}

/// Direction unit vector pointing **inward** (away from the screen edge) for a dock on `side`.
/// Returns `(is_vertical_dock, inward_sign)`:
/// - `Bottom`: `(false, -1.0)` -> hops `-Y`
/// - `Top`: `(false, +1.0)` -> hops `+Y`
/// - `Left`: `(true, +1.0)` -> hops `+X`
/// - `Right`: `(true, -1.0)` -> hops `-X`
fn hop_axis(side: Side) -> (bool, f32) {
    match side {
        Side::Bottom => (false, -1.0),
        Side::Top => (false, 1.0),
        Side::Left => (true, 1.0),
        Side::Right => (true, -1.0),
    }
}

/// Squash & Stretch 2-bounce hop away from the screen edge (`up_px` physical px).
pub fn hop(v: &Visual, up_px: f32, side: Side, time: Duration) -> Result<()> {
    if time.is_zero() {
        return Ok(());
    }
    let c = v.Compositor()?;
    let rise = c.CreateCubicBezierEasingFunction(Vector2 { x: 0.2, y: 0.75 }, Vector2 { x: 0.45, y: 1.0 })?;
    let fall = c.CreateCubicBezierEasingFunction(Vector2 { x: 0.55, y: 0.0 }, Vector2 { x: 0.8, y: 0.25 })?;
    let obj: CompositionObject = v.cast()?;
    let move_through = |name: &str, keys: &[(f32, f32, &CubicBezierEasingFunction)]| -> Result<()> {
        let a = c.CreateScalarKeyFrameAnimation()?;
        for (t, x, e) in keys {
            a.InsertKeyFrameWithEasingFunction(*t, *x, *e)?;
        }
        a.SetDuration(span(time))?;
        obj.StartAnimation(&HSTRING::from(name), &a)
    };
    let (vertical, sign) = hop_axis(side);
    let delta = up_px * sign;
    let (off_prop, squash_prop, stretch_prop) = if vertical {
        ("Offset.X", "Scale.Y", "Scale.X")
    } else {
        ("Offset.Y", "Scale.X", "Scale.Y")
    };
    move_through(
        off_prop,
        &[
            (0.08, 0.0, &fall),
            (0.36, delta, &rise),
            (0.64, 0.0, &fall),
            (0.80, delta * 0.16, &rise),
            (1.0, 0.0, &fall),
        ],
    )?;
    move_through(
        squash_prop,
        &[(0.08, 1.08, &fall), (0.24, 0.95, &rise), (0.60, 0.98, &fall), (0.70, 1.10, &rise), (1.0, 1.0, &rise)],
    )?;
    move_through(
        stretch_prop,
        &[(0.08, 0.88, &fall), (0.24, 1.07, &rise), (0.60, 1.02, &fall), (0.70, 0.88, &rise), (1.0, 1.0, &rise)],
    )
}

/// Dips toward the screen edge by ~`down_px` and bounces back up (for minimize/close).
pub fn dip(v: &Visual, down_px: f32, side: Side, spring: Option<Spring>) -> Result<()> {
    let Some(s) = spring else { return Ok(()) };
    let (vertical, sign) = hop_axis(side);
    // Toward the edge is opposite `sign`.
    let vel = -sign * down_px * s.omega * 1.7;
    let prop = if vertical { "Offset.X" } else { "Offset.Y" };
    let a = v.Compositor()?.CreateSpringScalarAnimation()?;
    a.SetDampingRatio(s.zeta)?;
    a.SetPeriod(span(s.period()))?;
    a.SetFinalValue(&IReference::from(0.0_f32))?;
    a.SetInitialVelocity(vel)?;
    let obj: CompositionObject = v.cast()?;
    obj.StartAnimation(&HSTRING::from(prop), &a)?;
    scale(v, None, 1.0, spring, Duration::ZERO)
}

fn radial_light(c: &Compositor, col: Rgba) -> Result<CompositionRadialGradientBrush> {
    let b = c.CreateRadialGradientBrush()?;
    for (at, k) in [(0.0_f32, 1.0_f32), (0.35, 0.62), (0.7, 0.18), (1.0, 0.0)] {
        let a = (f32::from(col.3) * k).round().clamp(0.0, 255.0) as u8;
        b.ColorStops()?.Append(&c.CreateColorGradientStopWithOffsetAndColor(at, ui_color(Rgba(col.0, col.1, col.2, a)))?)?;
    }
    Ok(b)
}

/// Radial light bloom spreading from `at_px` inside rounded rect `r_px` (physical px).
pub fn bloom(c: &Compositor, r_px: RectF, radius_px: f32, at_px: (f32, f32), col: Rgba, time: Duration) -> Result<ContainerVisual> {
    let spot = c.CreateContainerVisual()?;
    spot.SetOffset(Vector3 { x: r_px.x, y: r_px.y, z: 0.0 })?;
    spot.SetSize(Vector2 { x: r_px.w, y: r_px.h })?;
    let geo = c.CreateRoundedRectangleGeometry()?;
    geo.SetSize(Vector2 { x: r_px.w, y: r_px.h })?;
    let q = radius_px.min(r_px.w / 2.0).min(r_px.h / 2.0).max(0.0);
    geo.SetCornerRadius(Vector2 { x: q, y: q })?;
    spot.SetClip(&c.CreateGeometricClipWithGeometry(&geo)?)?;

    let (x, y) = (at_px.0 - r_px.x, at_px.1 - r_px.y);
    let reach = x.max(r_px.w - x).hypot(y.max(r_px.h - y)).max(8.0) * 1.35;
    let v: SpriteVisual = c.CreateSpriteVisual()?;
    v.SetSize(Vector2 { x: reach * 2.0, y: reach * 2.0 })?;
    v.SetOffset(Vector3 { x: x - reach, y: y - reach, z: 0.0 })?;
    v.SetCenterPoint(Vector3 { x: reach, y: reach, z: 0.0 })?;
    v.SetBrush(&radial_light(c, col)?)?;
    spot.Children()?.InsertAtTop(&v)?;

    let vis: Visual = v.cast()?;
    zoom(&vis, Some(0.12), 1.0, time)?;
    let a = c.CreateScalarKeyFrameAnimation()?;
    for (t, o) in [(0.0_f32, 0.7_f32), (0.15, 1.0), (0.4, 0.75), (1.0, 0.0)] {
        a.InsertKeyFrame(t, o)?;
    }
    a.SetDuration(span(time.max(Duration::from_millis(1))))?;
    let obj: CompositionObject = v.cast()?;
    obj.StartAnimation(&HSTRING::from("Opacity"), &a)?;
    Ok(spot)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spring_period_is_inverse_omega() {
        let s = Spring::new(20.0, 0.8);
        assert!((s.period().as_secs_f32() - 0.05).abs() < 1e-4);
    }

    #[test]
    fn wave_starts_at_pointer_and_caps_at_120ms() {
        let m = Motion { pace: 1.0, reduced: false };
        assert!(m.wave(0.0).is_zero());
        assert!(m.wave(80.0) < m.wave(320.0));
        assert!(m.wave(5000.0) <= Duration::from_millis(121));
        assert!(m.emerge(1.0).unwrap().zeta < m.emerge(0.0).unwrap().zeta);
    }

    #[test]
    fn reduced_motion_returns_no_springs() {
        let m = Motion { pace: 1.0, reduced: true };
        assert!(m.panel().is_none() && m.follow().is_none() && m.bounce().is_none());
        assert!(m.hop().is_zero() && m.bloom().is_zero());
    }
}
