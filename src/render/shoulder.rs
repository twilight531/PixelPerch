//! The curved "shoulders" where a hanging notch meets the top edge: two
//! small corner pieces with a concave edge, filled with the same backdrop
//! and tint as the island. They sit in the island's outer `s` px columns
//! (the body is inset by `s`) and follow it while it animates.

use std::f32::consts::FRAC_PI_2;

use windows::Foundation::Numerics::{Vector2, Vector3};
use windows::Graphics::{IGeometrySource2D, IGeometrySource2D_Impl};
use windows::UI::Composition::{
    CompositionBorderMode, CompositionBrush, CompositionPath, CompositionSpriteShape, Compositor, ContainerVisual, ShapeVisual, SpriteVisual,
};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_FIGURE_BEGIN_FILLED, D2D1_FIGURE_BEGIN_HOLLOW, D2D1_FIGURE_END_CLOSED, D2D1_FIGURE_END_OPEN,
};
use windows::Win32::Graphics::Direct2D::{ID2D1Factory, ID2D1Factory1, ID2D1Geometry};
use windows::Win32::System::WinRT::Graphics::Direct2D::{IGeometrySource2DInterop, IGeometrySource2DInterop_Impl};
use windows::core::{HSTRING, Interface, Ref, Result, implement};

/// Hands a closed polygon to the compositor as a D2D geometry
/// (CompositionPath needs this); rebuilt on whichever factory it asks for.
#[implement(IGeometrySource2D, IGeometrySource2DInterop)]
struct GeometrySource {
    geo: ID2D1Geometry,
    pts: Vec<Vector2>,
    closed: bool,
}

impl IGeometrySource2D_Impl for GeometrySource_Impl {}

impl IGeometrySource2DInterop_Impl for GeometrySource_Impl {
    fn GetGeometry(&self) -> Result<ID2D1Geometry> {
        Ok(self.geo.clone())
    }

    fn TryGetGeometryUsingFactory(&self, factory: Ref<ID2D1Factory>) -> Result<ID2D1Geometry> {
        let f = factory.ok()?;
        if self.closed { polygon(f, &self.pts) } else { open_polyline(f, &self.pts) }
    }
}

fn polygon(factory: &ID2D1Factory, pts: &[Vector2]) -> Result<ID2D1Geometry> {
    unsafe {
        let geo = factory.CreatePathGeometry()?;
        let sink = geo.Open()?;
        sink.BeginFigure(pts[0], D2D1_FIGURE_BEGIN_FILLED);
        sink.AddLines(&pts[1..]);
        sink.EndFigure(D2D1_FIGURE_END_CLOSED);
        sink.Close()?;
        geo.cast()
    }
}

fn open_polyline(factory: &ID2D1Factory, pts: &[Vector2]) -> Result<ID2D1Geometry> {
    unsafe {
        let geo = factory.CreatePathGeometry()?;
        let sink = geo.Open()?;
        sink.BeginFigure(pts[0], D2D1_FIGURE_BEGIN_HOLLOW);
        sink.AddLines(&pts[1..]);
        sink.EndFigure(D2D1_FIGURE_END_OPEN);
        sink.Close()?;
        geo.cast()
    }
}

/// Points of a shoulder `s` px square: filled along the top and the side
/// that touches the island, with a quarter-circle hollow facing outward.
pub fn shoulder_points(s: f32, left: bool) -> Vec<Vector2> {
    const ARC_STEPS: usize = 24;
    let mirror = |x: f32| if left { x } else { s - x };
    let mut pts = vec![Vector2 { x: mirror(0.0), y: 0.0 }, Vector2 { x: mirror(s), y: 0.0 }, Vector2 { x: mirror(s), y: s }];
    // Arc centred on the outer bottom corner, from the inner bottom corner up to the outer top.
    for i in 1..ARC_STEPS {
        let t = -FRAC_PI_2 * i as f32 / ARC_STEPS as f32;
        pts.push(Vector2 { x: mirror(s * t.cos()), y: s + s * t.sin() });
    }
    pts
}

/// The screen edge a notch hangs from.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Edge {
    Top,
    Bottom,
    Left,
    Right,
}

/// A shoulder piece `s` px square for a notch on `edge`: filled along the
/// screen edge and the side touching the body, hollowed away from both.
/// `first` is the piece at the start of the body (left, or top).
pub fn shoulder_piece(edge: Edge, s: f32, first: bool) -> Vec<Vector2> {
    let pts = shoulder_points(s, first);
    let map = |p: Vector2| match edge {
        Edge::Top => p,
        Edge::Bottom => Vector2 { x: p.x, y: s - p.y },
        Edge::Left => Vector2 { x: p.y, y: p.x },
        Edge::Right => Vector2 { x: s - p.y, y: p.x },
    };
    pts.into_iter().map(map).collect()
}

