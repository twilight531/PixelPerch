//! The Settings window's controls in Windows 11's own style (WinUI 3):
//! settings cards, toggle switches, segmented choices, sliders, buttons and
//! the sidebar's icon tiles. Each one lights up under the pointer and dims a
//! little while pressed.

use crate::config::Rgba;
use crate::layout::RectF;
use crate::ui::painter::{Align, Painter, TextStyle};

pub const WHITE: Rgba = Rgba(0xFF, 0xFF, 0xFF, 0xFF);

/// White at `a`: on dark glass, the higher the brighter.
pub fn faint(a: u8) -> Rgba {
    Rgba(0xFF, 0xFF, 0xFF, a)
}

/// How a control looks: as it is, under the pointer, or pressed.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Look {
    #[default]
    Idle,
    Hover,
    Pressed,
}

/// Where the mouse is, and whether its button is down.
#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub struct Pointer {
    pub at: Option<(f32, f32)>,
    pub down: bool,
}

impl Pointer {
    /// How something at `r` looks with the pointer where it is.
    pub fn look(&self, r: RectF) -> Look {
        match self.at {
            Some((x, y)) if x >= r.x && x <= r.x + r.w && y >= r.y && y <= r.y + r.h => {
                if self.down { Look::Pressed } else { Look::Hover }
            }
            _ => Look::Idle,
        }
    }
}

/// Corners: cards, the controls in them, and the parts of those controls
/// (Windows' own: 4 px for controls, a little more for cards).
pub const R_CARD: f32 = 6.0;
pub const R_CONTROL: f32 = 4.0;
pub const R_INNER: f32 = 3.0;
/// From a card's edge to what is in it.
pub const INSET: f32 = 18.0;

/// A card's layer over the window, and its fine darker edge.
const CARD_FILL: Rgba = Rgba(0xFF, 0xFF, 0xFF, 0x0D);
const CARD_EDGE: Rgba = Rgba(0, 0, 0, 0x38);
/// A slider's thumb.
const THUMB: Rgba = Rgba(0x45, 0x45, 0x45, 0xFF);

/// White at `a`, brighter under the pointer and a little less so while pressed.
pub fn lit(a: u8, look: Look) -> Rgba {
    faint(match look {
        Look::Idle => a,
        Look::Hover => a.saturating_add(0x0A),
        Look::Pressed => a.saturating_add(0x04),
    })
}

/// A settings card: a lighter layer over the window with a fine darker edge.
pub fn card(p: &mut Painter, r: RectF) {
    p.round_rect(r, R_CARD, CARD_FILL);
    p.round_rect_stroke(r, R_CARD, 1.0, CARD_EDGE);
}

/// A card under the pointer, over its usual layer. Pressed looks the same:
/// a whole card changing shade under a click reads as a blink; the switch
/// on it shows the press instead.
pub fn card_lit(p: &mut Painter, r: RectF, look: Look) {
    if look != Look::Idle {
        p.round_rect(r, R_CARD, faint(0x06));
    }
}

/// A thin line between the rows of a card.
pub fn hairline(p: &mut Painter, x: f32, y: f32, w: f32) {
    p.round_rect(RectF { x, y, w, h: 1.0 }, 0.0, faint(0x10));
}

/// A page's icon: its glyph in white on its own colour.
pub fn tile(p: &mut Painter, r: RectF, colour: Rgba, glyph: char) {
    let radius = r.h * 0.3;
    p.round_rect(r, radius, colour);
    p.sheen(r, radius, WHITE, 0x40);
    p.icon(glyph, r, r.h * 0.54, WHITE);
}

pub const SWITCH_W: f32 = 40.0;
const SWITCH_H: f32 = 20.0;

/// An on/off switch with its right edge at `right`; returns its rect.
pub fn switch(p: &mut Painter, right: f32, cy: f32, on: bool) -> RectF {
    switch_as(p, right, cy, on, Look::Idle)
}

