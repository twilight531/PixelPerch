//! Windows' accent colour as the island's accent (`general.windows_accent`).
//!
//! Off by default. When it is on, a theme that doesn't say which accent it
//! wants (the built-in glass and light, and your own themes without an
//! `accent` line) gets Windows' colour. A theme that does say wins.
//!
//! Windows' colour is read from `UISettings` and kept here, like the
//! wallpaper's colours: `parse` only looks at what is kept. The app updates
//! it when Windows says the colours changed.

use std::collections::BTreeSet;
use std::sync::Mutex;

use super::{ACCENT, Config, Rgba, WALLPAPER_THEME};

/// What Windows' accent was when we last looked.
static WINDOWS: Mutex<Option<Rgba>> = Mutex::new(None);

/// Keeps `now` for every config read from now on; whether it is new.
pub fn set(now: Option<Rgba>) -> bool {
    let mut kept = WINDOWS.lock().unwrap_or_else(|e| e.into_inner());
    let new = *kept != now;
    *kept = now;
    new
}

/// Windows' accent colour as it is now (`None` where this PC can't say).
pub fn read() -> Option<Rgba> {
    use windows::UI::ViewManagement::{UIColorType, UISettings};
    let c = UISettings::new().ok()?.GetColorValue(UIColorType::Accent).ok()?;
    Some(Rgba(c.R, c.G, c.B, 0xFF))
}

/// What is kept, looking once if nothing is yet.
fn kept() -> Option<Rgba> {
    let mut kept = WINDOWS.lock().unwrap_or_else(|e| e.into_inner());
    if kept.is_none() {
        *kept = read();
    }
    *kept
}

/// Which themes the config file names, and which of those give an `accent`.
pub fn named_in(text: &str) -> (BTreeSet<String>, BTreeSet<String>) {
    let table: toml::Table = toml::from_str(text).unwrap_or_default();
    let Some(themes) = table.get("themes").and_then(|t| t.as_table()) else { return Default::default() };
    let all = themes.keys().cloned().collect();
    let with_accent = themes.iter().filter(|(_, t)| t.get("accent").is_some()).map(|(n, _)| n.clone()).collect();
    (all, with_accent)
}

/// Parses a `"#RRGGBB"` or `"RRGGBB"` hex colour string.
pub fn parse_hex_rgb(s: &str) -> Option<Rgba> {
    let hex = s.trim().trim_start_matches('#');
    if hex.len() != 6 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
    let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
    let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
    Some(Rgba(r, g, b, 0xFF))
}

/// Formats `c` as `"#RRGGBB"`.
pub fn format_hex_rgb(c: Rgba) -> String {
    format!("#{:02X}{:02X}{:02X}", c.0, c.1, c.2)
}

/// Converts HSV (`h` in 0..360, `s` & `v` in 0..=1) to opaque `Rgba`.
pub fn hsv_to_rgb(h: f32, s: f32, v: f32) -> Rgba {
    let h = h.rem_euclid(360.0);
    let c = v * s;
    let x = c * (1.0 - ((h / 60.0) % 2.0 - 1.0).abs());
    let m = v - c;
    let (r, g, b) = match (h / 60.0).floor() as i32 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    Rgba(((r + m) * 255.0).round() as u8, ((g + m) * 255.0).round() as u8, ((b + m) * 255.0).round() as u8, 0xFF)
}

/// Extracts approximate hue (`0..360`) from `c`.
pub fn rgb_to_hue(c: Rgba) -> f32 {
    let (r, g, b) = (f32::from(c.0) / 255.0, f32::from(c.1) / 255.0, f32::from(c.2) / 255.0);
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let d = max - min;
    if d < 1e-5 {
        return 0.0;
    }
    let h = if (max - r).abs() < 1e-5 {
        60.0 * (((g - b) / d) % 6.0)
    } else if (max - g).abs() < 1e-5 {
        60.0 * ((b - r) / d + 2.0)
    } else {
        60.0 * ((r - g) / d + 4.0)
    };
    h.rem_euclid(360.0)
}