/// Where a piece sits on the island: (x, y) as fractions (0 or 1) of the
/// island's size less the piece's.
pub fn shoulder_corner(edge: Edge, first: bool) -> (f32, f32) {
    let end = if first { 0.0 } else { 1.0 };
    match edge {
        Edge::Top => (end, 0.0),
        Edge::Bottom => (end, 1.0),
        Edge::Left => (0.0, end),
        Edge::Right => (1.0, end),
    }
}

/// The body's clip (offset, size) inside an island of `size`: between the
/// shoulders, and, when hanging, pushed one `radius` past its edge so only
/// the corners away from the edge round.
pub fn body_clip(hang: Option<Edge>, size: Vector2, radius: f32, shoulder: f32) -> (Vector2, Vector2) {
    let (r, sh) = (radius, shoulder);
    let across = |len: f32| (len - 2.0 * sh).max(1.0);
    let v = |x: f32, y: f32| Vector2 { x, y };
    match hang {
        None => (v(sh, 0.0), v(across(size.x), size.y)),
        Some(Edge::Top) => (v(sh, -r), v(across(size.x), size.y + r)),
        Some(Edge::Bottom) => (v(sh, 0.0), v(across(size.x), size.y + r)),
        Some(Edge::Left) => (v(-r, sh), v(size.x + r, across(size.y))),
        Some(Edge::Right) => (v(0.0, sh), v(size.x + r, across(size.y))),
    }
}

/// Margin (px) around each shoulder rim `ShapeVisual` so the +0.5px stroke
/// never clips at the tangent junction.
const RIM_PAD: f32 = 2.0;

/// Open concave quarter-circle arc inset 0.5px into the shoulder so its 1px
/// stroke meets the body's `rim_geo` with exact C1 tangency and zero seam.
fn shoulder_rim_arc(edge: Edge, s: f32, first: bool) -> Vec<Vector2> {
    const ARC_STEPS: usize = 24;
    let mirror = |x: f32| if first { x } else { s - x };
    let r = s + 0.5;
    let map = |p: Vector2| {
        let q = match edge {
            Edge::Top => p,
            Edge::Bottom => Vector2 { x: p.x, y: s - p.y },
            Edge::Left => Vector2 { x: p.y, y: p.x },
            Edge::Right => Vector2 { x: s - p.y, y: p.x },
        };
        Vector2 { x: q.x + RIM_PAD, y: q.y + RIM_PAD }
    };
    (0..=ARC_STEPS)
        .map(|i| {
            let t = -FRAC_PI_2 * i as f32 / ARC_STEPS as f32;
            map(Vector2 { x: mirror(r * t.cos()), y: s + r * t.sin() })
        })
        .collect()
}

fn path(factory: &ID2D1Factory1, pts: &[Vector2]) -> Result<CompositionPath> {
    let geo = polygon(&factory.cast()?, pts)?;
    let source: IGeometrySource2D = GeometrySource { geo, pts: pts.to_vec(), closed: true }.into();
    CompositionPath::Create(&source)
}

fn open_path(factory: &ID2D1Factory1, pts: &[Vector2]) -> Result<CompositionPath> {
    let geo = open_polyline(&factory.cast()?, pts)?;
    let source: IGeometrySource2D = GeometrySource { geo, pts: pts.to_vec(), closed: false }.into();
    CompositionPath::Create(&source)
}

struct Piece {
    root: ContainerVisual,
    backdrop: SpriteVisual,
    tint: SpriteVisual,
    rim: ShapeVisual,
    rim_shape: CompositionSpriteShape,
}

pub struct Shoulders {
    c: Compositor,
    factory: ID2D1Factory1,
    island: ContainerVisual,
    pieces: [Piece; 2],
    size_px: f32,
    edge: Edge,
}

