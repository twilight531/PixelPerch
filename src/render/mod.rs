pub mod acrylic;
pub mod adaptive;
pub mod device;
pub mod image;
pub mod island;
pub mod lost;
pub mod shoulder;

use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
use windows::core::w;

use crate::config::Rgba;

/// Tint opacity for glass when Windows draws no blur behind it.
const GLASS_NO_BLUR_ALPHA: u8 = 0xAC;

/// Windows' "Transparency effects" switch (Settings > Personalisation >
/// Colours). When it is off, Windows draws every blur as a flat colour.
pub fn transparency_enabled() -> bool {
    let mut v = 1u32;
    let mut len = size_of::<u32>() as u32;
    let r = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize"),
            w!("EnableTransparency"),
            RRF_RT_REG_DWORD,
            None,
            Some((&mut v as *mut u32).cast()),
            Some(&mut len),
        )
    };
    r.is_err() || v != 0
}

/// Windows' system light/dark theme switch (`SystemUsesLightTheme`, falling back
/// to `AppsUseLightTheme`). Returns `true` in Light mode, `false` in Dark mode.
pub fn system_light_mode() -> bool {
    let read = |name| {
        let mut v = 0u32;
        let mut len = size_of::<u32>() as u32;
        let r = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                w!(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize"),
                name,
                RRF_RT_REG_DWORD,
                None,
                Some((&mut v as *mut u32).cast()),
                Some(&mut len),
            )
        };
        r.is_ok().then_some(v != 0)
    };
    read(w!("SystemUsesLightTheme")).or_else(|| read(w!("AppsUseLightTheme"))).unwrap_or(false)
}

/// Whether Windows blurs what is behind a window of ours. It takes the
/// transparency effects and Windows 11, which draws that blur; Windows 10
/// draws none, whatever its settings say.
pub fn blur_behind() -> bool {
    blur_behind_on(transparency_enabled(), crate::winver::build())
}

fn blur_behind_on(transparency: bool, build: u32) -> bool {
    transparency && build >= crate::winver::WINDOWS_11
}

/// The glass tint to use. With Windows' transparency effects off there is no
/// blur behind it, nor on Windows 10, so the tint gets denser to keep text
/// readable, unless the user chose how dense it is.
pub fn glass_tint(tint: Rgba, as_is: bool) -> Rgba {
    if as_is { tint } else { Rgba(tint.0, tint.1, tint.2, tint.3.max(GLASS_NO_BLUR_ALPHA)) }
}

/// How far the island's tint leans towards the music's colour.
const MUSIC_MIX: f32 = 0.45;

/// The island's tint while music plays: leaning towards the music's colour,
/// just as see-through as `base`.
pub fn music_tint(base: Rgba, music: Rgba) -> Rgba {
    let mix = |a: u8, b: u8| (a as f32 + (b as f32 - a as f32) * MUSIC_MIX).round() as u8;
    Rgba(mix(base.0, music.0), mix(base.1, music.1), mix(base.2, music.2), base.3)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_windows_11_blurs_and_only_with_transparency_on() {
        assert!(blur_behind_on(true, 22000) && blur_behind_on(true, 26100));
        assert!(!blur_behind_on(true, 19044), "Windows 10 draws no blur behind a window of ours, whatever its settings say");
        assert!(!blur_behind_on(false, 22631));
    }

    #[test]
    fn music_leans_the_tint_towards_its_colour_and_keeps_the_glass() {
        let base = Rgba(0x10, 0x10, 0x10, 0x99);
        let red = Rgba(0xF0, 0x20, 0x20, 0xFF);
        let t = music_tint(base, red);
        assert_eq!(t.3, base.3, "as see-through as before");
        assert!(t.0 > base.0 && t.0 < red.0 && t.1 > base.1 && t.1 < red.1 && t.2 > base.2 && t.2 < red.2, "{t:?}");
        // Red stays the strongest.
        assert!(t.0 > t.1 && t.0 > t.2);
        // White music (no picture) gives a light grey, never pure white.
        let w = music_tint(base, Rgba(0xFF, 0xFF, 0xFF, 0xFF));
        assert!(w.0 < 0xA0 && w.0 == w.1 && w.1 == w.2, "{w:?}");
    }

    #[test]
    fn tint_gets_denser_without_blur() {
        let t = Rgba(0x1C, 0x1C, 0x1E, 0x99);
        assert_eq!(glass_tint(t, true), t);
        assert_eq!(glass_tint(t, false), Rgba(0x1C, 0x1C, 0x1E, GLASS_NO_BLUR_ALPHA));
        assert_eq!(glass_tint(Rgba(1, 2, 3, 0xFF), false).3, 0xFF);
    }
}
pub mod picture;
