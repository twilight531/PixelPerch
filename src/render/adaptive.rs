//! Adaptive backdrop immersion engine (Scheme D):
//! - Samples true background luminance (`Rec.709` perceptual luma + local std-dev)
//!   via an uncontaminated 3 px outer-perimeter ring around visible glass surfaces,
//!   or direct interior sampling immediately before a hidden surface appears.
//! - Runs all GDI `StretchBlt` readbacks on a dedicated background worker thread
//!   with a reusable `HDC` + `DIBSection` (0 ms on the UI thread, 0% CPU when hidden).
//! - Applies Schmitt-trigger hysteresis (`0.44` / `0.56`) on composited luminance
//!   `L_eff = L_bg * (1 - alpha) + L_tint * alpha` and a 3-tier quantized feather-light
//!   mid-gray / busy-wallpaper contrast veil (`0%` on pure dark/light, `8.5%` / `13.5%`
//!   only in the ambiguous mid-gray band when `opacity < 15%`).

use std::collections::HashMap;
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, COLORONCOLOR, CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS, DeleteDC, DeleteObject, GdiFlush, GetDC,
    HBITMAP, HDC, HGDIOBJ, ReleaseDC, SRCCOPY, SelectObject, SetStretchBltMode, StretchBlt,
};

use crate::config::{Backdrop, Rgba, Theme};
use crate::events::{AppEvent, EventSender};
use crate::layout::RectI;
use crate::taskbar::geometry::Side;

/// Background polling cadence while at least one surface is visible.
const POLL_INTERVAL: Duration = Duration::from_millis(350);
/// Minimum spacing between two consecutive worker sweeps during event bursts.
const MIN_GAP: Duration = Duration::from_millis(75);
/// Reusable DIB dimensions on the worker thread.
const DIB_W: i32 = 32;
const DIB_H: i32 = 4;
/// Distance outside the glass boundary (px) and strip thickness (px) for the probe line.
const RING_GAP_PX: i32 = 4;
const RING_THICK_PX: i32 = 1;

/// Default Apple System Blue pair (dark bg / light bg).
const ACCENT_DARK: Rgba = Rgba(0x0A, 0x84, 0xFF, 0xFF);
const ACCENT_LIGHT: Rgba = Rgba(0x00, 0x7A, 0xFF, 0xFF);
const WHITE: Rgba = Rgba(0xFF, 0xFF, 0xFF, 0xFF);
const WHITE_DIM: Rgba = Rgba(0xFF, 0xFF, 0xFF, 0x99);
const INK: Rgba = Rgba(0x1C, 0x1C, 0x1E, 0xFF);
const INK_DIM: Rgba = Rgba(0x1C, 0x1C, 0x1E, 0x99);

/// Which glass surface a tone belongs to.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum SurfaceId {
    Island,
    Dock(String),
}

/// Perceived background brightness behind the glass.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Polarity {
    /// Dark background -> light ink (`#FFFFFF`) + restrained bright rim.
    DarkBg,
    /// Light background -> dark ink (`#1C1C1E`) + soft dark hairline rim.
    LightBg,
}

/// Quantized feather-light contrast safety veil for mid-gray / busy backdrops
/// when the user's configured opacity is below ~15%.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum VeilTier {
    /// Pure dark or pure light backdrop: 0% extra veil (preserves crystal glass).
    None,
    /// Mildly ambiguous mid-gray / textured backdrop (~8.5% frosted veil).
    Soft,
    /// Center mid-gray or high-variance busy backdrop (~13.5% frosted veil).
    Medium,
}

impl VeilTier {
    pub fn alpha(self) -> u8 {
        match self {
            VeilTier::None => 0,
            VeilTier::Soft => 22,
            VeilTier::Medium => 34,
        }
    }
}

/// Complete resolved adaptive surface state; UI only redraws when this changes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct SurfaceTone {
    pub polarity: Polarity,
    pub veil: VeilTier,
}