/// How long a flipped switch takes to slide across.
pub const SWITCH_MS: u64 = 180;

/// How far a switch flipped `ms` ago has slid toward its new side, from 0
/// to 1: fast at first, easing into place.
pub fn slide(ms: u64) -> f32 {
    let t = (ms as f32 / SWITCH_MS as f32).min(1.0);
    1.0 - (1.0 - t).powi(3)
}

/// `a` to `b`, `t` of the way.
fn mid(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

/// `a` to `b`, `t` of the way, channel by channel.
fn blend(a: Rgba, b: Rgba, t: f32) -> Rgba {
    let c = |x: u8, y: u8| mid(x as f32, y as f32, t).round() as u8;
    Rgba(c(a.0, b.0), c(a.1, b.1), c(a.2, b.2), c(a.3, b.3))
}

/// `c` with its alpha scaled by `t`.
fn fade(c: Rgba, t: f32) -> Rgba {
    Rgba(c.0, c.1, c.2, (c.3 as f32 * t).round() as u8)
}

/// The same, looking as `look` says.
pub fn switch_as(p: &mut Painter, right: f32, cy: f32, on: bool, look: Look) -> RectF {
    switch_at(p, right, cy, if on { 1.0 } else { 0.0 }, look)
}

/// A switch `on` of the way from off (0) to on (1), for the slide between:
/// Windows' toggle switch, an outlined track that fills with the accent.
pub fn switch_at(p: &mut Painter, right: f32, cy: f32, on: f32, look: Look) -> RectF {
    let on = on.clamp(0.0, 1.0);
    let t = RectF { x: right - SWITCH_W, y: cy - SWITCH_H / 2.0, w: SWITCH_W, h: SWITCH_H };
    let r = SWITCH_H / 2.0;
    // The off track fades out as the accent fades in.
    if on < 1.0 {
        let fill = match look {
            Look::Idle => 0x06,
            Look::Hover => 0x0F,
            Look::Pressed => 0x0A,
        };
        p.round_rect(t, r, fade(faint(fill), 1.0 - on));
        p.round_rect_stroke(t, r, 1.0, fade(faint(if look == Look::Idle { 0x9E } else { 0xC5 }), 1.0 - on));
    }
    if on > 0.0 {
        let accent = p.theme.accent;
        let fill = match look {
            Look::Idle => accent,
            Look::Hover => blend(accent, WHITE, 0.1),
            Look::Pressed => blend(accent, Rgba(0, 0, 0, 0xFF), 0.2),
        };
        p.round_rect(t, r, fade(fill, on));
    }
    let (k, kr) = knob(t, on, look);
    let off = faint(if look == Look::Idle { 0xC5 } else { 0xE6 });
    p.round_rect(k, kr, blend(off, p.theme.accent.on_color(), on));
    t
}

/// The words beside a switch, "On" or "Off", as Windows' Settings shows them.
/// They get the width they need: "Desactivado" is wider than a fixed 60.
pub fn switch_words(p: &mut Painter, right: f32, cy: f32, words: &str) {
    let st = TextStyle { size: 14.0, color: WHITE, align: Align::Right, ..TextStyle::default() };
    let w = p.text_width(words, &st).ceil() + 1.0;
    p.text(words, RectF { x: right - SWITCH_W - SWITCH_WORDS_GAP - w, y: cy - 10.0, w, h: 20.0 }, &st);
}

/// Between a switch and its words.
pub const SWITCH_WORDS_GAP: f32 = 12.0;

/// A switch's knob on `track`, `on` of the way across, and its radius: the
/// same size at either end, a little bigger under the pointer, stretching
/// toward the middle while pressed.
fn knob(track: RectF, on: f32, look: Look) -> (RectF, f32) {
    let r = track.h / 2.0;
    let kr = if look == Look::Idle { 6.0 } else { 7.0 };
    let stretch = if look == Look::Pressed { 3.0 } else { 0.0 };
    let left = track.x + r - kr;
    let right = track.x + track.w - r - kr - stretch;
    let cy = track.y + r;
    (RectF { x: mid(left, right, on), y: cy - kr, w: 2.0 * kr + stretch, h: 2.0 * kr }, kr)
}

const SEG_H: f32 = 34.0;
/// Between the control's edge and its segments.
const SEG_PAD: f32 = 3.0;
/// Room on each side of a segment's words.
const SEG_ROOM: f32 = 14.0;

fn seg_style(on: bool) -> TextStyle {
    TextStyle { size: 13.0, weight: if on { 600 } else { 400 }, color: if on { WHITE } else { faint(0xC8) }, align: Align::Center, ..TextStyle::default() }
}

fn segment_widths(p: &Painter, labels: &[&str]) -> Vec<f32> {
    // Measured in bold, so a segment doesn't change size when chosen.
    labels.iter().map(|l| p.text_width(l, &seg_style(true)).ceil() + 2.0 * SEG_ROOM).collect()
}

/// How wide `segments` draws these.
pub fn segments_width(p: &Painter, labels: &[&str]) -> f32 {
    segment_widths(p, labels).iter().sum::<f32>() + 2.0 * SEG_PAD
}

/// A segmented control from `x`, centred on `cy`, with `chosen` raised;
/// returns where each segment is.
pub fn segments(p: &mut Painter, ptr: &Pointer, x: f32, cy: f32, labels: &[&str], chosen: Option<usize>) -> Vec<RectF> {
    let widths = segment_widths(p, labels);
    let bg = RectF { x, y: cy - SEG_H / 2.0, w: widths.iter().sum::<f32>() + 2.0 * SEG_PAD, h: SEG_H };
    p.round_rect(bg, R_CONTROL, faint(0x0B));
    p.round_rect_stroke(bg, R_CONTROL, 1.0, faint(0x12));
    let mut sx = bg.x + SEG_PAD;
    let mut out = Vec::with_capacity(labels.len());
    for (i, (label, w)) in labels.iter().zip(widths).enumerate() {
        let s = RectF { x: sx, y: bg.y + SEG_PAD, w, h: SEG_H - 2.0 * SEG_PAD };
        let on = chosen == Some(i);
        let look = ptr.look(s);
        if on {
            raised(p, s, look);
        } else if look != Look::Idle {
            p.round_rect(s, R_INNER, lit(0x00, look));
        }
        // A little above the middle, so the chosen one's bar clears its words.
        p.text(label, RectF { y: s.y - SEG_LIFT, ..s }, &seg_style(on));
        out.push(s);
        sx += w;
    }
    out
}

/// A chosen segment: a lighter layer with a short accent bar under its
/// words, like Windows' selector bar.
fn raised(p: &mut Painter, s: RectF, look: Look) {
    let fill = match look {
        Look::Idle => 0x12,
        Look::Hover => 0x18,
        Look::Pressed => 0x0C,
    };
    p.round_rect(s, R_INNER, faint(fill));
    let bar = RectF { x: s.x + (s.w - SEG_BAR_W) / 2.0, y: s.y + s.h - SEG_BAR_H - 1.0, w: SEG_BAR_W, h: SEG_BAR_H };
    p.round_rect(bar, SEG_BAR_H / 2.0, p.theme.accent);
}

/// The accent bar under a chosen segment.
const SEG_BAR_W: f32 = 16.0;
const SEG_BAR_H: f32 = 3.0;
/// How far a segment's words sit above its middle.
const SEG_LIFT: f32 = 2.0;

/// Radius of a slider's thumb, and of the dot in it.
const THUMB_R: f32 = 10.0;

/// A slider along `track` at `frac` (0..=1).
pub fn slider(p: &mut Painter, track: RectF, frac: f32, look: Look) {
    let accent = p.theme.accent;
    let cy = track.y + track.h / 2.0;
    let bar = RectF { x: track.x, y: cy - 2.0, w: track.w, h: 4.0 };
    p.round_rect(bar, 2.0, faint(0x60));
    let x = track.x + track.w * frac.clamp(0.0, 1.0);
    p.round_rect(RectF { w: (x - track.x).max(4.0), ..bar }, 2.0, accent);
    p.circle(x, cy, THUMB_R, THUMB);
    let ring = RectF { x: x - THUMB_R, y: cy - THUMB_R, w: 2.0 * THUMB_R, h: 2.0 * THUMB_R };
    p.round_rect_stroke(ring, THUMB_R, 1.0, faint(0x14));
    let dot = match look {
        Look::Idle => 5.0,
        Look::Hover => 6.0,
        Look::Pressed => 4.0,
    };
    p.circle(x, cy, dot, accent);
}

const BUTTON_H: f32 = 30.0;
/// Room on each side of a button's words.
const BUTTON_ROOM: f32 = 16.0;

/// A button at (`x`, `y`); returns where it is.
pub fn button(p: &mut Painter, ptr: &Pointer, x: f32, y: f32, label: &str) -> RectF {
    let st = TextStyle { size: 13.0, color: WHITE, align: Align::Center, ..TextStyle::default() };
    let b = RectF { x, y, w: p.text_width(label, &st).ceil() + 2.0 * BUTTON_ROOM, h: BUTTON_H };
    let look = ptr.look(b);
    let fill = match look {
        Look::Idle => 0x0F,
        Look::Hover => 0x15,
        Look::Pressed => 0x08,
    };
    p.round_rect(b, R_CONTROL, faint(fill));
    p.round_rect_stroke(b, R_CONTROL, 1.0, faint(0x12));
    let words = if look == Look::Pressed { TextStyle { color: faint(0xC8), ..st } } else { st };
    p.text(label, b, &words);
    b
}

/// The colour of the user's own entries, so they stand apart from the
/// built-in ones in the accent colour.
pub const OWN: Rgba = Rgba(0x8A, 0x6C, 0xF0, 0xFF);

/// A choice among many, as a chip of a grid: `name`, and under it `sub`
/// if any; the chosen one is in the accent colour with a check mark.
pub fn chip(p: &mut Painter, ptr: &Pointer, r: RectF, name: &str, sub: Option<&str>, on: bool) {
    chip_as(p, ptr, r, name, sub, on.then_some(p.theme.accent), on)
}

/// The user's own entry: marked in its own colour, without a check mark
/// (the × beside it takes it away).
pub fn own_chip(p: &mut Painter, ptr: &Pointer, r: RectF, name: &str, sub: Option<&str>) {
    chip_as(p, ptr, r, name, sub, Some(OWN), false)
}

fn chip_as(p: &mut Painter, ptr: &Pointer, r: RectF, name: &str, sub: Option<&str>, tone: Option<Rgba>, tick: bool) {
    let look = ptr.look(r);
    let marked = tone.is_some();
    match tone {
        Some(t) => {
            p.round_rect(r, R_CONTROL, Rgba(t.0, t.1, t.2, if look == Look::Pressed { 0x20 } else { 0x2C }));
            p.round_rect_stroke(r, R_CONTROL, 1.5, t);
        }
        None => {
            p.round_rect(r, R_CONTROL, lit(0x0B, look));
            p.round_rect_stroke(r, R_CONTROL, 1.0, faint(if look == Look::Idle { 0x10 } else { 0x20 }));
        }
    }
    // The check mark sits at the end of the last line, which leaves it room.
    let check = if tick { 22.0 } else { 0.0 };
    let words = RectF { x: r.x + 12.0, w: r.w - 24.0, ..r };
    let short = RectF { w: words.w - check, ..words };
    let st = TextStyle { size: 12.5, weight: if marked { 600 } else { 400 }, color: if marked { WHITE } else { faint(0xDC) }, ..TextStyle::default() };
    match sub {
        Some(sub) => {
            p.text(name, RectF { y: r.y + r.h / 2.0 - 16.0, h: 17.0, ..short }, &st);
            let small = TextStyle { size: 11.0, color: faint(0x96), ..TextStyle::default() };
            let line = RectF { y: r.y + r.h / 2.0 + 1.0, h: 15.0, ..short };
            p.text(sub, line, &small);
        }
        None => p.text(name, short, &st),
    }
    if tick
        && let Some(t) = tone
    {
        p.icon('\u{E73E}', tick_cell(r), 12.0, t);
    }
}

/// Where a chosen card's check mark goes: at its end, halfway down.
fn tick_cell(r: RectF) -> RectF {
    RectF { x: r.x + r.w - 30.0, w: 22.0, ..r }
}

/// A small round × in `r` that lights up under the pointer.
pub fn cross(p: &mut Painter, ptr: &Pointer, r: RectF, size: f32) {
    let look = ptr.look(r);
    if look != Look::Idle {
        p.circle(r.x + r.w / 2.0, r.y + r.h / 2.0, r.h.min(r.w) / 2.0 - 3.0, lit(0x10, look));
    }
    p.icon('\u{E711}', r, size, faint(if look == Look::Idle { 0xA8 } else { 0xFF }));
}

#[cfg(test)]
mod tests {
    use super::*;

    const R: RectF = RectF { x: 10.0, y: 10.0, w: 40.0, h: 20.0 };

    #[test]
    fn a_switch_slides_quickly_then_eases_into_place() {
        assert_eq!(slide(0), 0.0);
        assert_eq!(slide(SWITCH_MS), 1.0);
        assert_eq!(slide(SWITCH_MS * 4), 1.0);
        assert!(slide(SWITCH_MS / 2) > 0.7, "most of the way by halfway");
        let steps: Vec<f32> = (0..=SWITCH_MS).map(slide).collect();
        assert!(steps.windows(2).all(|w| w[1] >= w[0]), "never slides back");
    }

    #[test]
    fn a_switch_knob_travels_from_the_left_end_to_the_right() {
        let track = RectF { x: 0.0, y: 0.0, w: SWITCH_W, h: SWITCH_H };
        let (off, _) = knob(track, 0.0, Look::Idle);
        let (on, kr) = knob(track, 1.0, Look::Idle);
        let (half, _) = knob(track, 0.5, Look::Idle);
        let r = SWITCH_H / 2.0;
        assert_eq!(off.x, r - off.w / 2.0, "off: centred on the left end");
        assert_eq!(on.x + on.w, SWITCH_W - r + kr, "on: centred on the right end");
        assert!(off.x < half.x && half.x < on.x);
        // Windows' knob is the same size at either end, bigger under the pointer.
        assert_eq!(off.w, on.w);
        assert!(knob(track, 0.0, Look::Hover).0.w > off.w);
    }

    #[test]
    fn a_chosen_cards_tick_sits_halfway_down_at_its_end() {
        let card = RectF { x: 0.0, y: 100.0, w: 240.0, h: 48.0 };
        let t = tick_cell(card);
        assert_eq!(t.y + t.h / 2.0, card.y + card.h / 2.0);
        assert!(t.x + t.w <= card.x + card.w);
    }

    #[test]
    fn a_control_lights_under_the_pointer_and_dims_while_pressed() {
        assert_eq!(Pointer::default().look(R), Look::Idle);
        assert_eq!(Pointer { at: Some((5.0, 15.0)), down: false }.look(R), Look::Idle);
        assert_eq!(Pointer { at: Some((5.0, 15.0)), down: true }.look(R), Look::Idle);
        assert_eq!(Pointer { at: Some((30.0, 15.0)), down: false }.look(R), Look::Hover);
        assert_eq!(Pointer { at: Some((30.0, 15.0)), down: true }.look(R), Look::Pressed);
        // The edges count, as they do for a press.
        assert_eq!(Pointer { at: Some((50.0, 30.0)), down: false }.look(R), Look::Hover);
    }
}
