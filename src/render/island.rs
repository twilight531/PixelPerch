//! The compositor visual tree for the island.
//!
//! ```text
//! root (ContainerVisual, window-sized)
//! └── island (ContainerVisual, rounded geometric clip)
//!     ├── backdrop (SpriteVisual: host-backdrop blur, or solid colour)
//!     ├── tint     (SpriteVisual: theme tint colour over the blur)
//!     ├── hl_layer (ContainerVisual, pinned to the window like content)
//!     │   └── hl   (SpriteVisual: rounded hover highlight; taskbar)
//!     └── content  (SpriteVisual: D2D drawing surface)
//! └── shoulders (two corner pieces for the hanging notch; see shoulder.rs)
//! ```
//!
//! Size, offset and corner radius are animated by the compositor itself
//! (spring animations), so the app does no per-frame work.

use std::time::{Duration, Instant};

use windows::Foundation::Numerics::{Vector2, Vector3};
use windows::Foundation::{IReference, TimeSpan, TypedEventHandler};
use windows::UI::Color;
use windows::UI::Composition::Desktop::DesktopWindowTarget;
use windows::UI::Composition::{
    AnimationIterationBehavior, CompositionBatchTypes, CompositionBorderMode, CompositionBrush, CompositionClip, CompositionDrawingSurface,
    CompositionObject, CompositionPropertySet, CompositionRoundedRectangleGeometry, CompositionSpriteShape, CompositionStretch, Compositor,
    ContainerVisual, ShapeVisual, SpriteVisual, Vector2KeyFrameAnimation, Vector3KeyFrameAnimation, Visual,
};
use windows::Win32::Foundation::{HWND, LPARAM, POINT, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::{D2D_RECT_F, D2D_SIZE_U, D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_PIXEL_FORMAT};
use windows::Win32::Graphics::Direct2D::{D2D1_BITMAP_PROPERTIES1, D2D1_INTERPOLATION_MODE_LINEAR, ID2D1DeviceContext};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::System::WinRT::Composition::{ICompositionDrawingSurfaceInterop, ICompositorDesktopInterop};
use windows::Win32::UI::WindowsAndMessaging::PostMessageW;
use windows::core::{HSTRING, Interface, Result};

use crate::config::{Backdrop, Rgba, Theme};
use crate::events::WM_APP_ANIM_DONE;
use crate::render::device::RenderDevice;
use crate::render::shoulder::{Edge, Shoulders};

/// Spring feel: slightly under-damped, quick.
const SPRING_DAMPING: f32 = 0.82;
const SPRING_PERIOD_100NS: i64 = 450_000; // 45 ms

/// Transparent outer margin (DIP) reserved around floating windows that enable
/// the dual-falloff SDF drop shadow (`enable_shadow`).
pub const SHADOW_PAD_DIP: f32 = 20.0;

pub struct IslandVisual {
    _target: DesktopWindowTarget,
    root: ContainerVisual,
    /// Dual-layer SDF nine-grid drop shadow behind `island` (enabled on floating surfaces).
    shadow: SpriteVisual,
    shadow_reach: Option<f32>,
    island: ContainerVisual,
    geometry: CompositionRoundedRectangleGeometry,
    /// Hardware-vector 1px gradient glass rim outside `island`'s clip.
    rim: ShapeVisual,
    rim_geo: CompositionRoundedRectangleGeometry,
    rim_shape: CompositionSpriteShape,
    /// Unclipped container on `root` above `island` and `rim` (for GPU dock sprites
    /// that magnify and leap cleanly past the glass border without clipping).
    above: ContainerVisual,
    backdrop: SpriteVisual,
    tint: SpriteVisual,
    /// Expand/collapse motion stage inside `island` (pinned to `anchor.at - island.Offset`).
    stage: ContainerVisual,
    /// Top tab bar GPU sprites layer (stays stationary during horizontal tab-switch slides).
    tabs_layer: ContainerVisual,
    /// Panel body motion stage inside `stage` (performs directional X slide on tab switch).
    panel_stage: ContainerVisual,
    /// In-place cross-fading tile highlights above `content` (never chases the cursor).
    tile_hl_layer: ContainerVisual,
    tile_hl_active: Option<(ShapeVisual, CompositionRoundedRectangleGeometry, crate::layout::RectF, f32)>,
    /// Radial click blooms clipped inside pressed tiles/buttons (above `content`).
    bloom_layer: ContainerVisual,
    /// Fading-out tile highlights and click blooms awaiting removal.
    ephemeral: Vec<(ContainerVisual, Visual, Instant)>,
    content: SpriteVisual,
    /// The glass highlight under the hovered taskbar icon.
    hl: SpriteVisual,
    hl_geo: CompositionRoundedRectangleGeometry,
    hl_on: bool,
    /// The thin scrollbar over a scrolling tab.
    bar: SpriteVisual,
    bar_geo: CompositionRoundedRectangleGeometry,
    /// The active tab indicator dot, spring-animated by the compositor at native refresh rate.
    tab_dot: SpriteVisual,
    tab_dot_geo: CompositionRoundedRectangleGeometry,
    tab_dot_on: bool,
    /// Whether the island is drawn (see `set_seen`).
    seen: bool,
    surface: CompositionDrawingSurface,
    /// Equaliser bars shown on the closed island while music plays; animated
    /// by the compositor so the app does no per-frame work.
    bars: ContainerVisual,
    bar_sprites: Vec<SpriteVisual>,
    bars_on: bool,
    hwnd: isize,
    dev_compositor: windows::UI::Composition::Compositor,
    shoulders: Shoulders,
    /// `at`: where the content's corner is in the window. The content stays
    /// there while the island's offset springs.
    anchor: CompositionPropertySet,
    /// Logical animated size/offset/radius; `island` snaps size and offset to
    /// whole physical pixels so `Shoulders` and `geometry` always meet on an
    /// exact pixel boundary with zero sub-pixel AA seam during animation.
    motion: CompositionPropertySet,
    /// Currently bound `(hang, shoulder_px)` expression on `geometry`.
    clip_mode: Option<(Option<Edge>, f32)>,
    /// The content is drawn from the island's corner (see
    /// `content_from_island`), not the window's.
    content_from_island: bool,
    /// Where the content goes once a shrink has settled (`settle_content`):
    /// it stays put while it fades out.
    content_after: Option<Vector3>,
    /// The next shape goes with its content at once (see
    /// `snap_content_next_shape`).
    snap_content: bool,
    /// The island's size as last set.
    shape_size: Vector2,
    /// How long its animations take next to the usual ones.
    pace: f32,
}

fn color(c: Rgba) -> Color {
    Color { A: c.3, R: c.0, G: c.1, B: c.2 }
}

/// Dual-falloff SDF rounded-rectangle shadow (soft ambient + tight contact),
/// ported from `fursonek/smooth` (`crates/compose`, MIT/Apache-2.0).
fn sdf_shadow_pixels(n: u32, reach: f32, corner: f32, strength: f32) -> Vec<u8> {
    let half = n as f32 / 2.0;
    let edge = half - reach;
    let mut out = Vec::with_capacity((n * n * 4) as usize);
    for y in 0..n {
        for x in 0..n {
            let (px, py) = ((x as f32 + 0.5 - half).abs(), (y as f32 + 0.5 - half).abs());
            let (qx, qy) = (px - edge + corner, py - edge + corner);
            let d = qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - corner;
            let soft = (1.0 - (d / reach + 0.12).clamp(0.0, 1.0)).powi(3) * 0.62;
            let tight = (1.0 - (d / (reach * 0.22)).clamp(0.0, 1.0)).powi(2) * 0.30;
            let a = ((soft + tight) * strength).clamp(0.0, 1.0);
            out.extend_from_slice(&[0, 0, 0, (a * 255.0).round() as u8]);
        }
    }
    out
}

/// The closed island's fade when it is hidden, and back.
const SEEN_IN_MS: i64 = 80;
const SEEN_OUT_MS: i64 = 250;
/// The hover highlight's fade in and out.
const HIGHLIGHT_FADE_MS: i64 = 120;
/// A popup's entrance: it grows from this scale while fading in, and leaves
/// shrinking back to it while fading out (ms).
const POP_SCALE: f32 = 0.92;
const POP_IN_MS: i64 = 140;
const POP_OUT_MS: i64 = 120;
/// The shortest an animation can be.
const AT_ONCE: TimeSpan = TimeSpan { duration: 10_000 };
/// A sliding dock's fade.
const SLIDE_FADE_MS: i64 = 200;

/// Puts a property somewhere at once. Setting it plainly is ignored while a
/// spring still moves it, even after `StopAnimation`: it stays wherever the
/// spring had taken it. An animation that stands still takes over for sure,
/// but a spring started at once after it starts from the plain value: set
/// both.
fn at_once2(c: &Compositor, v: Vector2) -> Result<Vector2KeyFrameAnimation> {
    let a = c.CreateVector2KeyFrameAnimation()?;
    a.InsertKeyFrame(0.0, v)?;
    a.InsertKeyFrame(1.0, v)?;
    a.SetDuration(AT_ONCE)?;
    Ok(a)
}

fn at_once3(c: &Compositor, v: Vector3) -> Result<Vector3KeyFrameAnimation> {
    let a = c.CreateVector3KeyFrameAnimation()?;
    a.InsertKeyFrame(0.0, v)?;
    a.InsertKeyFrame(1.0, v)?;
    a.SetDuration(AT_ONCE)?;
    Ok(a)
}

/// A spring's period, `pace` times the usual.
fn period(pace: f32) -> TimeSpan {
    TimeSpan { duration: (SPRING_PERIOD_100NS as f32 * pace) as i64 }
}

fn spring2(c: &windows::UI::Composition::Compositor, pace: f32, v: Vector2) -> Result<windows::UI::Composition::SpringVector2NaturalMotionAnimation> {
    spring2_tuned(c, pace, SPRING_DAMPING, SPRING_PERIOD_100NS, v)
}

fn spring2_tuned(
    c: &windows::UI::Composition::Compositor,
    pace: f32,
    damping: f32,
    period_100ns: i64,
    v: Vector2,
) -> Result<windows::UI::Composition::SpringVector2NaturalMotionAnimation> {
    let a = c.CreateSpringVector2Animation()?;
    a.SetFinalValue(&IReference::from(v))?;
    a.SetDampingRatio(damping)?;
    a.SetPeriod(TimeSpan { duration: (period_100ns as f32 * pace) as i64 })?;
    Ok(a)
}

fn spring3(c: &windows::UI::Composition::Compositor, pace: f32, v: Vector3) -> Result<windows::UI::Composition::SpringVector3NaturalMotionAnimation> {
    spring3_tuned(c, pace, SPRING_DAMPING, SPRING_PERIOD_100NS, v)
}

fn spring3_tuned(
    c: &windows::UI::Composition::Compositor,
    pace: f32,
    damping: f32,
    period_100ns: i64,
    v: Vector3,
) -> Result<windows::UI::Composition::SpringVector3NaturalMotionAnimation> {
    let a = c.CreateSpringVector3Animation()?;
    a.SetFinalValue(&IReference::from(v))?;
    a.SetDampingRatio(damping)?;
    a.SetPeriod(TimeSpan { duration: (period_100ns as f32 * pace) as i64 })?;
    Ok(a)
}

fn fade(c: &windows::UI::Composition::Compositor, pace: f32, to: f32, ms: i64) -> Result<windows::UI::Composition::ScalarKeyFrameAnimation> {
    let a = c.CreateScalarKeyFrameAnimation()?;
    a.InsertKeyFrame(1.0, to)?;
    a.SetDuration(TimeSpan { duration: ((ms as f32 * pace) as i64).max(1) * 10_000 })?;
    Ok(a)
}

impl IslandVisual {
    pub fn new(dev: &RenderDevice, hwnd: HWND) -> Result<Self> {
        Self::build(dev, hwnd, hwnd, true)
    }

    /// Attaches the visual tree to `visual_hwnd` while posting animation-done
    /// notifications (`WM_APP_ANIM_DONE`) to `notify_hwnd`.
    pub fn new_on(dev: &RenderDevice, visual_hwnd: HWND, notify_hwnd: HWND) -> Result<Self> {
        Self::build(dev, visual_hwnd, notify_hwnd, true)
    }

    /// Drawn beneath what Windows itself puts on the window (live previews
    /// of other windows).
    pub fn beneath(dev: &RenderDevice, hwnd: HWND) -> Result<Self> {
        Self::build(dev, hwnd, hwnd, false)
    }

    fn build(dev: &RenderDevice, visual_hwnd: HWND, notify_hwnd: HWND, topmost: bool) -> Result<Self> {
        let c = &dev.compositor;
        let interop: ICompositorDesktopInterop = c.cast()?;
        let target = unsafe { interop.CreateDesktopWindowTarget(visual_hwnd, topmost)? };

        let root = c.CreateContainerVisual()?;
        root.SetRelativeSizeAdjustment(Vector2 { x: 1.0, y: 1.0 })?;
        root.SetBorderMode(CompositionBorderMode::Soft)?;
        target.SetRoot(&root)?;

        let shadow = c.CreateSpriteVisual()?;
        shadow.SetIsVisible(false)?;
        root.Children()?.InsertAtTop(&shadow)?;

        let island = c.CreateContainerVisual()?;
        island.SetBorderMode(CompositionBorderMode::Soft)?;
        let geometry = c.CreateRoundedRectangleGeometry()?;
        let clip = c.CreateGeometricClipWithGeometry(&geometry)?;
        island.SetClip(&clip)?;
        root.Children()?.InsertAtTop(&island)?;

        // Hardware-vector 1px gradient glass specular rim outside `island`'s clip.
        let rim = c.CreateShapeVisual()?;
        rim.SetRelativeSizeAdjustment(Vector2 { x: 1.0, y: 1.0 })?;
        rim.SetBorderMode(CompositionBorderMode::Soft)?;
        let rim_geo = c.CreateRoundedRectangleGeometry()?;
        let rim_shape = c.CreateSpriteShapeWithGeometry(&rim_geo)?;
        rim_shape.SetStrokeThickness(1.0)?;
        rim.Shapes()?.Append(&rim_shape)?;
        root.Children()?.InsertAtTop(&rim)?;

        let full = Vector2 { x: 1.0, y: 1.0 };
        let backdrop = c.CreateSpriteVisual()?;
        backdrop.SetRelativeSizeAdjustment(full)?;
        backdrop.SetBorderMode(CompositionBorderMode::Soft)?;
        let tint = c.CreateSpriteVisual()?;
        tint.SetRelativeSizeAdjustment(full)?;
        tint.SetBorderMode(CompositionBorderMode::Soft)?;
        let content = c.CreateSpriteVisual()?;
        let stage = c.CreateContainerVisual()?;
        let panel_stage = c.CreateContainerVisual()?;
        let tabs_layer = c.CreateContainerVisual()?;

        let hl_layer = c.CreateContainerVisual()?;
        let hl = c.CreateSpriteVisual()?;
        hl.SetOpacity(0.0)?;
        let hl_geo = c.CreateRoundedRectangleGeometry()?;
        hl.SetClip(&c.CreateGeometricClipWithGeometry(&hl_geo)?)?;
        // The clip follows the highlight's (animated) size.
        let follow = c.CreateExpressionAnimationWithExpression(&HSTRING::from("hl.Size"))?;
        follow.SetReferenceParameter(&HSTRING::from("hl"), &hl)?;
        hl_geo.StartAnimation(&HSTRING::from("Size"), &follow)?;
        hl_layer.Children()?.InsertAtTop(&hl)?;

        let tile_hl_layer = c.CreateContainerVisual()?;
        let bloom_layer = c.CreateContainerVisual()?;

        let kids = island.Children()?;
        kids.InsertAtTop(&backdrop)?;
        kids.InsertAtTop(&tint)?;
        kids.InsertAtTop(&stage)?;

        let pkids = panel_stage.Children()?;
        pkids.InsertAtTop(&hl_layer)?;
        pkids.InsertAtTop(&content)?;
        // Overlay tile hover cross-fades and click radial blooms ABOVE `content`
        // so solid accent tiles (e.g. active Wi-Fi) get crisp hover sheen & blooms.
        pkids.InsertAtTop(&tile_hl_layer)?;
        pkids.InsertAtTop(&bloom_layer)?;
        let bars = c.CreateContainerVisual()?;
        bars.SetIsVisible(false)?;
        pkids.InsertAtTop(&bars)?;
        // The scrollbar lies over the content, in the content's frame.
        let bar_layer = c.CreateContainerVisual()?;
        let bar = c.CreateSpriteVisual()?;
        bar.SetOpacity(0.0)?;
        let bar_geo = c.CreateRoundedRectangleGeometry()?;
        bar.SetClip(&c.CreateGeometricClipWithGeometry(&bar_geo)?)?;
        let follow_bar = c.CreateExpressionAnimationWithExpression(&HSTRING::from("bar.Size"))?;
        follow_bar.SetReferenceParameter(&HSTRING::from("bar"), &bar)?;
        bar_geo.StartAnimation(&HSTRING::from("Size"), &follow_bar)?;
        bar_layer.Children()?.InsertAtTop(&bar)?;
        pkids.InsertAtTop(&bar_layer)?;

        let tab_dot = c.CreateSpriteVisual()?;
        tab_dot.SetOpacity(0.0)?;
        let tab_dot_geo = c.CreateRoundedRectangleGeometry()?;
        tab_dot.SetClip(&c.CreateGeometricClipWithGeometry(&tab_dot_geo)?)?;
        let follow_dot = c.CreateExpressionAnimationWithExpression(&HSTRING::from("dot.Size"))?;
        follow_dot.SetReferenceParameter(&HSTRING::from("dot"), &tab_dot)?;
        tab_dot_geo.StartAnimation(&HSTRING::from("Size"), &follow_dot)?;

        let skids = stage.Children()?;
        skids.InsertAtTop(&panel_stage)?;
        skids.InsertAtTop(&tabs_layer)?;
        skids.InsertAtTop(&tab_dot)?;

        let surface = dev.create_surface(1.0, 1.0)?;
        let brush = c.CreateSurfaceBrushWithSurface(&surface)?;
        brush.SetStretch(CompositionStretch::None)?;
        brush.SetHorizontalAlignmentRatio(0.0)?;
        brush.SetVerticalAlignmentRatio(0.0)?;
        content.SetBrush(&brush)?;

        // Keep the content where the island is going while the island's
        // offset animates, so the clip reveals/hides it instead of sliding it.
        let motion = c.CreatePropertySet()?;
        motion.InsertVector2(&HSTRING::from("size"), Vector2::default())?;
        motion.InsertVector3(&HSTRING::from("offset"), Vector3::default())?;
        motion.InsertVector2(&HSTRING::from("radius"), Vector2::default())?;
        let snap_size = c.CreateExpressionAnimationWithExpression(&HSTRING::from("Vector2(Floor(m.size.X + 0.5), Floor(m.size.Y + 0.5))"))?;
        snap_size.SetReferenceParameter(&HSTRING::from("m"), &motion)?;
        island.StartAnimation(&HSTRING::from("Size"), &snap_size)?;
        let snap_off = c.CreateExpressionAnimationWithExpression(&HSTRING::from("Vector3(Floor(m.offset.X + 0.5), Floor(m.offset.Y + 0.5), 0)"))?;
        snap_off.SetReferenceParameter(&HSTRING::from("m"), &motion)?;
        island.StartAnimation(&HSTRING::from("Offset"), &snap_off)?;
        let follow_r = c.CreateExpressionAnimationWithExpression(&HSTRING::from(
            "Vector2(Min(m.radius.X, island.Size.X * 0.5), Min(m.radius.Y, island.Size.Y * 0.5))",
        ))?;
        follow_r.SetReferenceParameter(&HSTRING::from("m"), &motion)?;
        follow_r.SetReferenceParameter(&HSTRING::from("island"), &island)?;
        geometry.StartAnimation(&HSTRING::from("CornerRadius"), &follow_r)?;

        // Lock the 1px vector rim's corner radius to clamped `motion.radius` so
        // expanding from a thin slim line to a large island morphs fluidly with
        // zero radius snap or rim loss.
        let rim_rad = c.CreateExpressionAnimationWithExpression(&HSTRING::from(
            "Vector2(Max(Min(m.radius.X, island.Size.X * 0.5) - 0.5, 0.0), Max(Min(m.radius.Y, island.Size.Y * 0.5) - 0.5, 0.0))",
        ))?;
        rim_rad.SetReferenceParameter(&HSTRING::from("m"), &motion)?;
        rim_rad.SetReferenceParameter(&HSTRING::from("island"), &island)?;
        rim_geo.StartAnimation(&HSTRING::from("CornerRadius"), &rim_rad)?;

        let shoulders = Shoulders::new(c, &dev.d2d_factory, &root, &island)?;
        let above = c.CreateContainerVisual()?;
        above.SetRelativeSizeAdjustment(Vector2 { x: 1.0, y: 1.0 })?;
        root.Children()?.InsertAtTop(&above)?;

        let anchor = c.CreatePropertySet()?;
        anchor.InsertVector3(&HSTRING::from("at"), Vector3::default())?;
        let pin = c.CreateExpressionAnimationWithExpression(&HSTRING::from("anchor.at - island.Offset"))?;
        pin.SetReferenceParameter(&HSTRING::from("island"), &island)?;
        pin.SetReferenceParameter(&HSTRING::from("anchor"), &anchor)?;
        stage.StartAnimation(&HSTRING::from("Offset"), &pin)?;

        Ok(Self {
            _target: target,
            root,
            shadow,
            shadow_reach: None,
            island,
            geometry,
            rim,
            rim_geo,
            rim_shape,
            above,
            backdrop,
            tint,
            stage,
            tabs_layer,
            panel_stage,
            tile_hl_layer,
            tile_hl_active: None,
            bloom_layer,
            ephemeral: Vec::new(),
            content,
            hl,
            hl_geo,
            hl_on: false,
            bar,
            bar_geo,
            tab_dot,
            tab_dot_geo,
            tab_dot_on: false,
            seen: true,
            surface,
            bars,
            bar_sprites: Vec::new(),
            bars_on: false,
            hwnd: notify_hwnd.0 as isize,
            dev_compositor: c.clone(),
            shoulders,
            anchor,
            motion,
            clip_mode: None,
            content_from_island: false,
            content_after: None,
            snap_content: false,
            shape_size: Vector2 { x: 0.0, y: 0.0 },
            pace: 1.0,
        })
    }

    /// Unclipped container visual on `root` above the glass and specular rim.
    pub fn above(&self) -> &ContainerVisual {
        &self.above
    }

    /// Top tab bar GPU sprite layer inside `stage` (does not slide horizontally on tab switch).
    pub fn tabs_layer(&self) -> &ContainerVisual {
        &self.tabs_layer
    }

    pub fn compositor(&self) -> &Compositor {
        &self.dev_compositor
    }

    /// Organic expand entrance on `stage` (0.94x -> 1.0x top-centered scale + soft drop-in + fade).
    pub fn animate_expand(&self, width_px: f32, scale_dpi: f32, animate: bool) -> Result<()> {
        use crate::taskbar::motion::{Spring, fade as mfade, go, put, scale as mscale};
        self.stage.SetCenterPoint(Vector3 { x: width_px / 2.0, y: 0.0, z: 0.0 })?;
        let sv: Visual = self.stage.cast()?;
        let pv: Visual = self.panel_stage.cast()?;
        let pobj: CompositionObject = self.panel_stage.cast()?;
        // Reset panel_stage in case a previous tab slide was mid-flight.
        put(&pobj, "Offset.X", 0.0)?;
        mscale(&pv, None, 1.0, None, Duration::ZERO)?;
        mfade(&pv, None, 1.0, Duration::from_millis(1), Duration::ZERO)?;
        if !animate {
            mscale(&sv, None, 1.0, None, Duration::ZERO)?;
            put(&pobj, "Offset.Y", 0.0)?;
            mfade(&sv, None, 1.0, Duration::from_millis(1), Duration::ZERO)?;
            return Ok(());
        }
        let sp = Some(Spring::new(18.0 / self.pace, 0.80));
        mscale(&sv, Some(0.94), 1.0, sp, Duration::ZERO)?;
        go(&pobj, "Offset.Y", Some(-10.0 * scale_dpi), 0.0, sp, Duration::ZERO)?;
        mfade(&sv, Some(0.0), 1.0, Duration::from_millis((150.0 * self.pace) as u64), Duration::from_millis((25.0 * self.pace) as u64))
    }

    /// Crisp critically-damped collapse exit on `stage`.
    pub fn animate_collapse(&self, width_px: f32, scale_dpi: f32, animate: bool) -> Result<()> {
        use crate::taskbar::motion::{Spring, fade as mfade, go, scale as mscale};
        self.stage.SetCenterPoint(Vector3 { x: width_px / 2.0, y: 0.0, z: 0.0 })?;
        let sv: Visual = self.stage.cast()?;
        let pobj: CompositionObject = self.panel_stage.cast()?;
        if !animate {
            return mfade(&sv, None, 0.0, Duration::from_millis(1), Duration::ZERO);
        }
        let sp = Some(Spring::new(22.0 / self.pace, 1.0));
        mscale(&sv, None, 0.96, sp, Duration::ZERO)?;
        go(&pobj, "Offset.Y", None, -6.0 * scale_dpi, sp, Duration::ZERO)?;
        mfade(&sv, None, 0.0, Duration::from_millis((85.0 * self.pace) as u64), Duration::ZERO)
    }

    /// Restores `stage` and `panel_stage` to neutral transforms (for closed pill / clock / music).
    pub fn reset_stage(&self) -> Result<()> {
        use crate::taskbar::motion::{fade as mfade, put, scale as mscale};
        let sv: Visual = self.stage.cast()?;
        let pv: Visual = self.panel_stage.cast()?;
        let pobj: CompositionObject = self.panel_stage.cast()?;
        mscale(&sv, None, 1.0, None, Duration::ZERO)?;
        mfade(&sv, None, 1.0, Duration::from_millis(1), Duration::ZERO)?;
        put(&pobj, "Offset.X", 0.0)?;
        put(&pobj, "Offset.Y", 0.0)?;
        mscale(&pv, None, 1.0, None, Duration::ZERO)?;
        mfade(&pv, None, 1.0, Duration::from_millis(1), Duration::ZERO)
    }

    /// Subtle drop-in + scale pop when a Dynamic Island popup (volume/brightness/caps/num) opens.
    pub fn animate_popup_in(&self, width_px: f32, scale_dpi: f32, animate: bool) -> Result<()> {
        use crate::taskbar::motion::{Spring, fade as mfade, go, put, scale as mscale};
        self.stage.SetCenterPoint(Vector3 { x: width_px / 2.0, y: 0.0, z: 0.0 })?;
        let sv: Visual = self.stage.cast()?;
        let pobj: CompositionObject = self.panel_stage.cast()?;
        put(&pobj, "Offset.X", 0.0)?;
        if !animate {
            return self.reset_stage();
        }
        let sp = Some(Spring::new(21.0 / self.pace, 0.80));
        mscale(&sv, Some(0.95), 1.0, sp, Duration::ZERO)?;
        go(&pobj, "Offset.Y", Some(-6.0 * scale_dpi), 0.0, sp, Duration::ZERO)?;
        mfade(&sv, Some(0.0), 1.0, Duration::from_millis((110.0 * self.pace) as u64), Duration::ZERO)
    }

    /// Directional inertia slide + fade on `panel_stage` when switching tabs (`dir`: +1 right, -1 left).
    pub fn slide_panel(&self, dir: f32, width_px: f32, height_px: f32, scale_dpi: f32, animate: bool) -> Result<()> {
        use crate::taskbar::motion::{Spring, fade as mfade, go, scale as mscale};
        self.panel_stage.SetCenterPoint(Vector3 { x: width_px / 2.0, y: height_px / 2.0, z: 0.0 })?;
        let pv: Visual = self.panel_stage.cast()?;
        let pobj: CompositionObject = self.panel_stage.cast()?;
        if !animate {
            return self.reset_stage();
        }
        let sp = Some(Spring::new(22.0 / self.pace, 0.86));
        go(&pobj, "Offset.X", Some(dir * 22.0 * scale_dpi), 0.0, sp, Duration::ZERO)?;
        mscale(&pv, Some(0.985), 1.0, Some(Spring::new(22.0 / self.pace, 0.92)), Duration::ZERO)?;
        mfade(&pv, Some(0.30), 1.0, Duration::from_millis((130.0 * self.pace) as u64), Duration::ZERO)
    }

    /// Independent in-place cross-fading glass highlight with 1px specular border
    /// for tiles/buttons/rows inside panels. Leaving a tile fades its highlight out
    /// in place while entering the next fades a fresh highlight in on the new tile,
    /// so the mask never drifts or chases the mouse pointer. Returns `true` if GC
    /// should be scheduled.
    pub fn set_tile_hover(&mut self, r: Option<crate::layout::RectF>, radius: f32, fill: Rgba, rim: Rgba, animate: bool) -> Result<bool> {
        use crate::taskbar::motion::fade as mfade;
        self.sweep_blooms();
        if let (Some(new_r), Some((_, _, cur_r, cur_rad))) = (r, &self.tile_hl_active) {
            let same = (new_r.x - cur_r.x).abs() < 0.25
                && (new_r.y - cur_r.y).abs() < 0.25
                && (new_r.w - cur_r.w).abs() < 0.25
                && (new_r.h - cur_r.h).abs() < 0.25
                && (radius - cur_rad).abs() < 0.25;
            if same {
                return Ok(!self.ephemeral.is_empty());
            }
        }
        if r.is_none() && self.tile_hl_active.is_none() {
            return Ok(!self.ephemeral.is_empty());
        }

        // Fade the previous tile's highlight out strictly in place.
        if let Some((old_sv, _, _, _)) = self.tile_hl_active.take() {
            if animate {
                let dur = Duration::from_millis((110.0 * self.pace) as u64);
                let ov: Visual = old_sv.cast()?;
                mfade(&ov, None, 0.0, dur, Duration::ZERO)?;
                self.ephemeral.push((self.tile_hl_layer.clone(), ov, Instant::now() + dur + Duration::from_millis(40)));
            } else {
                let _ = self.tile_hl_layer.Children().and_then(|k| k.Remove(&old_sv));
            }
        }

        if let Some(r) = r {
            let c = &self.dev_compositor;
            let sv = c.CreateShapeVisual()?;
            sv.SetOffset(Vector3 { x: r.x, y: r.y, z: 0.0 })?;
            sv.SetSize(Vector2 { x: r.w, y: r.h })?;
            sv.SetBorderMode(CompositionBorderMode::Soft)?;
            let geo = c.CreateRoundedRectangleGeometry()?;
            let w = (r.w - 1.0).max(1.0);
            let h = (r.h - 1.0).max(1.0);
            let q = (radius - 0.5).max(0.0).min(w / 2.0).min(h / 2.0);
            geo.SetOffset(Vector2 { x: 0.5, y: 0.5 })?;
            geo.SetSize(Vector2 { x: w, y: h })?;
            geo.SetCornerRadius(Vector2 { x: q, y: q })?;
            let shape = c.CreateSpriteShapeWithGeometry(&geo)?;
            shape.SetStrokeThickness(1.0)?;
            shape.SetFillBrush(&c.CreateColorBrushWithColor(color(fill))?)?;
            shape.SetStrokeBrush(&c.CreateColorBrushWithColor(color(rim))?)?;
            sv.Shapes()?.Append(&shape)?;
            self.tile_hl_layer.Children()?.InsertAtTop(&sv)?;
            let v: Visual = sv.cast()?;
            if animate {
                sv.SetOpacity(0.0)?;
                mfade(&v, Some(0.0), 1.0, Duration::from_millis((85.0 * self.pace) as u64), Duration::ZERO)?;
            } else {
                sv.SetOpacity(1.0)?;
            }
            self.tile_hl_active = Some((sv, geo, r, radius));
        }

        Ok(!self.ephemeral.is_empty())
    }

    /// Tactile squeeze on the hovered tile/button highlight (`inset_px > 0` pressed, `0` released).
    pub fn squeeze_tile_hover(&self, inset_px: f32, animate: bool) -> Result<()> {
        use crate::taskbar::motion::{Spring, go};
        let Some((_, geo, r, radius)) = &self.tile_hl_active else { return Ok(()) };
        if !animate {
            return Ok(());
        }
        let d = 0.5 + inset_px;
        let w = (r.w - 2.0 * d).max(1.0);
        let h = (r.h - 2.0 * d).max(1.0);
        let q = (*radius - d).max(0.0).min(w / 2.0).min(h / 2.0);
        let sp = if inset_px > 0.0 {
            Some(Spring::new(32.0 / self.pace, 1.0))
        } else {
            Some(Spring::new(25.0 / self.pace, 0.52))
        };
        let obj: CompositionObject = geo.cast()?;
        go(&obj, "Offset.X", None, d, sp, Duration::ZERO)?;
        go(&obj, "Offset.Y", None, d, sp, Duration::ZERO)?;
        go(&obj, "Size.X", None, w, sp, Duration::ZERO)?;
        go(&obj, "Size.Y", None, h, sp, Duration::ZERO)?;
        go(&obj, "CornerRadius.X", None, q, sp, Duration::ZERO)?;
        go(&obj, "CornerRadius.Y", None, q, sp, Duration::ZERO)
    }

    /// Spawns a radial click bloom inside `r_px` at `at_px` (`panel_stage` physical px).
    pub fn spawn_tile_bloom(&mut self, r_px: crate::layout::RectF, radius_px: f32, at_px: (f32, f32), col: Rgba, animate: bool) -> bool {
        self.sweep_blooms();
        if !animate {
            return false;
        }
        let dur = Duration::from_millis((400.0 * self.pace) as u64);
        if let Ok(spot) = crate::taskbar::motion::bloom(&self.dev_compositor, r_px, radius_px, at_px, col, dur)
            && self.bloom_layer.Children().and_then(|k| k.InsertAtTop(&spot)).is_ok()
            && let Ok(vis) = spot.cast::<Visual>()
        {
            self.ephemeral.push((self.bloom_layer.clone(), vis, Instant::now() + dur + Duration::from_millis(40)));
            return true;
        }
        false
    }

    pub fn sweep_blooms(&mut self) -> bool {
        let now = Instant::now();
        self.ephemeral.retain(|(parent, v, until)| {
            if now >= *until {
                let _ = parent.Children().and_then(|c| c.Remove(v));
                false
            } else {
                true
            }
        });
        !self.ephemeral.is_empty()
    }

    /// Makes its animations take `pace` times as long (1 is the usual).
    /// The content is drawn from the island's own corner and goes where the
    /// island goes (the notch, whose window has room for every size). Others
    /// draw from the window's corner.
    pub fn content_from_island(&mut self) {
        self.content_from_island = true;
    }

    /// The next `set_shape` moves the content to its new place at once, even
    /// when the shape shrinks. For new content (a popup) drawn for the new
    /// size: waiting for the shrink would show it at the old place first.
    pub fn snap_content_next_shape(&mut self) {
        self.snap_content = true;
    }

    /// A shrink has settled: the content goes where the island now is.
    pub fn settle_content(&mut self) -> Result<()> {
        match self.content_after.take() {
            Some(at) => self.anchor.InsertVector3(&HSTRING::from("at"), at),
            None => Ok(()),
        }
    }

    pub fn set_pace(&mut self, pace: f32) {
        self.pace = pace.clamp(0.25, 4.0);
    }

    pub fn set_theme(&mut self, t: &Theme) -> Result<()> {
        let c = &self.dev_compositor;
        let is_light = t.is_light_surface();
        // Dual-polarity specular glass rim:
        // - Light background: soft cool dark hairline (clean on white pages, never harsh on dark)
        // - Dark background: crisp restrained white top specular highlight
        let (rim_top, rim_bot) = if is_light {
            (Rgba(0x00, 0x00, 0x00, 0x1E), Rgba(0x00, 0x00, 0x00, 0x10))
        } else {
            (Rgba(0xFF, 0xFF, 0xFF, 0x38), Rgba(0xFF, 0xFF, 0xFF, 0x11))
        };
        let rim_grad = c.CreateLinearGradientBrush()?;
        rim_grad.SetStartPoint(Vector2 { x: 0.0, y: 0.0 })?;
        rim_grad.SetEndPoint(Vector2 { x: 0.0, y: 1.0 })?;
        rim_grad.ColorStops()?.Append(&c.CreateColorGradientStopWithOffsetAndColor(0.0, color(rim_top))?)?;
        rim_grad.ColorStops()?.Append(&c.CreateColorGradientStopWithOffsetAndColor(1.0, color(rim_bot))?)?;
        self.rim_shape.SetStrokeBrush(&rim_grad)?;
        let shoulder_rim_brush: CompositionBrush = c.CreateColorBrushWithColor(color(rim_top))?.cast()?;
        self.shoulders.set_rim_brush(&shoulder_rim_brush)?;

        match t.backdrop {
            // No blur behind (transparency effects off, or Windows 10): show
            // the desktop through a denser tint instead.
            Backdrop::Glass if !super::blur_behind() => {
                let tint: CompositionBrush = c.CreateColorBrushWithColor(color(super::glass_tint(t.tint, t.chosen)))?.cast()?;
                self.backdrop.SetBrush(None::<&CompositionBrush>)?;
                self.tint.SetBrush(&tint)?;
                self.shoulders.set_brushes(&tint, None)?;
            }
            Backdrop::Glass => {
                let back: CompositionBrush = super::acrylic::create_backdrop(c, is_light)?;
                // Vertical gradient tint scaled proportionally to tint alpha so 0% opacity
                // yields pure crystal-clear frosted blur with zero color veil.
                let delta = (f32::from(t.tint.3) * 0.12).min(12.0).round() as u8;
                let (top_c, bot_c) = if is_light {
                    (
                        Rgba(t.tint.0.saturating_add(8), t.tint.1.saturating_add(8), t.tint.2.saturating_add(8), t.tint.3.saturating_add(delta)),
                        Rgba(t.tint.0.saturating_sub(8), t.tint.1.saturating_sub(8), t.tint.2.saturating_sub(8), t.tint.3.saturating_sub(delta)),
                    )
                } else {
                    (
                        Rgba(t.tint.0.saturating_add(14), t.tint.1.saturating_add(14), t.tint.2.saturating_add(16), t.tint.3),
                        Rgba(t.tint.0.saturating_sub(6), t.tint.1.saturating_sub(6), t.tint.2.saturating_sub(6), t.tint.3.saturating_add(delta)),
                    )
                };
                let tint_grad = c.CreateLinearGradientBrush()?;
                tint_grad.SetStartPoint(Vector2 { x: 0.0, y: 0.0 })?;
                tint_grad.SetEndPoint(Vector2 { x: 0.0, y: 1.0 })?;
                tint_grad.ColorStops()?.Append(&c.CreateColorGradientStopWithOffsetAndColor(0.0, color(top_c))?)?;
                tint_grad.ColorStops()?.Append(&c.CreateColorGradientStopWithOffsetAndColor(1.0, color(bot_c))?)?;
                let tint_flat: CompositionBrush = c.CreateColorBrushWithColor(color(t.tint))?.cast()?;
                self.backdrop.SetBrush(&back)?;
                self.tint.SetBrush(&tint_grad)?;
                self.shoulders.set_brushes(&back, Some(&tint_flat))?;
            }
            Backdrop::Solid => {
                let back: CompositionBrush = c.CreateColorBrushWithColor(color(t.tint))?.cast()?;
                self.backdrop.SetBrush(&back)?;
                self.tint.SetBrush(None::<&CompositionBrush>)?;
                self.shoulders.set_brushes(&back, None)?;
            }
        }
        Ok(())
    }

    /// Enables a `smooth`-style dual-falloff SDF nine-grid drop shadow behind `island`.
    /// Call on floating surfaces whose window reserves `SHADOW_PAD_DIP` around `island`.
    pub fn enable_shadow(&mut self, dev: &RenderDevice, scale: f32, is_light: bool) -> Result<()> {
        let c = &self.dev_compositor;
        let reach = (SHADOW_PAD_DIP * scale).round().max(8.0);
        let corner = (14.0 * scale).round().max(4.0);
        let inset = reach + corner;
        let n = (inset * 2.0) as u32 + 2;
        let strength = if is_light { 0.28 } else { 0.48 };
        let px = sdf_shadow_pixels(n, reach, corner, strength);

        let surf = dev.create_surface(n as f32, n as f32)?;
        unsafe {
            let interop: ICompositionDrawingSurfaceInterop = surf.cast()?;
            let mut offset = POINT::default();
            let ctx: ID2D1DeviceContext = interop.BeginDraw(None, &mut offset)?;
            ctx.Clear(None);
            let props = D2D1_BITMAP_PROPERTIES1 {
                pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
                dpiX: 96.0,
                dpiY: 96.0,
                ..Default::default()
            };
            let bmp = ctx.CreateBitmap(D2D_SIZE_U { width: n, height: n }, Some(px.as_ptr().cast()), n * 4, &props)?;
            let dst = D2D_RECT_F {
                left: offset.x as f32,
                top: offset.y as f32,
                right: offset.x as f32 + n as f32,
                bottom: offset.y as f32 + n as f32,
            };
            ctx.DrawBitmap(&bmp, Some(&dst), 1.0, D2D1_INTERPOLATION_MODE_LINEAR, None, None);
            interop.EndDraw()?;
        }

        let sb = c.CreateSurfaceBrushWithSurface(&surf)?;
        sb.SetStretch(CompositionStretch::Fill)?;
        let nine = c.CreateNineGridBrush()?;
        nine.SetInsets(inset)?;
        nine.SetSource(&sb)?;
        self.shadow.SetBrush(&nine)?;
        self.shadow_reach = Some(reach);
        let (hang, sh) = self.clip_mode.unwrap_or((None, 0.0));
        self.bind_shadow(hang, sh)?;
        self.shadow.SetIsVisible(true)
    }

    fn bind_shadow(&self, hang: Option<Edge>, sh: f32) -> Result<()> {
        let Some(reach) = self.shadow_reach else {
            return Ok(());
        };
        let c = &self.dev_compositor;
        let drop_y = (reach * 0.18).round();
        let (off_expr, sz_expr) = match hang {
            Some(Edge::Left | Edge::Right) => (
                format!("Vector3(island.Offset.X - {reach}, island.Offset.Y + s - {reach} + {drop_y}, 0)"),
                format!("Vector2(island.Size.X + {}, Max(1.0, island.Size.Y - 2.0 * s) + {})", reach * 2.0, reach * 2.0),
            ),
            _ => (
                format!("Vector3(island.Offset.X + s - {reach}, island.Offset.Y - {reach} + {drop_y}, 0)"),
                format!("Vector2(Max(1.0, island.Size.X - 2.0 * s) + {}, island.Size.Y + {})", reach * 2.0, reach * 2.0),
            ),
        };
        let off = c.CreateExpressionAnimationWithExpression(&HSTRING::from(off_expr))?;
        off.SetReferenceParameter(&HSTRING::from("island"), &self.island)?;
        off.SetScalarParameter(&HSTRING::from("s"), sh)?;
        self.shadow.StartAnimation(&HSTRING::from("Offset"), &off)?;

        let sz = c.CreateExpressionAnimationWithExpression(&HSTRING::from(sz_expr))?;
        sz.SetReferenceParameter(&HSTRING::from("island"), &self.island)?;
        sz.SetScalarParameter(&HSTRING::from("s"), sh)?;
        self.shadow.StartAnimation(&HSTRING::from("Size"), &sz)
    }

    /// Shows or hides the whole island (fullscreen apps, tray "Pause").
    pub fn set_visible(&self, visible: bool) -> Result<()> {
        self.root.SetIsVisible(visible)
    }

    pub fn is_seen(&self) -> bool {
        self.seen
    }

    /// Fades the whole island out or in; its window stays, so the pointer can
    /// still call it. Without `animate`, at once.
    pub fn set_seen(&mut self, seen: bool, animate: bool) -> Result<()> {
        if seen == self.seen {
            return Ok(());
        }
        self.seen = seen;
        // Coming back is quick: a popup or the open island is on its way.
        let ms = if !animate { 1 } else if seen { SEEN_IN_MS } else { SEEN_OUT_MS };
        self.root.StartAnimation(&HSTRING::from("Opacity"), &fade(&self.dev_compositor, self.pace, if seen { 1.0 } else { 0.0 }, ms)?)
    }

    /// Sets the island's size, its offset inside the window and its corner
    /// radius (all physical pixels). An island that `hang`s from an edge has
    /// square corners on that edge (flush with the screen) and, with
    /// `shoulder` > 0, curved shoulders at both ends of the body there.
    /// With `animate`, the compositor springs to the new values and
    /// `WM_APP_ANIM_DONE` is posted when it settles.
    /// Binds `geometry.Offset` and `geometry.Size` directly to the pixel-snapped
    /// `island.Size` and `motion.radius` so the body clip stays locked to the
    /// shoulder pieces on every frame with zero phase drift or sub-pixel seam.
    fn bind_body_clip(&mut self, hang: Option<Edge>, sh: f32) -> Result<()> {
        if self.clip_mode == Some((hang, sh)) {
            return Ok(());
        }
        let (off_expr, size_expr) = match hang {
            None => ("Vector2(s, 0)", "Vector2(Max(1.0, island.Size.X - 2.0 * s), Max(1.0, island.Size.Y))"),
            Some(Edge::Top) => ("Vector2(s, -m.radius.Y)", "Vector2(Max(1.0, island.Size.X - 2.0 * s), Max(1.0, island.Size.Y + m.radius.Y))"),
            Some(Edge::Bottom) => ("Vector2(s, 0)", "Vector2(Max(1.0, island.Size.X - 2.0 * s), Max(1.0, island.Size.Y + m.radius.Y))"),
            Some(Edge::Left) => ("Vector2(-m.radius.X, s)", "Vector2(Max(1.0, island.Size.X + m.radius.X), Max(1.0, island.Size.Y - 2.0 * s))"),
            Some(Edge::Right) => ("Vector2(0, s)", "Vector2(Max(1.0, island.Size.X + m.radius.X), Max(1.0, island.Size.Y - 2.0 * s))"),
        };
        let c = &self.dev_compositor;
        let off = c.CreateExpressionAnimationWithExpression(&HSTRING::from(off_expr))?;
        off.SetReferenceParameter(&HSTRING::from("m"), &self.motion)?;
        off.SetScalarParameter(&HSTRING::from("s"), sh)?;
        self.geometry.StartAnimation(&HSTRING::from("Offset"), &off)?;

        let sz = c.CreateExpressionAnimationWithExpression(&HSTRING::from(size_expr))?;
        sz.SetReferenceParameter(&HSTRING::from("island"), &self.island)?;
        sz.SetReferenceParameter(&HSTRING::from("m"), &self.motion)?;
        sz.SetScalarParameter(&HSTRING::from("s"), sh)?;
        self.geometry.StartAnimation(&HSTRING::from("Size"), &sz)?;

        // Match the hardware-vector 1px glass rim to both floating and hanging shapes.
        let (rim_off_expr, rim_sz_expr) = match hang {
            None => (
                "Vector2(island.Offset.X + s + 0.5, island.Offset.Y + 0.5)",
                "Vector2(Max(0.0, island.Size.X - 2.0 * s - 1.0), Max(0.0, island.Size.Y - 1.0))",
            ),
            Some(Edge::Top) => (
                "Vector2(island.Offset.X + s + 0.5, island.Offset.Y - m.radius.Y + 0.5)",
                "Vector2(Max(0.0, island.Size.X - 2.0 * s - 1.0), Max(0.0, island.Size.Y + m.radius.Y - 1.0))",
            ),
            Some(Edge::Bottom) => (
                "Vector2(island.Offset.X + s + 0.5, island.Offset.Y + 0.5)",
                "Vector2(Max(0.0, island.Size.X - 2.0 * s - 1.0), Max(0.0, island.Size.Y + m.radius.Y - 1.0))",
            ),
            Some(Edge::Left) => (
                "Vector2(island.Offset.X - m.radius.X + 0.5, island.Offset.Y + s + 0.5)",
                "Vector2(Max(0.0, island.Size.X + m.radius.X - 1.0), Max(0.0, island.Size.Y - 2.0 * s - 1.0))",
            ),
            Some(Edge::Right) => (
                "Vector2(island.Offset.X + 0.5, island.Offset.Y + s + 0.5)",
                "Vector2(Max(0.0, island.Size.X + m.radius.X - 1.0), Max(0.0, island.Size.Y - 2.0 * s - 1.0))",
            ),
        };
        let roff = c.CreateExpressionAnimationWithExpression(&HSTRING::from(rim_off_expr))?;
        roff.SetReferenceParameter(&HSTRING::from("island"), &self.island)?;
        roff.SetReferenceParameter(&HSTRING::from("m"), &self.motion)?;
        roff.SetScalarParameter(&HSTRING::from("s"), sh)?;
        self.rim_geo.StartAnimation(&HSTRING::from("Offset"), &roff)?;

        let rsz = c.CreateExpressionAnimationWithExpression(&HSTRING::from(rim_sz_expr))?;
        rsz.SetReferenceParameter(&HSTRING::from("island"), &self.island)?;
        rsz.SetReferenceParameter(&HSTRING::from("m"), &self.motion)?;
        rsz.SetScalarParameter(&HSTRING::from("s"), sh)?;
        self.rim_geo.StartAnimation(&HSTRING::from("Size"), &rsz)?;

        // Clip the body rim right at the shoulder tangent line so it never
        // intrudes across the seam between the pill body and concave shoulders.
        if sh > 0.0 && let Some(edge) = hang {
            let (clip_off, clip_sz) = match edge {
                Edge::Top => (
                    "Vector2(0, island.Offset.Y + s)",
                    "Vector2(island.Offset.X + island.Size.X + 100.0, island.Size.Y + 100.0)",
                ),
                Edge::Bottom => (
                    "Vector2(0, 0)",
                    "Vector2(island.Offset.X + island.Size.X + 100.0, Max(0.0, island.Offset.Y + island.Size.Y - s))",
                ),
                Edge::Left => (
                    "Vector2(island.Offset.X + s, 0)",
                    "Vector2(island.Size.X + 100.0, island.Offset.Y + island.Size.Y + 100.0)",
                ),
                Edge::Right => (
                    "Vector2(0, 0)",
                    "Vector2(Max(0.0, island.Offset.X + island.Size.X - s), island.Offset.Y + island.Size.Y + 100.0)",
                ),
            };
            let rect = c.CreateRectangleGeometry()?;
            let co = c.CreateExpressionAnimationWithExpression(&HSTRING::from(clip_off))?;
            co.SetReferenceParameter(&HSTRING::from("island"), &self.island)?;
            co.SetScalarParameter(&HSTRING::from("s"), sh)?;
            rect.StartAnimation(&HSTRING::from("Offset"), &co)?;
            let cs = c.CreateExpressionAnimationWithExpression(&HSTRING::from(clip_sz))?;
            cs.SetReferenceParameter(&HSTRING::from("island"), &self.island)?;
            cs.SetScalarParameter(&HSTRING::from("s"), sh)?;
            rect.StartAnimation(&HSTRING::from("Size"), &cs)?;
            self.rim.SetClip(&c.CreateGeometricClipWithGeometry(&rect)?)?;
        } else {
            self.rim.SetClip(None::<&CompositionClip>)?;
        }

        self.bind_shadow(hang, sh)?;
        self.clip_mode = Some((hang, sh));
        Ok(())
    }

    pub fn set_shape(&mut self, size: Vector2, offset: Vector2, radius: f32, hang: Option<Edge>, shoulder: f32, animate: bool) -> Result<()> {
        let rad = radius.round();
        let r = Vector2 { x: rad, y: rad };
        let off3 = Vector3 { x: offset.x, y: offset.y, z: 0.0 };
        let sh = if hang.is_some() { shoulder.round() } else { 0.0 };
        self.shoulders.set_size(hang.unwrap_or(Edge::Top), sh)?;
        self.rim.SetIsVisible(rad > 0.0)?;
        self.bind_body_clip(hang, sh)?;
        let snap = std::mem::take(&mut self.snap_content);
        if self.content_from_island {
            let shrinks = animate && !snap && size.x * size.y < self.shape_size.x * self.shape_size.y;
            if shrinks {
                self.content_after = Some(off3);
            } else {
                self.content_after = None;
                self.anchor.InsertVector3(&HSTRING::from("at"), off3)?;
            }
        }
        let shrinking = size.x * size.y < self.shape_size.x * self.shape_size.y;
        self.shape_size = size;
        let c = &self.dev_compositor;
        if !animate {
            self.motion.InsertVector2(&HSTRING::from("size"), size)?;
            self.motion.InsertVector3(&HSTRING::from("offset"), off3)?;
            self.motion.InsertVector2(&HSTRING::from("radius"), r)?;
            self.motion.StartAnimation(&HSTRING::from("size"), &at_once2(c, size)?)?;
            self.motion.StartAnimation(&HSTRING::from("offset"), &at_once3(c, off3)?)?;
            return self.motion.StartAnimation(&HSTRING::from("radius"), &at_once2(c, r)?);
        }

        // Asymmetric springs: subtle organic settle on expand (`zeta=0.84`, ~0.8% micro-overshoot
        // safely inside the window's overshoot pad so the 1px rim never clips) and critically
        // damped (`zeta=1.0`) on shrink. Radius blooms briskly with `zeta=1.0` so corners morph
        // smoothly in lockstep with size rather than lagging behind and snapping late.
        let (damping, period_100ns) = if shrinking { (1.0_f32, 480_000_i64) } else { (0.84_f32, 540_000_i64) };
        let batch = c.CreateScopedBatch(CompositionBatchTypes::Animation)?;
        self.motion.StartAnimation(&HSTRING::from("size"), &spring2_tuned(c, self.pace, damping, period_100ns, size)?)?;
        self.motion.StartAnimation(&HSTRING::from("offset"), &spring3_tuned(c, self.pace, damping, period_100ns, off3)?)?;
        self.motion.StartAnimation(&HSTRING::from("radius"), &spring2_tuned(c, self.pace, 1.0, 360_000, r)?)?;
        batch.End()?;

        let hwnd = self.hwnd;
        batch.Completed(&TypedEventHandler::new(move |_, _| {
            unsafe {
                let _ = PostMessageW(Some(HWND(hwnd as *mut _)), WM_APP_ANIM_DONE, WPARAM(0), LPARAM(0));
            }
            Ok(())
        }))?;
        Ok(())
    }

    /// Moves the hover highlight to `r` (physical px, window coordinates),
    /// gliding there with the island's spring if it is already showing;
    /// `None` fades it out.
    pub fn set_highlight(&mut self, r: Option<crate::layout::RectF>, radius: f32, col: Rgba) -> Result<()> {
        self.highlight(r, radius, col, true)
    }

    /// As `set_highlight`, but it jumps to its new place at once instead of
    /// gliding: a menu's row keeps up with a pointer run down its lines.
    pub fn set_highlight_now(&mut self, r: Option<crate::layout::RectF>, radius: f32, col: Rgba) -> Result<()> {
        self.highlight(r, radius, col, false)
    }

    /// The highlight under the pointer in the open island: it appears where
    /// the pointer is and never travels. Without `animate` (Windows' own
    /// animation switch is off) it also appears and goes at once.
    pub fn set_hover(&mut self, r: Option<crate::layout::RectF>, radius: f32, col: Rgba, animate: bool) -> Result<()> {
        self.highlight_fading(r, radius, col, false, if animate { HIGHLIGHT_FADE_MS } else { 1 })
    }

    /// Puts the scrollbar's thumb at `r` (physical px, from the content's
    /// corner), or hides it. With `wake` it shows at once and fades out again
    /// a moment later; without, it keeps what it is doing. The compositor
    /// does the fading, so the app has no timer for it.
    pub fn set_scrollbar(&self, r: Option<crate::layout::RectF>, radius: f32, col: Rgba, wake: bool, animate: bool) -> Result<()> {
        let c = &self.dev_compositor;
        let opacity = HSTRING::from("Opacity");
        let Some(r) = r else {
            return self.bar.StartAnimation(&opacity, &fade(c, self.pace, 0.0, if animate { HIGHLIGHT_FADE_MS } else { 1 })?);
        };
        let off = Vector3 { x: r.x, y: r.y, z: 0.0 };
        let size = Vector2 { x: r.w, y: r.h };
        self.bar.SetBrush(&c.CreateColorBrushWithColor(color(col))?)?;
        self.bar_geo.SetCornerRadius(Vector2 { x: radius, y: radius })?;
        self.bar.SetOffset(off)?;
        self.bar.SetSize(size)?;
        self.bar.StartAnimation(&HSTRING::from("Offset"), &at_once3(c, off)?)?;
        self.bar.StartAnimation(&HSTRING::from("Size"), &at_once2(c, size)?)?;
        if wake {
            // Fully there for a while, then gone.
            let ms = if animate { 1300 } else { 600 };
            let a = c.CreateScalarKeyFrameAnimation()?;
            a.InsertKeyFrame(0.0, 1.0)?;
            a.InsertKeyFrame(if animate { 0.7 } else { 0.999 }, 1.0)?;
            a.InsertKeyFrame(1.0, 0.0)?;
            a.SetDuration(TimeSpan { duration: ms * 10_000 })?;
            self.bar.StartAnimation(&opacity, &a)?;
        }
        Ok(())
    }

    fn highlight(&mut self, r: Option<crate::layout::RectF>, radius: f32, col: Rgba, glide: bool) -> Result<()> {
        self.highlight_fading(r, radius, col, glide, HIGHLIGHT_FADE_MS)
    }

    fn highlight_fading(&mut self, r: Option<crate::layout::RectF>, radius: f32, col: Rgba, glide: bool, fade_ms: i64) -> Result<()> {
        let c = &self.dev_compositor;
        let Some(r) = r else {
            if self.hl_on {
                self.hl_on = false;
                self.hl.StartAnimation(&HSTRING::from("Opacity"), &fade(c, self.pace, 0.0, fade_ms)?)?;
            }
            return Ok(());
        };
        self.hl.SetBrush(&c.CreateColorBrushWithColor(color(col))?)?;
        self.hl_geo.SetCornerRadius(Vector2 { x: radius, y: radius })?;
        let off = Vector3 { x: r.x, y: r.y, z: 0.0 };
        let size = Vector2 { x: r.w, y: r.h };
        if self.hl_on && glide {
            self.hl.StartAnimation(&HSTRING::from("Offset"), &spring3(c, self.pace, off)?)?;
            self.hl.StartAnimation(&HSTRING::from("Size"), &spring2(c, self.pace, size)?)?;
        } else {
            self.hl.SetOffset(off)?;
            self.hl.SetSize(size)?;
            self.hl.StartAnimation(&HSTRING::from("Offset"), &at_once3(c, off)?)?;
            self.hl.StartAnimation(&HSTRING::from("Size"), &at_once2(c, size)?)?;
            if !self.hl_on {
                self.hl.StartAnimation(&HSTRING::from("Opacity"), &fade(c, self.pace, 1.0, fade_ms)?)?;
            }
            self.hl_on = true;
        }
        Ok(())
    }

    /// Moves the active tab indicator dot to `r` (physical px, from the content's
    /// corner), springing with a liquid droplet horizontal stretch on tab switch.
    pub fn set_tab_dot(&mut self, r: Option<crate::layout::RectF>, radius: f32, col: Rgba, animate: bool) -> Result<()> {
        let c = &self.dev_compositor;
        let Some(r) = r else {
            if self.tab_dot_on {
                self.tab_dot_on = false;
                self.tab_dot.SetOpacity(0.0)?;
            }
            return Ok(());
        };
        self.tab_dot.SetBrush(&c.CreateColorBrushWithColor(color(col))?)?;
        self.tab_dot_geo.SetCornerRadius(Vector2 { x: radius, y: radius })?;
        self.tab_dot.SetCenterPoint(Vector3 { x: r.w / 2.0, y: r.h / 2.0, z: 0.0 })?;
        let off = Vector3 { x: r.x, y: r.y, z: 0.0 };
        let size = Vector2 { x: r.w, y: r.h };
        if self.tab_dot_on && animate {
            self.tab_dot.StartAnimation(&HSTRING::from("Offset"), &spring3_tuned(c, self.pace, 0.74, 520_000, off)?)?;
            self.tab_dot.StartAnimation(&HSTRING::from("Size"), &at_once2(c, size)?)?;
            // Liquid droplet stretch mid-flight: 1.0 -> 2.8 -> 0.92 -> 1.0 around center.
            let stretch = c.CreateScalarKeyFrameAnimation()?;
            let ease_out = c.CreateCubicBezierEasingFunction(Vector2 { x: 0.2, y: 0.8 }, Vector2 { x: 0.4, y: 1.0 })?;
            let ease_in = c.CreateCubicBezierEasingFunction(Vector2 { x: 0.4, y: 0.0 }, Vector2 { x: 0.6, y: 1.0 })?;
            stretch.InsertKeyFrame(0.0, 1.0)?;
            stretch.InsertKeyFrameWithEasingFunction(0.32, 2.8, &ease_out)?;
            stretch.InsertKeyFrameWithEasingFunction(0.74, 0.90, &ease_in)?;
            stretch.InsertKeyFrameWithEasingFunction(1.0, 1.0, &ease_out)?;
            stretch.SetDuration(TimeSpan { duration: ((240.0 * self.pace) as i64).max(1) * 10_000 })?;
            let obj: CompositionObject = self.tab_dot.cast()?;
            obj.StartAnimation(&HSTRING::from("Scale.X"), &stretch)?;
        } else {
            self.tab_dot.SetOffset(off)?;
            self.tab_dot.SetSize(size)?;
            self.tab_dot.SetScale(Vector3 { x: 1.0, y: 1.0, z: 1.0 })?;
            self.tab_dot.StartAnimation(&HSTRING::from("Offset"), &at_once3(c, off)?)?;
            self.tab_dot.StartAnimation(&HSTRING::from("Size"), &at_once2(c, size)?)?;
            self.tab_dot.SetOpacity(1.0)?;
            self.tab_dot_on = true;
        }
        Ok(())
    }

    /// Springs the whole visual to `by` px from its place, fading to
    /// `opacity`. With `notify`, `WM_APP_ANIM_DONE` is posted when it
    /// settles.
    pub fn slide(&self, by: Vector2, opacity: f32, notify: bool) -> Result<()> {
        let c = &self.dev_compositor;
        let to = Vector3 { x: by.x, y: by.y, z: 0.0 };
        // Retreating (opacity == 0): critically damped sink (`zeta=1.0`, no bounce).
        // Emerging (opacity > 0): lively spring (`zeta=0.72`).
        let (damping, period_100ns) = if opacity <= 0.01 { (1.0_f32, 416_000_i64) } else { (0.72_f32, 420_000_i64) };
        let batch = c.CreateScopedBatch(CompositionBatchTypes::Animation)?;
        self.root.StartAnimation(&HSTRING::from("Offset"), &spring3_tuned(c, self.pace, damping, period_100ns, to)?)?;
        self.root.StartAnimation(&HSTRING::from("Opacity"), &fade(c, self.pace, opacity, SLIDE_FADE_MS)?)?;
        batch.End()?;
        if notify {
            let hwnd = self.hwnd;
            batch.Completed(&TypedEventHandler::new(move |_, _| {
                unsafe {
                    let _ = PostMessageW(Some(HWND(hwnd as *mut _)), WM_APP_ANIM_DONE, WPARAM(0), LPARAM(0));
                }
                Ok(())
            }))?;
        }
        Ok(())
    }

    /// Springs the whole visual in from `origin` (px, from the window's
    /// corner), growing and fading in; with `open` false, shrinks it back
    /// toward `origin` and fades it out.
    pub fn pop(&self, origin: Vector2, open: bool) -> Result<()> {
        let c = &self.dev_compositor;
        self.root.SetCenterPoint(Vector3 { x: origin.x, y: origin.y, z: 0.0 })?;
        let small = Vector3 { x: POP_SCALE, y: POP_SCALE, z: 1.0 };
        if open {
            self.root.SetOpacity(0.0)?;
            self.root.SetScale(small)?;
            self.root.StartAnimation(&HSTRING::from("Scale"), &spring3(c, self.pace, Vector3 { x: 1.0, y: 1.0, z: 1.0 })?)?;
            self.root.StartAnimation(&HSTRING::from("Opacity"), &fade(c, self.pace, 1.0, POP_IN_MS)?)
        } else {
            self.root.StartAnimation(&HSTRING::from("Scale"), &spring3(c, self.pace, small)?)?;
            self.root.StartAnimation(&HSTRING::from("Opacity"), &fade(c, self.pace, 0.0, POP_OUT_MS)?)
        }
    }

    /// Sets the content layer's opacity at once (stops any running fade).
    pub fn set_content_opacity(&self, v: f32) -> Result<()> {
        self.content.StopAnimation(&HSTRING::from("Opacity"))?;
        self.content.SetOpacity(v)
    }

    /// Fades the content layer to `to` over `duration_ms`, after `delay_ms`.
    pub fn fade_content(&self, to: f32, duration_ms: i64, delay_ms: i64) -> Result<()> {
        let a = self.dev_compositor.CreateScalarKeyFrameAnimation()?;
        a.InsertKeyFrame(1.0, to)?;
        a.SetDuration(TimeSpan { duration: duration_ms * 10_000 })?;
        a.SetDelayTime(TimeSpan { duration: delay_ms * 10_000 })?;
        self.content.StartAnimation(&HSTRING::from("Opacity"), &a)
    }

    /// Shows animated equaliser bars at `(x, y)` (physical px, island-relative),
    /// `h` tall, in `color`; `None` hides and stops them.
    pub fn set_bars(&mut self, place: Option<(f32, f32, f32, f32, Rgba)>) -> Result<()> {
        const DURATIONS_MS: [i64; 4] = [820, 640, 960, 720];
        let Some((x, y, h, scale, col)) = place else {
            if self.bars_on {
                for b in &self.bar_sprites {
                    b.StopAnimation(&HSTRING::from("Scale.Y"))?;
                }
                self.bars.SetIsVisible(false)?;
                self.bars_on = false;
            }
            return Ok(());
        };
        let c = &self.dev_compositor;
        while self.bar_sprites.len() < DURATIONS_MS.len() {
            let b = c.CreateSpriteVisual()?;
            self.bars.Children()?.InsertAtTop(&b)?;
            self.bar_sprites.push(b);
        }
        let (w, gap) = (3.0 * scale, 2.5 * scale);
        self.bars.SetOffset(Vector3 { x, y, z: 0.0 })?;
        for (i, b) in self.bar_sprites.iter().enumerate() {
            b.SetBrush(&c.CreateColorBrushWithColor(color(col))?)?;
            b.SetSize(Vector2 { x: w, y: h })?;
            b.SetOffset(Vector3 { x: i as f32 * (w + gap), y: 0.0, z: 0.0 })?;
            b.SetCenterPoint(Vector3 { x: w / 2.0, y: h / 2.0, z: 0.0 })?;
            if !self.bars_on {
                let a = c.CreateScalarKeyFrameAnimation()?;
                a.InsertKeyFrame(0.0, 0.3)?;
                a.InsertKeyFrame(0.5, 1.0)?;
                a.InsertKeyFrame(1.0, 0.3)?;
                a.SetDuration(TimeSpan { duration: DURATIONS_MS[i] * 10_000 })?;
                a.SetIterationBehavior(AnimationIterationBehavior::Forever)?;
                b.StartAnimation(&HSTRING::from("Scale.Y"), &a)?;
            }
        }
        self.bars.SetIsVisible(true)?;
        self.bars_on = true;
        Ok(())
    }

    /// Resizes the content drawing surface (physical pixels) and the visual showing it.
    pub fn resize_content(&mut self, dev: &RenderDevice, w: f32, h: f32) -> Result<()> {
        self.surface = dev.create_surface(w, h)?;
        let brush = self.dev_compositor.CreateSurfaceBrushWithSurface(&self.surface)?;
        brush.SetStretch(CompositionStretch::None)?;
        brush.SetHorizontalAlignmentRatio(0.0)?;
        brush.SetVerticalAlignmentRatio(0.0)?;
        self.content.SetBrush(&brush)?;
        self.content.SetSize(Vector2 { x: w, y: h })
    }

    pub fn content_surface(&self) -> &CompositionDrawingSurface {
        &self.surface
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::{RectF, RectI};
    use std::time::{Duration, Instant};
    use windows::Win32::UI::WindowsAndMessaging::*;
    use windows::core::w;

    const W: i32 = 420;
    const H: i32 = 60;

    /// Lets the compositor work for `ms`.
    fn wait(ms: u64) {
        let end = Instant::now() + Duration::from_millis(ms);
        while Instant::now() < end {
            unsafe {
                let mut m = MSG::default();
                while PeekMessageW(&mut m, None, 0, 0, PM_REMOVE).as_bool() {
                    DispatchMessageW(&m);
                }
            }
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    /// The box around everything red in the window.
    fn red(at: RectI) -> Option<(i32, i32, i32, i32)> {
        let shot = crate::tools::capture::grab(at).unwrap();
        let mut b: Option<(i32, i32, i32, i32)> = None;
        for (k, p) in shot.px.chunks_exact(4).enumerate() {
            if p[2] > 200 && p[1] < 60 && p[0] < 60 {
                let (x, y) = (k as i32 % W, k as i32 / W);
                b = Some(b.map_or((x, y, x + 1, y + 1), |b| (b.0.min(x), b.1.min(y), b.2.max(x + 1), b.3.max(y + 1))));
            }
        }
        b
    }

    /// A small black window with nothing in it, in the corner of the screen.
    struct Stage {
        dev: RenderDevice,
        hwnd: HWND,
        at: RectI,
        _queue: windows::System::DispatcherQueueController,
    }

    impl Stage {
        fn new() -> (Stage, IslandVisual) {
            let _queue = crate::ui_thread().unwrap();
            let dev = RenderDevice::new().unwrap();
            let at = RectI { left: 40, top: 200, right: 40 + W, bottom: 200 + H };
            let ex = WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_TRANSPARENT | WS_EX_NOREDIRECTIONBITMAP;
            let hwnd =
                unsafe { CreateWindowExW(ex, w!("Static"), w!("PixelPerch test"), WS_POPUP, at.left, at.top, W, H, None, None, None, None).unwrap() };
            let mut v = IslandVisual::new(&dev, hwnd).unwrap();
            v.resize_content(&dev, W as f32, H as f32).unwrap();
            unsafe {
                SetWindowPos(hwnd, Some(HWND_TOPMOST), at.left, at.top, W, H, SWP_SHOWWINDOW | SWP_NOACTIVATE).unwrap();
            }
            (Stage { dev, hwnd, at, _queue }, v)
        }
    }

    impl Drop for Stage {
        fn drop(&mut self) {
            unsafe {
                let _ = DestroyWindow(self.hwnd);
            }
        }
    }

    /// Where the memory goes that scrolling takes. Run:
    /// cargo test live_memory_of_scrolling -- --ignored --nocapture
    #[test]
    #[ignore = "measures memory, for a minute"]
    fn live_memory_of_scrolling() {
        use crate::render::device::tests::memory;
        use crate::ui::painter::{TextCache, TextStyle, draw_on};
        println!("at first: {}", memory());
        let (stage, mut v) = Stage::new();
        println!("device: {}", memory());
        v.resize_content(&stage.dev, 1400.0, 620.0).unwrap();
        let (cache, theme) = (TextCache::default(), Theme::default());
        let draw = |from: usize, n: usize, what: u32| {
            for f in from..from + n {
                draw_on(v.content_surface(), &stage.dev.dwrite, &cache, &theme, 2.0, |p| {
                    for k in 0..14 {
                        let y = k as f32 * 22.0 - (f % 97) as f32 * 0.37;
                        let r = RectF { x: 10.0, y, w: 600.0, h: 20.0 };
                        if what & 1 != 0 {
                            p.round_rect(r, 6.0, Rgba(60, 60, 60, 255));
                        }
                        if what & 2 != 0 {
                            p.text(&format!("A line of a list, number {}", k + f / 40), r, &TextStyle { size: 12.5, ..TextStyle::default() });
                        }
                    }
                })
                .unwrap();
                wait(4);
            }
        };
        for (what, name) in [(0, "nothing"), (1, "boxes"), (2, "text"), (3, "both")] {
            for part in 0..3 {
                draw(part * 400, 400, what);
                println!("{name}, {} frames: {}", (part + 1) * 400, memory());
            }
        }
        stage.dev.rest();
        println!("rested: {}", memory());
        wait(3000);
        println!("3 s later: {}", memory());
    }

    fn solid(c: Rgba) -> Theme {
        Theme { backdrop: Backdrop::Solid, tint: c, ..Theme::default() }
    }

    const RED: Rgba = Rgba(255, 0, 0, 255);

    #[test]
    #[ignore = "shows a window and reads its pixels"]
    fn live_highlight_is_where_it_was_put() {
        let (stage, mut v) = Stage::new();
        v.set_theme(&solid(Rgba(0, 0, 0, 255))).unwrap();
        v.set_shape(Vector2 { x: W as f32, y: H as f32 }, Vector2 { x: 0.0, y: 0.0 }, 0.0, None, 0.0, false).unwrap();
        let mut show = |r: Option<(f32, f32, f32)>, ms: u64| {
            v.set_highlight(r.map(|(x, y, side)| RectF { x, y, w: side, h: side }), 8.0, RED).unwrap();
            wait(ms);
        };
        let mut wrong = Vec::new();
        // On one button, on to the next, off it for a moment, on a third.
        for (rest, gap) in [(0, 0), (0, 30), (0, 125), (130, 0), (130, 30), (130, 125), (400, 0), (400, 125)] {
            show(Some((20.0, 4.0, 48.0)), 300);
            show(Some((100.0, 4.0, 48.0)), rest);
            show(None, gap);
            show(Some((170.0, 12.0, 34.0)), 450);
            let seen = red(stage.at);
            if seen != Some((170, 12, 204, 46)) {
                wrong.push((rest, gap, seen));
            }
            show(None, 150);
        }
        assert!(wrong.is_empty(), "(rested, gap, seen): {wrong:?}");
    }

    /// The pointer going along the dock a hundred times at each speed. Takes
    /// six minutes.
    #[test]
    #[ignore = "shows a window and reads its pixels"]
    fn live_highlight_follows_the_pointer_at_every_speed() {
        let (stage, mut v) = Stage::new();
        v.set_theme(&solid(Rgba(0, 0, 0, 255))).unwrap();
        v.set_shape(Vector2 { x: W as f32, y: H as f32 }, Vector2 { x: 0.0, y: 0.0 }, 0.0, None, 0.0, false).unwrap();
        // Xorshift: the same moves every time.
        let mut seed = 0x2545_F491u32;
        let mut pick = |n: u32| {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            seed % n
        };
        let mut wrong = Vec::new();
        // How long it stays on a button, or between two (ms).
        let speeds = [("fast", 0, 60, 12), ("medium", 60, 190, 6), ("slow", 250, 650, 3)];
        for (speed, least, more, steps) in speeds.iter().flat_map(|s| std::iter::repeat_n(*s, 100)) {
            let mut last = None;
            for _ in 0..2 + pick(steps) {
                last = (pick(4) > 0).then(|| {
                    let (k, side) = (pick(8) as i32, if pick(2) == 0 { 34 } else { 48 });
                    (10 + k * 50, (H - side) / 2, side)
                });
                v.set_highlight(last.map(|(x, y, s)| RectF { x: x as f32, y: y as f32, w: s as f32, h: s as f32 }), 8.0, RED).unwrap();
                wait(u64::from(least + pick(more)));
            }
            wait(500);
            let seen = red(stage.at);
            if seen != last.map(|(x, y, s)| (x, y, x + s, y + s)) {
                wrong.push((speed, last, seen));
            }
        }
        assert!(wrong.is_empty(), "(speed, wanted, seen): {wrong:?}");
    }

    /// Put somewhere, then sprung on from there at once (the island opening
    /// from its slim line): it never starts from anywhere else.
    #[test]
    #[ignore = "shows a window and reads its pixels"]
    fn live_a_spring_starts_where_the_shape_was_put() {
        let (stage, mut v) = Stage::new();
        v.set_theme(&solid(RED)).unwrap();
        let mut wrong = Vec::new();
        for settled in [true, false] {
            v.set_shape(Vector2 { x: 60.0, y: 20.0 }, Vector2 { x: 300.0, y: 30.0 }, 0.0, None, 0.0, false).unwrap();
            wait(if settled { 300 } else { 0 });
            v.set_shape(Vector2 { x: 80.0, y: 10.0 }, Vector2 { x: 200.0, y: 40.0 }, 0.0, None, 0.0, false).unwrap();
            v.set_shape(Vector2 { x: 200.0, y: 50.0 }, Vector2 { x: 100.0, y: 5.0 }, 0.0, None, 0.0, true).unwrap();
            let start = Instant::now();
            while start.elapsed() < Duration::from_millis(400) {
                // It goes from 200 to 100, overshooting a little. Until the next
                // frame (60 Hz) the screen may still show what was there.
                let before = settled && start.elapsed() < Duration::from_millis(17);
                if let Some(seen) = red(stage.at).filter(|s| (s.0 < 85 || s.0 > 201) && !(before && s.0 == 300)) {
                    wrong.push((settled, start.elapsed().as_millis(), seen));
                }
                wait(4);
            }
            wait(600);
        }
        assert!(wrong.is_empty(), "(settled, ms, seen): {wrong:?}");
    }

    #[test]
    #[ignore = "shows a window and reads its pixels"]
    fn live_shape_is_where_it_was_put() {
        let (stage, mut v) = Stage::new();
        v.set_theme(&solid(RED)).unwrap();
        let mut shape = |x: f32, y: f32, w: f32, h: f32, animate: bool, ms: u64| {
            v.set_shape(Vector2 { x: w, y: h }, Vector2 { x, y }, 0.0, None, 0.0, animate).unwrap();
            wait(ms);
        };
        let mut wrong = Vec::new();
        for gap in [0, 30, 125, 300, 600] {
            shape(20.0, 4.0, 100.0, 40.0, false, 100);
            shape(120.0, 4.0, 140.0, 40.0, true, gap);
            shape(200.0, 14.0, 90.0, 36.0, false, 450);
            let seen = red(stage.at);
            if seen != Some((200, 14, 290, 50)) {
                wrong.push((gap, seen));
            }
            // To the very place a spring is heading for.
            shape(60.0, 8.0, 120.0, 30.0, true, gap);
            shape(60.0, 8.0, 120.0, 30.0, false, 450);
            let seen = red(stage.at);
            if seen != Some((60, 8, 180, 38)) {
                wrong.push((gap, seen));
            }
        }
        assert!(wrong.is_empty(), "(gap, seen): {wrong:?}");
    }

    /// The running app's island, opened by putting the pointer on it for a
    /// moment (it goes back after): it grows where it is, never first moving
    /// aside. Prints edges only.
    #[test]
    #[ignore = "moves the pointer onto the running app's island"]
    fn live_the_running_island_opens_where_it_is() {
        use windows::Win32::Foundation::{POINT, RECT};
        let hwnd = unsafe { FindWindowW(crate::window::overlay::CLASS_NAME, None) }.expect("PixelPerch is running");
        let mut r = RECT::default();
        unsafe { GetWindowRect(hwnd, &mut r).unwrap() };
        let at = RectI { left: r.left - 40, top: r.top, right: r.right + 40, bottom: r.top + 70 };
        // The island against the wallpaper: brighter than black.
        let edges = || {
            let shot = crate::tools::capture::grab(at).unwrap();
            let w = at.width() as usize;
            let mut cols = (0..w).filter(|x| (0..70usize).any(|y| {
                let p = &shot.px[(y * w + x) * 4..][..4];
                p[0].max(p[1]).max(p[2]) > 14
            }));
            let left = cols.next();
            (left, cols.last().or(left))
        };
        let mut was = POINT::default();
        unsafe { GetCursorPos(&mut was).unwrap() };
        let before = edges();
        let centre = ((r.left + r.right) / 2, r.top + 12);
        unsafe { SetCursorPos(centre.0, centre.1).unwrap() };
        let start = Instant::now();
        let mut seen = Vec::new();
        while start.elapsed() < Duration::from_millis(500) {
            seen.push((start.elapsed().as_millis(), edges()));
        }
        unsafe { SetCursorPos(was.x, was.y).unwrap() };
        println!("closed: {before:?}");
        let (Some(l0), Some(r0)) = before else { panic!("no island seen") };
        let mut jumped = Vec::new();
        for (ms, e) in &seen {
            if let (Some(l), Some(rt)) = e {
                if *rt + 6 < r0 || *l > l0 + 6 {
                    jumped.push((*ms, *l, *rt));
                }
            }
        }
        println!("frames: {}, last: {:?}, aside: {jumped:?}", seen.len(), seen.last());
        assert!(jumped.is_empty(), "moved aside: (ms, left, right) {jumped:?}");
    }
}