/// Raw background pixel statistics from one sampling pass.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SampleStats {
    /// Mean perceptual Rec.709 luminance in `0.0..=1.0`.
    pub luma: f32,
    /// Local luminance standard deviation in `0.0..=0.5`.
    pub std_dev: f32,
}

/// One visible surface registered with the background sampler.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SampleTarget {
    pub id: SurfaceId,
    /// Visible glass bounds in virtual screen physical px.
    pub rect: RectI,
    /// Monitor bounds in virtual screen physical px.
    pub monitor: RectI,
    /// Screen edge for Docks (`None` for the top Dynamic Island).
    pub side: Option<Side>,
}

/// Perceptual sRGB Rec.709 luma (`0.0..=1.0`, middle gray `#808080` ≈ `0.50`).
pub fn srgb_luma(c: Rgba) -> f32 {
    (0.2126 * f32::from(c.0) + 0.7152 * f32::from(c.1) + 0.0722 * f32::from(c.2)) / 255.0
}

/// Effective composited brightness behind text: `L_bg * (1 - alpha) + L_tint * alpha`.
/// At `0%` opacity this is 100% the live background; at `100%` it is 100% the theme tint.
pub fn effective_luma(bg_luma: f32, tint: Rgba, solid: bool) -> f32 {
    let alpha = if solid { 1.0 } else { f32::from(tint.3) / 255.0 };
    (bg_luma.clamp(0.0, 1.0) * (1.0 - alpha) + srgb_luma(tint) * alpha).clamp(0.0, 1.0)
}

/// Computes the next `SurfaceTone` using Schmitt-trigger hysteresis so mid-gray
/// or dynamic scenes never flicker between polarities or veil tiers.
pub fn next_tone(prev: Option<SurfaceTone>, stats: SampleStats, base: &Theme) -> SurfaceTone {
    let solid = base.backdrop == Backdrop::Solid;
    let l_eff = effective_luma(stats.luma, base.tint, solid);

    let polarity = match prev.map(|p| p.polarity) {
        Some(Polarity::DarkBg) => {
            if l_eff > 0.56 { Polarity::LightBg } else { Polarity::DarkBg }
        }
        Some(Polarity::LightBg) => {
            if l_eff < 0.44 { Polarity::DarkBg } else { Polarity::LightBg }
        }
        None => {
            if l_eff >= 0.50 { Polarity::LightBg } else { Polarity::DarkBg }
        }
    };

    // Only engage the feather-light contrast safety veil when glass opacity < ~15%.
    let veil = if solid || base.tint.3 >= 38 {
        VeilTier::None
    } else {
        // Pure dark (<= 0.28) and pure light (>= 0.72) produce mid == 0.0 (zero veil).
        let mid = (1.0 - (l_eff - 0.50).abs() / 0.22).clamp(0.0, 1.0);
        // High-contrast busy wallpapers/windows (std_dev > 0.14) also receive subtle help.
        let busy = ((stats.std_dev - 0.14) / 0.18).clamp(0.0, 1.0);
        let strength = mid.max(busy * 0.85);
        match prev.map(|p| p.veil).unwrap_or(VeilTier::None) {
            VeilTier::None => {
                if strength >= 0.68 {
                    VeilTier::Medium
                } else if strength >= 0.34 {
                    VeilTier::Soft
                } else {
                    VeilTier::None
                }
            }
            VeilTier::Soft => {
                if strength >= 0.72 {
                    VeilTier::Medium
                } else if strength <= 0.24 {
                    VeilTier::None
                } else {
                    VeilTier::Soft
                }
            }
            VeilTier::Medium => {
                if strength <= 0.24 {
                    VeilTier::None
                } else if strength <= 0.58 {
                    VeilTier::Soft
                } else {
                    VeilTier::Medium
                }
            }
        }
    };

    SurfaceTone { polarity, veil }
}