/// Gives themes the custom palette accent (`general.accent_color`) if set,
/// otherwise Windows' accent colour (`general.windows_accent`), adjusted so
/// it stays readable on both light and dark backgrounds.
pub fn apply(cfg: &mut Config, text: &str) {
    let custom = parse_hex_rgb(&cfg.general.accent_color);
    let chosen_base = match custom {
        Some(c) => Some((c, true)),
        None if cfg.general.windows_accent => kept().map(|c| (c, false)),
        None => None,
    };
    let Some((base, is_custom)) = chosen_base else { return };
    let (own, own_accent) = named_in(text);
    for (name, theme) in cfg.themes.iter_mut() {
        // Wallpaper derives its accent from the desktop picture; user-defined
        // themes with an explicit `accent` line keep their own.
        if own_accent.contains(name) || name == WALLPAPER_THEME {
            continue;
        }
        // Custom palette applies to all built-in themes (including `system`,
        // `glass`, `light`, `ocean`, etc.); Windows accent applies to neutral ones.
        let chooses_own = !is_custom && !own.contains(name) && theme.accent != ACCENT;
        if !chooses_own {
            theme.accent = readable_on(base, theme.tint);
        }
    }
}

/// How bright a colour looks to the eye, 0 (black) to 1 (white).
fn luminance(c: Rgba) -> f32 {
    let lin = |v: u8| {
        let v = f32::from(v) / 255.0;
        if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
    };
    0.2126 * lin(c.0) + 0.7152 * lin(c.1) + 0.0722 * lin(c.2)
}

/// `a` moved `t` (0 to 1) of the way to `b`.
fn mix(a: Rgba, b: Rgba, t: f32) -> Rgba {
    let m = |x: u8, y: u8| (f32::from(x) + (f32::from(y) - f32::from(x)) * t).round() as u8;
    Rgba(m(a.0, b.0), m(a.1, b.1), m(a.2, b.2), 0xFF)
}

/// The least brightness an accent needs for the dark ink drawn on it (badges,
/// the update pill, a switch's knob) to read: a contrast of about 3 to 1.
const MIN_FOR_INK: f32 = 0.136;
/// The contrast words in the accent need against the island.
const TEXT_CONTRAST: f32 = 4.5;

/// `accent`, made lighter or darker until it reads on `bg` (the theme's
/// tint) and still carries dark ink: a very dark accent on dark glass, or a
/// very light one on the light theme, would vanish. The hue stays.
pub fn readable_on(accent: Rgba, bg: Rgba) -> Rgba {
    let bg_l = luminance(bg);
    let (lo, hi) = if bg_l < 0.4 {
        ((TEXT_CONTRAST * (bg_l + 0.05) - 0.05).max(MIN_FOR_INK), 1.0)
    } else {
        (MIN_FOR_INK, ((bg_l + 0.05) / TEXT_CONTRAST - 0.05).max(MIN_FOR_INK))
    };
    let white = Rgba(0xFF, 0xFF, 0xFF, 0xFF);
    let black = Rgba(0, 0, 0, 0xFF);
    let l = luminance(accent);
    let (toward, ok): (Rgba, fn(f32, f32, f32) -> bool) = if l < lo {
        (white, |now, lo, _| now >= lo)
    } else if l > hi {
        (black, |now, _, hi| now <= hi)
    } else {
        return Rgba(accent.0, accent.1, accent.2, 0xFF);
    };
    (1..=50).map(|i| mix(accent, toward, i as f32 / 50.0)).find(|c| ok(luminance(*c), lo, hi)).unwrap_or(toward)
}

#[cfg(test)]
mod tests {
    use super::super::INK;
    use super::*;
    use crate::config::parse;

    fn contrast(a: Rgba, b: Rgba) -> f32 {
        let (x, y) = (luminance(a) + 0.05, luminance(b) + 0.05);
        x.max(y) / x.min(y)
    }

    /// The kept colour is shared by the whole test run.
    static LOCK: Mutex<()> = Mutex::new(());

    const DARK: Rgba = Rgba(0x1C, 0x1C, 0x1E, 0xB8);
    const LIGHT: Rgba = Rgba(0xF2, 0xF2, 0xF7, 0xB3);

    #[test]
    fn a_colour_that_already_reads_is_left_alone() {
        assert_eq!(readable_on(Rgba(0x4C, 0xC2, 0xFF, 0xFF), DARK), Rgba(0x4C, 0xC2, 0xFF, 0xFF));
    }

    #[test]
    fn a_very_dark_accent_is_lightened_on_dark_glass() {
        let navy = Rgba(0x00, 0x18, 0x40, 0xFF);
        let out = readable_on(navy, DARK);
        assert!(contrast(out, DARK) >= TEXT_CONTRAST - 0.05, "{out:?}");
        // Still bluish.
        assert!(out.2 > out.0);
    }