impl Shoulders {
    pub fn new(c: &Compositor, factory: &ID2D1Factory1, parent: &ContainerVisual, island: &ContainerVisual) -> Result<Self> {
        let piece = || -> Result<Piece> {
            let root = c.CreateContainerVisual()?;
            root.SetIsVisible(false)?;
            let backdrop = c.CreateSpriteVisual()?;
            let tint = c.CreateSpriteVisual()?;
            for v in [&backdrop, &tint] {
                v.SetRelativeSizeAdjustment(Vector2 { x: 1.0, y: 1.0 })?;
                root.Children()?.InsertAtTop(v)?;
            }
            // Place above `shadow` and strictly below `island`.
            parent.Children()?.InsertBelow(&root, island)?;

            let rim = c.CreateShapeVisual()?;
            rim.SetIsVisible(false)?;
            rim.SetBorderMode(CompositionBorderMode::Soft)?;
            let rim_shape = c.CreateSpriteShape()?;
            rim_shape.SetStrokeThickness(1.0)?;
            rim.Shapes()?.Append(&rim_shape)?;
            parent.Children()?.InsertAtTop(&rim)?;
            Ok(Piece { root, backdrop, tint, rim, rim_shape })
        };
        Ok(Self { c: c.clone(), factory: factory.clone(), island: island.clone(), pieces: [piece()?, piece()?], size_px: 0.0, edge: Edge::Top })
    }

    pub fn set_brushes(&self, backdrop: &CompositionBrush, tint: Option<&CompositionBrush>) -> Result<()> {
        for p in &self.pieces {
            p.backdrop.SetBrush(backdrop)?;
            p.tint.SetBrush(tint)?;
        }
        Ok(())
    }

    pub fn set_rim_brush(&self, brush: &CompositionBrush) -> Result<()> {
        for p in &self.pieces {
            p.rim_shape.SetStrokeBrush(brush)?;
        }
        Ok(())
    }