/// Adapts `base` theme's ink, default accent, and optional mid-gray safety veil
/// to match `tone` while preserving user opacity and custom accent colors.
pub fn adapt_theme(base: &Theme, tone: SurfaceTone, adaptive_accent: bool) -> Theme {
    let mut out = base.clone();
    let veil_a = tone.veil.alpha();
    match tone.polarity {
        Polarity::DarkBg => {
            out.text = WHITE;
            out.subtext = WHITE_DIM;
            if adaptive_accent && out.accent == ACCENT_LIGHT {
                out.accent = ACCENT_DARK;
            }
            if out.backdrop == Backdrop::Glass {
                if veil_a > out.tint.3 {
                    out.tint = Rgba(0x14, 0x14, 0x16, veil_a);
                } else if out.tint.3 == 0 {
                    out.tint = Rgba(0x1C, 0x1C, 0x1E, 0);
                }
            }
        }
        Polarity::LightBg => {
            out.text = INK;
            out.subtext = INK_DIM;
            if adaptive_accent && out.accent == ACCENT_DARK {
                out.accent = ACCENT_LIGHT;
            }
            if out.backdrop == Backdrop::Glass {
                if veil_a > out.tint.3 {
                    out.tint = Rgba(0xF8, 0xF8, 0xFA, veil_a);
                } else if out.tint.3 == 0 {
                    out.tint = Rgba(0xF5, 0xF5, 0xF7, 0);
                }
            }
        }
    }
    out
}

/// Computes a single full-span `1 px` sampling strip placed `4 px` outside the
/// surface's inward edge (clamped within `monitor`). Using one strip per surface
/// cuts DWM `GetDC(None)` readbacks by 3x while completely avoiding our own
/// DirectComposition pixels.
pub fn ring_strips(rect: RectI, monitor: RectI, side: Option<Side>) -> Vec<RectI> {
    let clamp = |r: RectI| -> Option<RectI> {
        let c = RectI {
            left: r.left.max(monitor.left),
            top: r.top.max(monitor.top),
            right: r.right.min(monitor.right),
            bottom: r.bottom.min(monitor.bottom),
        };
        (c.width() > 0 && c.height() > 0).then_some(c)
    };
    let top = RectI { left: rect.left, top: rect.top - RING_GAP_PX - RING_THICK_PX, right: rect.right, bottom: rect.top - RING_GAP_PX };
    let bottom = RectI { left: rect.left, top: rect.bottom + RING_GAP_PX, right: rect.right, bottom: rect.bottom + RING_GAP_PX + RING_THICK_PX };
    let left = RectI { left: rect.left - RING_GAP_PX - RING_THICK_PX, top: rect.top, right: rect.left - RING_GAP_PX, bottom: rect.bottom };
    let right = RectI { left: rect.right + RING_GAP_PX, top: rect.top, right: rect.right + RING_GAP_PX + RING_THICK_PX, bottom: rect.bottom };

    let candidates = match side {
        Some(Side::Bottom) => [top, left, right],
        Some(Side::Top) | None => [bottom, left, right],
        Some(Side::Left) => [right, top, bottom],
        Some(Side::Right) => [left, top, bottom],
    };
    candidates.into_iter().filter_map(clamp).take(1).collect()
}

/// Reusable GDI `HDC` + `DIBSection` probe (lives strictly on one thread).
struct GdiProbe {
    mem_dc: HDC,
    bmp: HBITMAP,
    old: HGDIOBJ,
    bits: *const u8,
}

impl GdiProbe {
    fn new() -> Option<Self> {
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: DIB_W,
                biHeight: -DIB_H,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        unsafe {
            let screen = GetDC(None);
            let mem_dc = CreateCompatibleDC(Some(screen));
            ReleaseDC(None, screen);
            if mem_dc.is_invalid() {
                return None;
            }
            let mut bits = std::ptr::null_mut();
            let Ok(bmp) = CreateDIBSection(Some(mem_dc), &info, DIB_RGB_COLORS, &mut bits, None, 0) else {
                let _ = DeleteDC(mem_dc);
                return None;
            };
            let old = SelectObject(mem_dc, bmp.into());
            let _ = SetStretchBltMode(mem_dc, COLORONCOLOR);
            Some(Self { mem_dc, bmp, old, bits: bits.cast::<u8>() })
        }
    }

