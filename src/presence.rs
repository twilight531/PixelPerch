//! Whether the island should be hidden, slim or normal, and hover dwell.
//! Pure logic; the Win32 side lives in `app.rs`.

use crate::config::{Dodge, Idle, IslandCfg, OpenOn};
use crate::layout::{RectI, SizeClass};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Presence {
    /// Not shown at all (fullscreen app, with `hide_in_fullscreen`).
    Hidden,
    /// A fullscreen app is open, but `fullscreen_clock` keeps the clock pill visible.
    FullscreenClock,
    /// A thin line at the top edge (a maximized window is under the island).
    Slim,
    Normal,
}

impl Presence {
    /// Whether fullscreen suppression is active: no popups, hover-expand or
    /// volume-key capture (both `Hidden` and clock-only `FullscreenClock`).
    pub fn blocks_island(self) -> bool {
        matches!(self, Presence::Hidden | Presence::FullscreenClock)
    }
}

/// Decides how the island shows given what is on its monitor.
pub fn presence(fullscreen: bool, maximized: bool, cfg: &IslandCfg) -> Presence {
    if fullscreen {
        if cfg.fullscreen_clock {
            return Presence::FullscreenClock;
        }
        if cfg.hide_in_fullscreen {
            return Presence::Hidden;
        }
    }
    if (fullscreen || maximized) && cfg.dodge == Dodge::Slim {
        return Presence::Slim;
    }
    Presence::Normal
}

/// The size the island takes while closed; `live` is whether something
/// (music) is going on, and `music_line` keeps the thin line through it.
pub fn rest_size(presence: Presence, live: bool, idle: Idle, music_line: bool, music_title: bool) -> SizeClass {
    if presence == Presence::FullscreenClock {
        return SizeClass::Idle;
    }
    match (presence, live, idle) {
        (Presence::Slim, _, _) | (_, false, Idle::Line | Idle::Hidden) => SizeClass::Slim,
        (_, true, _) if music_line => SizeClass::Slim,
        (_, true, _) if music_title => SizeClass::Music,
        (_, false, Idle::Clock) => SizeClass::Idle,
        _ => SizeClass::Collapsed,
    }
}

/// The size the island takes while closed; `autohide` turns the dodged slim
/// strip (over maximised windows) completely invisible while preserving the
/// normal notch/pill on desktop and non-maximised windows (matching the Dock).
pub fn rest_size_for(presence: Presence, live: bool, idle: Idle, music_line: bool, music_title: bool, _autohide: bool) -> SizeClass {
    rest_size(presence, live, idle, music_line, music_title)
}

/// Whether the island in `size` is not drawn at all: either `autohide` is on
/// while dodged to the top-edge slim strip (e.g. over maximised windows), or
/// idle-hidden when nothing is playing.
pub fn unseen_for(size: SizeClass, live: bool, idle: Idle, autohide: bool) -> bool {
    size == SizeClass::Slim && (autohide || (!live && idle == Idle::Hidden))
}

/// Whether the island in `size` is not drawn at all: nothing is going on
/// (`live`) and that should show nothing. Its window stays where the thin
/// line is, so pointing there opens it.
pub fn unseen(size: SizeClass, live: bool, idle: Idle) -> bool {
    unseen_for(size, live, idle, false)
}

pub fn opens_on_hover(open_on: OpenOn) -> bool {
    open_on == OpenOn::Hover
}

