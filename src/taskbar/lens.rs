//! Icons growing under the pointer, the nearest most.

/// How much larger the icon right under the pointer gets (subtle macOS-style 1.18x).
pub const GROWTH: f32 = 0.18;
/// How far the effect reaches, in buttons (smoothly focused on the hovered icon
/// without crowding neighbours on a vertical dock).
const REACH: f32 = 1.15;
/// One frame, and how much the effect comes or goes in it.
pub const FRAME_MS: u32 = 15;
const STEP: f32 = 0.125;
/// Total duration of the zoom-in / zoom-out transition at normal pace (seconds).
const DURATION_SECS: f32 = 0.11;
/// How much thicker the dock gets with the effect fully in (DIP), so the
/// hovered icon keeps clean breathing room without ballooning the bar.
const SWELL: f32 = 4.0;

/// The effect on one dock: the pointer's place along it (DIP), and how far
/// the effect has come in (0 to 1).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Lens {
    pub at: f32,
    pub strength: f32,
    pub on: bool,
}

impl Lens {
    /// How large the icon centred at `centre` is, buttons being `cell` long.
    pub fn scale(&self, centre: f32, cell: f32) -> f32 {
        let d = ((centre - self.at) / cell).abs() / REACH;
        if d >= 1.0 || self.strength <= 0.0 {
            return 1.0;
        }
        let near = (d * std::f32::consts::FRAC_PI_2).cos();
        1.0 + GROWTH * self.eased() * near * near
    }

    /// Starts and ends gently.
    fn eased(&self) -> f32 {
        self.strength * self.strength * (3.0 - 2.0 * self.strength)
    }

    /// How much thicker the dock is now (DIP).
    pub fn swell(&self) -> f32 {
        SWELL * self.eased()
    }

    /// The effect fully in, right at `centre`.
    pub fn full(centre: f32) -> Lens {
        Lens { at: centre, strength: 1.0, on: true }
    }

    /// Neither in nor coming.
    pub fn at_rest(&self) -> bool {
        !self.on && self.strength <= 0.0
    }

    /// The next frame; `None` when the effect is fully in or out. A `pace`
    /// over 1 takes longer (see `BarSpeed`).
    pub fn step(self, pace: f32) -> Option<Lens> {
        let to = if self.on { 1.0 } else { 0.0 };
        let by = STEP / pace.max(0.1);
        let strength = if self.on { (self.strength + by).min(1.0) } else { (self.strength - by).max(0.0) };
        (self.strength != to).then_some(Lens { strength, ..self })
    }

    /// Advances the lens by `dt_secs` of real elapsed time; `None` when settled.
    /// Runs smoothly at any display refresh rate (60–360+ Hz).
    pub fn step_dt(self, dt_secs: f32, pace: f32) -> Option<Lens> {
        let to = if self.on { 1.0 } else { 0.0 };
        if self.strength == to {
            return None;
        }
        let dt = dt_secs.clamp(0.0, 0.05);
        let by = dt / (DURATION_SECS * pace.max(0.1));
        let strength = if self.on { (self.strength + by).min(1.0) } else { (self.strength - by).max(0.0) };
        Some(Lens { strength, ..self })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_icon_under_the_pointer_grows_most_and_far_ones_not_at_all() {
        let l = Lens { at: 100.0, strength: 1.0, on: true };
        assert!((l.scale(100.0, 36.0) - (1.0 + GROWTH)).abs() < 1e-5);
        let (near, next) = (l.scale(118.0, 36.0), l.scale(136.0, 36.0));
        assert!(near > next && next > 1.0);
        assert_eq!(l.scale(200.0, 36.0), 1.0);
        assert_eq!(Lens { strength: 0.0, ..l }.scale(100.0, 36.0), 1.0);
    }

    #[test]
    fn the_dock_swells_with_its_icons() {
        assert_eq!(Lens::default().swell(), 0.0);
        assert_eq!(Lens::full(0.0).swell(), SWELL);
        let half = Lens { strength: 0.5, ..Lens::full(0.0) };
        assert!((half.swell() - SWELL / 2.0).abs() < 1e-4);
        assert!(Lens::default().at_rest() && !half.at_rest());
    }

    fn run(mut l: Lens, pace: f32) -> (f32, i32) {
        let mut n = 0;
        while let Some(next) = l.step(pace) {
            (l, n) = (next, n + 1);
        }
        (l.strength, n)
    }

    #[test]
    fn it_comes_and_goes_in_steps_and_then_rests() {
        assert_eq!(run(Lens { at: 0.0, strength: 0.0, on: true }, 1.0), (1.0, 8));
        assert_eq!(run(Lens { at: 0.0, strength: 1.0, on: false }, 1.0), (0.0, 8));
    }

    #[test]
    fn a_calm_dock_zooms_in_more_steps_and_a_quick_one_in_fewer() {
        let steps = |pace| run(Lens { at: 0.0, strength: 0.0, on: true }, pace);
        assert_eq!(steps(1.5).0, 1.0);
        assert!(steps(1.5).1 > 8 && steps(0.6).1 < 8, "{:?} {:?}", steps(1.5), steps(0.6));
    }

    #[test]
    fn step_dt_takes_the_same_wall_time_at_60hz_and_240hz() {
        let run_hz = |hz: u32| {
            let mut l = Lens { at: 0.0, strength: 0.0, on: true };
            let dt = 1.0 / hz as f32;
            let mut n = 0u32;
            while let Some(next) = l.step_dt(dt, 1.0) {
                l = next;
                n += 1;
            }
            (l.strength, n as f32 * dt)
        };
        let (s60, t60) = run_hz(60);
        let (s240, t240) = run_hz(240);
        assert_eq!(s60, 1.0);
        assert_eq!(s240, 1.0);
        assert!((t60 - t240).abs() < 0.02, "60Hz={t60}s 240Hz={t240}s");
    }
}