    fn sample_strips(&mut self, screen: HDC, strips: &[RectI]) -> Option<SampleStats> {
        let mut weighted_sum = 0.0_f64;
        let mut weighted_sq = 0.0_f64;
        let mut total_w = 0.0_f64;

        for &s in strips {
            let (sw, sh) = (s.width(), s.height());
            if sw <= 0 || sh <= 0 {
                continue;
            }
            let (dw, dh) = if sw >= sh { (DIB_W.min(sw), 1) } else { (1, DIB_H.min(sh)) };
            let ok = unsafe {
                let r = StretchBlt(self.mem_dc, 0, 0, dw, dh, Some(screen), s.left, s.top, sw, sh, SRCCOPY);
                let _ = GdiFlush();
                r.as_bool()
            };
            if !ok {
                continue;
            }
            // Weight each sample pixel proportionally to the real screen area it represents.
            let area_per_px = (sw as f64 * sh as f64) / (dw as f64 * dh as f64);
            let row_bytes = (DIB_W as usize) * 4;
            for y in 0..dh as usize {
                for x in 0..dw as usize {
                    let off = y * row_bytes + x * 4;
                    let (b, g, r) = unsafe { (*self.bits.add(off), *self.bits.add(off + 1), *self.bits.add(off + 2)) };
                    let l = f64::from(srgb_luma(Rgba(r, g, b, 255)));
                    weighted_sum += l * area_per_px;
                    weighted_sq += l * l * area_per_px;
                    total_w += area_per_px;
                }
            }
        }

        if total_w <= 0.0 {
            return None;
        }
        let mean = weighted_sum / total_w;
        let var = (weighted_sq / total_w - mean * mean).max(0.0);
        Some(SampleStats { luma: mean as f32, std_dev: var.sqrt() as f32 })
    }

    fn sample_interior(&mut self, screen: HDC, rect: RectI) -> Option<SampleStats> {
        let (sw, sh) = (rect.width(), rect.height());
        if sw <= 0 || sh <= 0 {
            return None;
        }
        let (dw, dh) = (DIB_W.min(sw).min(16), DIB_H.min(sh));
        let ok = unsafe {
            let r = StretchBlt(self.mem_dc, 0, 0, dw, dh, Some(screen), rect.left, rect.top, sw, sh, SRCCOPY);
            let _ = GdiFlush();
            r.as_bool()
        };
        if !ok {
            return None;
        }
        let mut sum = 0.0_f64;
        let mut sq = 0.0_f64;
        let count = (dw * dh) as f64;
        let row_bytes = (DIB_W as usize) * 4;
        for y in 0..dh as usize {
            for x in 0..dw as usize {
                let off = y * row_bytes + x * 4;
                let (b, g, r) = unsafe { (*self.bits.add(off), *self.bits.add(off + 1), *self.bits.add(off + 2)) };
                let l = f64::from(srgb_luma(Rgba(r, g, b, 255)));
                sum += l;
                sq += l * l;
            }
        }
        let mean = sum / count;
        let var = (sq / count - mean * mean).max(0.0);
        Some(SampleStats { luma: mean as f32, std_dev: var.sqrt() as f32 })
    }
}

impl Drop for GdiProbe {
    fn drop(&mut self) {
        unsafe {
            let _ = SelectObject(self.mem_dc, self.old);
            let _ = DeleteObject(self.bmp.into());
            let _ = DeleteDC(self.mem_dc);
        }
    }
}