    #[test]
    fn a_very_light_accent_is_darkened_on_the_light_theme() {
        let yellow = Rgba(0xFF, 0xF2, 0x7A, 0xFF);
        let out = readable_on(yellow, LIGHT);
        assert!(contrast(out, LIGHT) >= TEXT_CONTRAST - 0.05, "{out:?}");
        // The dark ink drawn on the accent still reads.
        assert!(contrast(out, INK) >= 2.9, "{out:?}");
    }

    #[test]
    fn a_black_accent_gets_light_enough_for_ink_on_the_light_theme() {
        let out = readable_on(Rgba(0, 0, 0, 0xFF), LIGHT);
        assert!(contrast(out, INK) >= 2.9 && contrast(out, LIGHT) >= 4.0, "{out:?}");
    }

    #[test]
    fn every_extreme_reads_on_every_built_in_background() {
        let backgrounds = [DARK, LIGHT, Rgba(0, 0, 0, 0xFF), Rgba(0x2B, 0x2B, 0x2E, 0xFF), Rgba(0x0B, 0x25, 0x3B, 0xB8)];
        for bg in backgrounds {
            for c in [Rgba(0, 0, 0, 0xFF), Rgba(0xFF, 0xFF, 0xFF, 0xFF), Rgba(0xFF, 0xFF, 0, 0xFF), Rgba(0, 0, 0xA0, 0xFF), Rgba(0x80, 0x80, 0x80, 0xFF)] {
                let out = readable_on(c, bg);
                assert!(contrast(out, bg) >= 3.9, "{c:?} on {bg:?} gave {out:?}");
            }
        }
    }

    #[test]
    fn windows_colour_goes_to_themes_that_do_not_choose_one() {
        let _held = LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let win = Rgba(0xD8, 0x3B, 0x01, 0xFF);
        set(Some(win));
        let text = "[general]\nwindows_accent = true\n[themes.mine]\ntint = \"#101010\"\n[themes.picked]\naccent = \"#112233\"\n";
        let cfg = parse(text).unwrap();
        let accent = |n: &str| cfg.themes[n].accent;
        // The ones that don't choose follow Windows (made readable on their tint).
        for n in ["glass", "light", "mine"] {
            assert_eq!(accent(n), readable_on(win, cfg.themes[n].tint), "{n}");
        }
        // A theme's own colour wins, in the file or built in.
        assert_eq!(accent("picked"), Rgba(0x11, 0x22, 0x33, 0xFF));
        for n in ["ocean", "forest", "sunset", "rose", "violet", "mono"] {
            assert_ne!(accent(n), readable_on(win, cfg.themes[n].tint), "{n}");
        }
        // Off, nothing changes.
        let off = parse("[themes.mine]\ntint = \"#101010\"\n").unwrap();
        assert_eq!(off.themes["mine"].accent, ACCENT);
        assert_eq!(off.themes["glass"].accent, ACCENT);
        // It follows a change made in Windows.
        assert!(set(Some(Rgba(0, 0x78, 0xD4, 0xFF))));
        assert!(!set(Some(Rgba(0, 0x78, 0xD4, 0xFF))));
        let cfg = parse(text).unwrap();
        assert_eq!(cfg.themes["glass"].accent, readable_on(Rgba(0, 0x78, 0xD4, 0xFF), cfg.themes["glass"].tint));
    }

    #[test]
    fn the_wallpaper_theme_keeps_the_pictures_colour() {
        let _held = LOCK.lock().unwrap_or_else(|e| e.into_inner());
        set(Some(Rgba(0xD8, 0x3B, 0x01, 0xFF)));
        let cfg = parse("[general]\nwindows_accent = true\n").unwrap();
        assert_ne!(cfg.themes[WALLPAPER_THEME].accent, readable_on(Rgba(0xD8, 0x3B, 0x01, 0xFF), cfg.themes[WALLPAPER_THEME].tint));
    }

    /// Reads this PC's accent: it must be an opaque colour.
    #[test]
    #[ignore = "asks Windows for its accent colour"]
    fn this_pc_has_an_accent() {
        let c = read().expect("Windows says its accent");
        assert_eq!(c.3, 0xFF);
    }
}