    /// Shows shoulders `s` px wide for a notch on `edge` (0 hides them).
    /// They track the island's animated offset and size through expression
    /// animations.
    pub fn set_size(&mut self, edge: Edge, s: f32) -> Result<()> {
        if s <= 0.0 {
            for p in &self.pieces {
                p.root.SetIsVisible(false)?;
                p.rim.SetIsVisible(false)?;
            }
            self.size_px = 0.0;
            return Ok(());
        }
        if (s - self.size_px).abs() > 0.01 || edge != self.edge {
            const EXPR: &str = "Vector3(island.Offset.X + ax * (island.Size.X - s), island.Offset.Y + ay * (island.Size.Y - s), 0)";
            const RIM_EXPR: &str = "Vector3(island.Offset.X + ax * (island.Size.X - s) - pad, island.Offset.Y + ay * (island.Size.Y - s) - pad, 0)";
            for (i, p) in self.pieces.iter().enumerate() {
                let first = i == 0;
                p.root.SetSize(Vector2 { x: s, y: s })?;
                let geo = self.c.CreatePathGeometryWithPath(&path(&self.factory, &shoulder_piece(edge, s, first))?)?;
                p.root.SetClip(&self.c.CreateGeometricClipWithGeometry(&geo)?)?;
                let (ax, ay) = shoulder_corner(edge, first);
                let a = self.c.CreateExpressionAnimationWithExpression(&HSTRING::from(EXPR))?;
                a.SetReferenceParameter(&HSTRING::from("island"), &self.island)?;
                a.SetScalarParameter(&HSTRING::from("s"), s)?;
                a.SetScalarParameter(&HSTRING::from("ax"), ax)?;
                a.SetScalarParameter(&HSTRING::from("ay"), ay)?;
                p.root.StartAnimation(&HSTRING::from("Offset"), &a)?;

                p.rim.SetSize(Vector2 { x: s + RIM_PAD * 2.0, y: s + RIM_PAD * 2.0 })?;
                let rgeo = self.c.CreatePathGeometryWithPath(&open_path(&self.factory, &shoulder_rim_arc(edge, s, first))?)?;
                p.rim_shape.SetGeometry(&rgeo)?;
                let ra = self.c.CreateExpressionAnimationWithExpression(&HSTRING::from(RIM_EXPR))?;
                ra.SetReferenceParameter(&HSTRING::from("island"), &self.island)?;
                ra.SetScalarParameter(&HSTRING::from("s"), s)?;
                ra.SetScalarParameter(&HSTRING::from("ax"), ax)?;
                ra.SetScalarParameter(&HSTRING::from("ay"), ay)?;
                ra.SetScalarParameter(&HSTRING::from("pad"), RIM_PAD)?;
                p.rim.SetOffset(Vector3::default())?;
                p.rim.StartAnimation(&HSTRING::from("Offset"), &ra)?;
            }
            self.size_px = s;
            self.edge = edge;
        }
        for p in &self.pieces {
            p.root.SetIsVisible(true)?;
            p.rim.SetIsVisible(true)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn left_shoulder_hugs_the_top_and_its_inner_side() {
        let p = shoulder_points(10.0, true);
        assert_eq!((p[0].x, p[0].y), (0.0, 0.0));
        assert_eq!((p[2].x, p[2].y), (10.0, 10.0));
        // The hollow bows toward the outer bottom corner: its midpoint lies
        // on the circle around (0, 10).
        let mid = p[2 + 12];
        let d = (mid.x * mid.x + (mid.y - 10.0) * (mid.y - 10.0)).sqrt();
        assert!((d - 10.0).abs() < 0.01, "{d}");
        assert!(p.iter().all(|v| (0.0..=10.0).contains(&v.x) && (0.0..=10.0).contains(&v.y)));
    }

    fn on_circle(p: Vector2, cx: f32, cy: f32, r: f32) -> bool {
        (((p.x - cx).powi(2) + (p.y - cy).powi(2)).sqrt() - r).abs() < 0.01
    }

    #[test]
    fn top_pieces_are_the_original_shoulders() {
        assert_eq!(shoulder_piece(Edge::Top, 10.0, true), shoulder_points(10.0, true));
        assert_eq!(shoulder_piece(Edge::Top, 10.0, false), shoulder_points(10.0, false));
    }

    #[test]
    fn each_edge_fills_along_the_screen_edge_and_hollows_away_from_it() {
        // (edge, first piece?, the screen-edge side's two corners, the hollow's centre)
        let cases = [
            (Edge::Bottom, true, [(0.0, 10.0), (10.0, 10.0)], (0.0, 0.0)),
            (Edge::Left, true, [(0.0, 0.0), (0.0, 10.0)], (10.0, 0.0)),
            (Edge::Left, false, [(0.0, 10.0), (0.0, 0.0)], (10.0, 10.0)),
            (Edge::Right, true, [(10.0, 0.0), (10.0, 10.0)], (0.0, 0.0)),
            (Edge::Right, false, [(10.0, 10.0), (10.0, 0.0)], (0.0, 10.0)),
        ];
        for (edge, first, along, (cx, cy)) in cases {
            let p = shoulder_piece(edge, 10.0, first);
            assert_eq!([(p[0].x, p[0].y), (p[1].x, p[1].y)], along, "{edge:?} {first}");
            assert!(on_circle(p[2 + 12], cx, cy, 10.0), "{edge:?} {first}: {:?}", p[14]);
            assert!(p.iter().all(|v| (0.0..=10.0).contains(&v.x) && (0.0..=10.0).contains(&v.y)));
        }
    }

    #[test]
    fn pieces_sit_at_the_two_ends_of_the_body_on_its_edge() {
        // (x, y) as fractions of the island's free room (size - s).
        assert_eq!((shoulder_corner(Edge::Top, true), shoulder_corner(Edge::Top, false)), ((0.0, 0.0), (1.0, 0.0)));
        assert_eq!((shoulder_corner(Edge::Bottom, true), shoulder_corner(Edge::Bottom, false)), ((0.0, 1.0), (1.0, 1.0)));
        assert_eq!((shoulder_corner(Edge::Left, true), shoulder_corner(Edge::Left, false)), ((0.0, 0.0), (0.0, 1.0)));
        assert_eq!((shoulder_corner(Edge::Right, true), shoulder_corner(Edge::Right, false)), ((1.0, 0.0), (1.0, 1.0)));
    }

    #[test]
    fn the_body_runs_past_its_edge_and_between_its_shoulders() {
        let size = Vector2 { x: 100.0, y: 40.0 };
        let v = |x: f32, y: f32| Vector2 { x, y };
        // Top: inset 8 at both ends of x; lifted 12 above y = 0.
        assert_eq!(body_clip(Some(Edge::Top), size, 12.0, 8.0), (v(8.0, -12.0), v(84.0, 52.0)));
        assert_eq!(body_clip(Some(Edge::Bottom), size, 12.0, 8.0), (v(8.0, 0.0), v(84.0, 52.0)));
        let tall = Vector2 { x: 40.0, y: 100.0 };
        assert_eq!(body_clip(Some(Edge::Left), tall, 12.0, 8.0), (v(-12.0, 8.0), v(52.0, 84.0)));
        assert_eq!(body_clip(Some(Edge::Right), tall, 12.0, 8.0), (v(0.0, 8.0), v(52.0, 84.0)));
        // Floating: the whole island, all corners round.
        assert_eq!(body_clip(None, size, 12.0, 0.0), (v(0.0, 0.0), size));
    }

    #[test]
    fn right_shoulder_mirrors_the_left() {
        let l = shoulder_points(10.0, true);
        let r = shoulder_points(10.0, false);
        for (a, b) in l.iter().zip(&r) {
            assert!((a.x - (10.0 - b.x)).abs() < 1e-4 && (a.y - b.y).abs() < 1e-4);
        }
    }
}