/// Fast one-shot interior sample right *before* a hidden Dock, Flyout, Menu,
/// Preview, or Tooltip becomes visible (zero self-contamination).
pub fn sample_pre_show(rect: RectI, base: &Theme, fallback: Option<SurfaceTone>) -> SurfaceTone {
    let default_tone = fallback.unwrap_or(SurfaceTone {
        polarity: if base.is_light_surface() { Polarity::LightBg } else { Polarity::DarkBg },
        veil: VeilTier::None,
    });
    if rect.width() <= 0 || rect.height() <= 0 {
        return default_tone;
    }
    let Some(mut probe) = GdiProbe::new() else { return default_tone };
    let stats = unsafe {
        let screen = GetDC(None);
        let s = if !screen.is_invalid() { probe.sample_interior(screen, rect) } else { None };
        ReleaseDC(None, screen);
        s
    };
    stats.map_or(default_tone, |st| next_tone(fallback, st, base))
}

struct SharedState {
    enabled: bool,
    base: Theme,
    island: Option<SampleTarget>,
    docks: Vec<SampleTarget>,
    tones: HashMap<SurfaceId, SurfaceTone>,
    nudged: bool,
    stop: bool,
}

struct SamplerHub {
    state: Mutex<SharedState>,
    cv: Condvar,
}

static HUB: Mutex<Option<Arc<SamplerHub>>> = Mutex::new(None);

/// Guard owned by `App`; stops and joins the background sampler thread on Drop.
pub struct SamplerGuard {
    hub: Arc<SamplerHub>,
    handle: Option<JoinHandle<()>>,
}