/// An invisible island must never take a click meant for the window below.
pub fn closed_click_through(open_on: OpenOn, has_popup: bool, idle_hidden: bool) -> bool {
    idle_hidden || (!has_popup && opens_on_hover(open_on))
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ToggleDecision {
    Expand,
    Collapse,
    Ignore,
}

pub fn toggle_action(is_open: bool, paused: bool) -> ToggleDecision {
    if paused {
        ToggleDecision::Ignore
    } else if is_open {
        ToggleDecision::Collapse
    } else {
        ToggleDecision::Expand
    }
}

/// Tracks how long the pointer has rested on the closed island.
#[derive(Default)]
pub struct HoverDwell {
    since: Option<u64>,
    fired: bool,
    /// Set after the island closes: the pointer must leave before it can
    /// open again (otherwise a pointer resting on the closed island would
    /// reopen it straight away, over and over).
    blocked: bool,
}

impl HoverDwell {
    /// Feed the pointer state at `now_ms`; returns true once per stay, when
    /// the pointer has been inside for at least `delay_ms`.
    pub fn update(&mut self, inside: bool, now_ms: u64, delay_ms: u32) -> bool {
        if !inside {
            *self = Self::default();
            return false;
        }
        if self.blocked {
            return false;
        }
        let since = *self.since.get_or_insert(now_ms);
        if !self.fired && now_ms - since >= delay_ms as u64 {
            self.fired = true;
            return true;
        }
        false
    }

    pub fn block_until_leave(&mut self) {
        self.blocked = true;
    }
}

/// The area that counts as "on the island" while it is open: its window
/// plus the strip above it up to the monitor's top edge (where the slim line
/// and the screen edge are), so resting there doesn't close it.
pub fn hover_zone(window: RectI, monitor_top: i32) -> RectI {
    RectI { top: monitor_top.min(window.top), ..window }
}

/// The area that counts as "on" the closed island. At the screen's top edge
/// that is the island: the edge stops the pointer on it. Below a bar
/// (`area_top` lower than `monitor_top`) nothing stops it there, and the slim
/// line is a few px tall, so the strip runs from the bar's edge (`clear` px
/// up) to at least `catch` px below the island's top.
pub fn catch_zone(island: RectI, area_top: i32, monitor_top: i32, clear: i32, catch: i32) -> RectI {
    if area_top <= monitor_top {
        return island;
    }
    RectI { top: area_top - clear, bottom: island.bottom.max(area_top + catch), ..island }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn below_a_bar_the_closed_island_catches_the_pointer_in_a_taller_strip() {
        let line = RectI { left: 900, top: 53, right: 1020, bottom: 57 };
        // At the screen's top edge the edge stops the pointer: the island as it is.
        assert_eq!(catch_zone(line, 0, 0, 5, 35), line);
        // Below a bar: from the bar's edge down to `catch` below it.
        assert_eq!(catch_zone(line, 53, 0, 5, 35), RectI { top: 48, bottom: 88, ..line });
        // An island taller than that keeps its own height.
        let tall = RectI { bottom: 120, ..line };
        assert_eq!(catch_zone(tall, 53, 0, 5, 35), RectI { top: 48, ..tall });
    }

    fn cfg(hide: bool, dodge: Dodge) -> IslandCfg {
        IslandCfg { hide_in_fullscreen: hide, dodge, ..IslandCfg::default() }
    }

    #[test]
    fn fullscreen_hides_when_enabled() {
        assert_eq!(presence(true, false, &cfg(true, Dodge::Slim)), Presence::Hidden);
    }

    #[test]
    fn fullscreen_clock_keeps_the_clock_pill_even_when_hidden_in_fullscreen() {
        let c = IslandCfg { hide_in_fullscreen: true, fullscreen_clock: true, dodge: Dodge::Slim, ..IslandCfg::default() };
        assert_eq!(presence(true, false, &c), Presence::FullscreenClock);
        assert_eq!(rest_size(Presence::FullscreenClock, true, Idle::Hidden, true, true), SizeClass::Idle);
        assert!(Presence::FullscreenClock.blocks_island());
        assert!(Presence::Hidden.blocks_island());
        assert!(!Presence::Slim.blocks_island());
        assert!(!Presence::Normal.blocks_island());
    }

    #[test]
    fn fullscreen_without_hide_falls_back_to_dodge() {
        assert_eq!(presence(true, false, &cfg(false, Dodge::Slim)), Presence::Slim);
        assert_eq!(presence(true, false, &cfg(false, Dodge::Off)), Presence::Normal);
    }

    #[test]
    fn with_nothing_going_on_the_empty_pill_goes() {
        assert_eq!(rest_size(Presence::Normal, false, Idle::Clock, false, false), SizeClass::Idle);
        assert_eq!(rest_size(Presence::Normal, false, Idle::Line, false, false), SizeClass::Slim);
        assert_eq!(rest_size(Presence::Normal, false, Idle::Pill, false, false), SizeClass::Collapsed);
        assert_eq!(rest_size(Presence::Normal, true, Idle::Line, false, false), SizeClass::Collapsed);
        assert_eq!(rest_size(Presence::Slim, true, Idle::Clock, false, false), SizeClass::Slim);
    }

    #[test]
    fn hidden_leaves_nothing_on_the_screen_while_nothing_plays() {
        let seen = |presence, live, music_line| !unseen(rest_size(presence, live, Idle::Hidden, music_line, false), live, Idle::Hidden);
        assert!(!seen(Presence::Normal, false, false));
        assert!(!seen(Presence::Slim, false, false), "over a maximised window too");
        // With music on it shows as its other settings say: the pill, or the line.
        assert!(seen(Presence::Normal, true, false));
        assert!(seen(Presence::Slim, true, false), "the thin line over a maximised window");
        assert!(seen(Presence::Normal, true, true), "the thin line while music plays");
        // Open and popups are always drawn, and the plain thin line too.
        assert!(!unseen(SizeClass::Expanded, false, Idle::Hidden) && !unseen(SizeClass::Popup, false, Idle::Hidden));
        assert!(!unseen(SizeClass::Slim, false, Idle::Line));
    }

    #[test]
    fn music_can_keep_the_thin_line() {
        assert_eq!(rest_size(Presence::Normal, true, Idle::Line, true, false), SizeClass::Slim);
        assert_eq!(rest_size(Presence::Normal, true, Idle::Clock, true, false), SizeClass::Slim);
        // Without music the idle choice still decides.
        assert_eq!(rest_size(Presence::Normal, false, Idle::Clock, true, false), SizeClass::Idle);
        assert_eq!(rest_size(Presence::Normal, true, Idle::Line, false, false), SizeClass::Collapsed);
    }

    #[test]
    fn music_can_show_its_title_on_a_wider_closed_island() {
        assert_eq!(rest_size(Presence::Normal, true, Idle::Clock, false, true), SizeClass::Music);
        assert_eq!(rest_size(Presence::Normal, true, Idle::Pill, false, true), SizeClass::Music);
        // The thin line, asked for, still wins; and without music nothing changes.
        assert_eq!(rest_size(Presence::Normal, true, Idle::Clock, true, true), SizeClass::Slim);
        assert_eq!(rest_size(Presence::Normal, false, Idle::Pill, false, true), SizeClass::Collapsed);
        assert_eq!(rest_size(Presence::Slim, true, Idle::Clock, false, true), SizeClass::Slim);
    }

    #[test]
    fn maximized_goes_slim_unless_dodge_off() {
        assert_eq!(presence(false, true, &cfg(true, Dodge::Slim)), Presence::Slim);
        assert_eq!(presence(false, true, &cfg(true, Dodge::Off)), Presence::Normal);
        assert_eq!(presence(false, false, &cfg(true, Dodge::Slim)), Presence::Normal);
    }

    #[test]
    fn pointing_at_the_island_only_opens_it_in_hover_mode() {
        assert!(opens_on_hover(OpenOn::Hover));
        assert!(!opens_on_hover(OpenOn::Click));
    }

    #[test]
    fn only_a_visible_click_target_takes_clicks() {
        for (mode, popup, through) in [
            (OpenOn::Hover, false, true),
            (OpenOn::Hover, true, false),
            (OpenOn::Click, false, false),
            (OpenOn::Click, true, false),
        ] {
            assert_eq!(closed_click_through(mode, popup, false), through);
            assert!(closed_click_through(mode, popup, true), "hidden or paused");
        }
    }

    #[test]
    fn the_key_opens_or_closes_the_island_unless_paused() {
        assert_eq!(toggle_action(false, false), ToggleDecision::Expand);
        assert_eq!(toggle_action(true, false), ToggleDecision::Collapse);
        assert_eq!(toggle_action(false, true), ToggleDecision::Ignore);
        assert_eq!(toggle_action(true, true), ToggleDecision::Ignore);
    }

    #[test]
    fn dwell_fires_once_after_delay_and_resets_on_leave() {
        let mut d = HoverDwell::default();
        assert!(!d.update(true, 1000, 250));
        assert!(!d.update(true, 1200, 250));
        assert!(d.update(true, 1250, 250));
        assert!(!d.update(true, 1400, 250), "fires once per stay");
        assert!(!d.update(false, 1500, 250));
        assert!(!d.update(true, 1600, 250));
        assert!(d.update(true, 1850, 250));
    }

    #[test]
    fn blocked_dwell_needs_a_leave_before_firing_again() {
        let mut d = HoverDwell::default();
        d.block_until_leave();
        assert!(!d.update(true, 0, 0));
        assert!(!d.update(true, 1000, 250), "still blocked while the pointer never left");
        assert!(!d.update(false, 1100, 250));
        assert!(!d.update(true, 1200, 250));
        assert!(d.update(true, 1450, 250));
    }

    #[test]
    fn hover_zone_reaches_the_monitor_top() {
        let w = RectI { left: 600, top: 10, right: 1300, bottom: 335 };
        let z = hover_zone(w, 0);
        assert_eq!(z, RectI { left: 600, top: 0, right: 1300, bottom: 335 });
        assert!(z.contains(900, 3), "pointer on the slim line counts as inside the open island");
    }

    #[test]
    fn autohide_hides_only_over_maximized_windows_while_keeping_desktop_pill() {
        // Desktop / non-maximised window: keeps the normal pill/clock/music.
        let desk = rest_size_for(Presence::Normal, false, Idle::Clock, false, false, true);
        assert_eq!(desk, SizeClass::Idle);
        assert!(!unseen_for(desk, false, Idle::Clock, true));

        let music = rest_size_for(Presence::Normal, true, Idle::Clock, false, true, true);
        assert_eq!(music, SizeClass::Music);
        assert!(!unseen_for(music, true, Idle::Clock, true));

        // Maximised window (Presence::Slim): collapses to Slim and hides completely (0 px).
        let max_idle = rest_size_for(Presence::Slim, false, Idle::Clock, false, false, true);
        assert_eq!(max_idle, SizeClass::Slim);
        assert!(unseen_for(max_idle, false, Idle::Clock, true));

        let max_music = rest_size_for(Presence::Slim, true, Idle::Clock, false, true, true);
        assert_eq!(max_music, SizeClass::Slim);
        assert!(unseen_for(max_music, true, Idle::Clock, true));

        // With autohide off, maximised window still shows the thin line.
        assert!(!unseen_for(max_idle, false, Idle::Clock, false));
    }

    #[test]
    fn zero_delay_fires_immediately() {
        let mut d = HoverDwell::default();
        assert!(d.update(true, 5, 0));
    }
}