impl Drop for SamplerGuard {
    fn drop(&mut self) {
        if let Ok(mut g) = HUB.lock() {
            *g = None;
        }
        if let Ok(mut st) = self.hub.state.lock() {
            st.stop = true;
            self.hub.cv.notify_all();
        }
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

/// Starts the background adaptive backdrop sampler worker thread.
pub fn start(tx: EventSender, base: Theme, enabled: bool) -> SamplerGuard {
    let hub = Arc::new(SamplerHub {
        state: Mutex::new(SharedState {
            enabled,
            base,
            island: None,
            docks: Vec::new(),
            tones: HashMap::new(),
            nudged: false,
            stop: false,
        }),
        cv: Condvar::new(),
    });
    if let Ok(mut g) = HUB.lock() {
        *g = Some(hub.clone());
    }
    let worker_hub = hub.clone();
    let handle = thread::Builder::new()
        .name("backdrop-sampler".into())
        .spawn(move || worker_loop(worker_hub, tx))
        .ok();
    SamplerGuard { hub, handle }
}

fn with_hub(f: impl FnOnce(&mut SharedState, &Condvar)) {
    let hub = HUB.lock().ok().and_then(|g| g.clone());
    if let Some(hub) = hub
        && let Ok(mut st) = hub.state.lock()
    {
        f(&mut st, &hub.cv);
    }
}

pub fn set_enabled(enabled: bool) {
    with_hub(|st, cv| {
        if st.enabled != enabled {
            st.enabled = enabled;
            if !enabled {
                st.tones.clear();
            } else {
                st.nudged = true;
            }
            cv.notify_one();
        }
    });
}

pub fn set_base_theme(base: Theme) {
    with_hub(|st, cv| {
        if st.base != base {
            st.base = base;
            // Re-evaluate against the new base opacity / tint on next sweep.
            st.tones.clear();
            st.nudged = true;
            cv.notify_one();
        }
    });
}

pub fn set_island_target(target: Option<SampleTarget>) {
    with_hub(|st, cv| {
        if st.island != target {
            let wake = target.is_some();
            st.island = target;
            if wake {
                st.nudged = true;
            }
            cv.notify_one();
        }
    });
}

pub fn set_dock_targets(targets: Vec<SampleTarget>) {
    with_hub(|st, cv| {
        if st.docks != targets {
            let wake = !targets.is_empty();
            st.docks = targets;
            if wake {
                st.nudged = true;
            }
            cv.notify_one();
        }
    });
}

/// Seeds a surface's latest tone (e.g. after a pre-show sample) so the worker
/// stays in sync with hysteresis without emitting a redundant redraw event.
pub fn seed_tone(id: SurfaceId, tone: SurfaceTone) {
    with_hub(|st, _| {
        st.tones.insert(id, tone);
    });
}

/// Wakes the background sampler immediately (foreground change, window move, etc.).
pub fn nudge() {
    with_hub(|st, cv| {
        if st.enabled && (st.island.is_some() || !st.docks.is_empty()) {
            st.nudged = true;
            cv.notify_one();
        }
    });
}

fn worker_loop(hub: Arc<SamplerHub>, tx: EventSender) {
    let Some(mut probe) = GdiProbe::new() else {
        crate::log::debug("adaptive: GdiProbe init failed");
        return;
    };
    let mut last_sweep = Instant::now() - POLL_INTERVAL;

    loop {
        let (targets, base, prev_tones) = {
            let mut st = match hub.state.lock() {
                Ok(g) => g,
                Err(_) => return,
            };
            loop {
                if st.stop {
                    return;
                }
                let active = st.enabled && (st.island.is_some() || !st.docks.is_empty());
                if !active {
                    st = match hub.cv.wait(st) {
                        Ok(g) => g,
                        Err(_) => return,
                    };
                    continue;
                }
                let elapsed = last_sweep.elapsed();
                if st.nudged {
                    if elapsed < MIN_GAP {
                        let wait = MIN_GAP - elapsed;
                        st = match hub.cv.wait_timeout(st, wait) {
                            Ok((g, _)) => g,
                            Err(_) => return,
                        };
                        continue;
                    }
                    st.nudged = false;
                    break;
                }
                if elapsed >= POLL_INTERVAL {
                    break;
                }
                let wait = POLL_INTERVAL - elapsed;
                st = match hub.cv.wait_timeout(st, wait) {
                    Ok((g, _)) => g,
                    Err(_) => return,
                };
            }

            let mut list = Vec::with_capacity(1 + st.docks.len());
            if let Some(t) = &st.island {
                list.push(t.clone());
            }
            list.extend(st.docks.iter().cloned());
            (list, st.base.clone(), st.tones.clone())
        };

        last_sweep = Instant::now();
        let mut updates: Vec<(SurfaceId, SurfaceTone)> = Vec::new();
        unsafe {
            let screen = GetDC(None);
            if !screen.is_invalid() {
                for target in &targets {
                    let strips = ring_strips(target.rect, target.monitor, target.side);
                    if let Some(stats) = probe.sample_strips(screen, &strips) {
                        let prev = prev_tones.get(&target.id).copied();
                        let next = next_tone(prev, stats, &base);
                        if prev != Some(next) {
                            updates.push((target.id.clone(), next));
                        }
                    }
                }
                ReleaseDC(None, screen);
            }
        }

        if !updates.is_empty() {
            let still_enabled = if let Ok(mut st) = hub.state.lock() {
                if st.enabled && !st.stop {
                    for (id, tone) in &updates {
                        st.tones.insert(id.clone(), *tone);
                    }
                    true
                } else {
                    false
                }
            } else {
                false
            };
            if still_enabled {
                for (id, tone) in updates {
                    tx.send(AppEvent::BackdropTone { id, tone });
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn glass_zero(tint_rgb: (u8, u8, u8)) -> Theme {
        Theme {
            backdrop: Backdrop::Glass,
            tint: Rgba(tint_rgb.0, tint_rgb.1, tint_rgb.2, 0),
            text: WHITE,
            subtext: WHITE_DIM,
            accent: ACCENT_DARK,
            chosen: true,
        }
    }

    #[test]
    fn composited_luma_blends_background_and_theme_tint() {
        let dark_tint = Rgba(0, 0, 0, 0);
        assert!((effective_luma(0.9, dark_tint, false) - 0.9).abs() < 1e-4);
        let half_dark = Rgba(0, 0, 0, 128);
        assert!((effective_luma(1.0, half_dark, false) - 0.498).abs() < 0.01);
        let solid_dark = Rgba(0, 0, 0, 255);
        assert!((effective_luma(1.0, solid_dark, true) - 0.0).abs() < 1e-4);
    }

    #[test]
    fn hysteresis_prevents_flicker_in_mid_gray_band() {
        let base = glass_zero((0x1C, 0x1C, 0x1E));
        let dark = SurfaceTone { polarity: Polarity::DarkBg, veil: VeilTier::None };
        // Inside 0.44..=0.56 holds prior polarity.
        assert_eq!(next_tone(Some(dark), SampleStats { luma: 0.54, std_dev: 0.02 }, &base).polarity, Polarity::DarkBg);
        // Past 0.56 flips to LightBg.
        let light = next_tone(Some(dark), SampleStats { luma: 0.60, std_dev: 0.02 }, &base);
        assert_eq!(light.polarity, Polarity::LightBg);
        // Dropping to 0.46 holds LightBg.
        assert_eq!(next_tone(Some(light), SampleStats { luma: 0.46, std_dev: 0.02 }, &base).polarity, Polarity::LightBg);
        // Dropping below 0.44 flips back to DarkBg.
        assert_eq!(next_tone(Some(light), SampleStats { luma: 0.40, std_dev: 0.02 }, &base).polarity, Polarity::DarkBg);
    }

    #[test]
    fn pure_dark_and_pure_light_stay_zero_veil_while_mid_gray_and_busy_get_safety_veil() {
        let base = glass_zero((0x1C, 0x1C, 0x1E));
        assert_eq!(next_tone(None, SampleStats { luma: 0.05, std_dev: 0.01 }, &base).veil, VeilTier::None);
        assert_eq!(next_tone(None, SampleStats { luma: 0.95, std_dev: 0.01 }, &base).veil, VeilTier::None);
        assert_eq!(next_tone(None, SampleStats { luma: 0.50, std_dev: 0.01 }, &base).veil, VeilTier::Medium);
        assert_eq!(next_tone(None, SampleStats { luma: 0.20, std_dev: 0.32 }, &base).veil, VeilTier::Medium);
        // High user opacity disables extra veil.
        let opaque = Theme { tint: Rgba(0x1C, 0x1C, 0x1E, 80), ..base };
        assert_eq!(next_tone(None, SampleStats { luma: 0.50, std_dev: 0.30 }, &opaque).veil, VeilTier::None);
    }

    #[test]
    fn ring_strips_never_overlap_surface_and_stay_inside_monitor() {
        let mon = RectI { left: 0, top: 0, right: 2048, bottom: 1152 };
        let dock = RectI { left: 676, top: 1095, right: 1371, bottom: 1145 };
        let strips = ring_strips(dock, mon, Some(Side::Bottom));
        assert_eq!(strips.len(), 1);
        for s in strips {
            assert!(s.left >= mon.left && s.top >= mon.top && s.right <= mon.right && s.bottom <= mon.bottom);
            let overlaps = s.left < dock.right && dock.left < s.right && s.top < dock.bottom && dock.top < s.bottom;
            assert!(!overlaps, "strip {s:?} overlapped dock {dock:?}");
        }
    }

    #[test]
    fn adapt_theme_swaps_ink_and_default_apple_blue_while_preserving_custom_accent() {
        let base = glass_zero((0x1C, 0x1C, 0x1E));
        let on_light = adapt_theme(&base, SurfaceTone { polarity: Polarity::LightBg, veil: VeilTier::None }, true);
        assert_eq!((on_light.text, on_light.accent, on_light.tint.3), (INK, ACCENT_LIGHT, 0));

        let on_mid = adapt_theme(&base, SurfaceTone { polarity: Polarity::DarkBg, veil: VeilTier::Soft }, true);
        assert_eq!((on_mid.text, on_mid.accent, on_mid.tint.3), (WHITE, ACCENT_DARK, VeilTier::Soft.alpha()));

        let custom = Theme { accent: Rgba(0xFF, 0x55, 0x00, 0xFF), ..base };
        let kept = adapt_theme(&custom, SurfaceTone { polarity: Polarity::LightBg, veil: VeilTier::None }, true);
        assert_eq!(kept.accent, Rgba(0xFF, 0x55, 0x00, 0xFF));
    }
}
