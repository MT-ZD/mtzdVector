//! Rendering: shapes are tessellated with lyon into triangle meshes that are
//! cached per shape revision and zoom bucket, then submitted to the GPU via
//! egui's wgpu renderer every frame (only a cheap affine pass on the CPU).

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::Arc;

use egui::{Color32, Mesh, Pos2, TextureHandle, TextureId, epaint::Vertex};
use kurbo::{Affine, BezPath, PathEl, Point, Rect};
use lyon_tessellation::{
    BuffersBuilder, FillOptions, FillTessellator, FillVertex, LineCap, LineJoin, StrokeOptions,
    StrokeTessellator, StrokeVertex, VertexBuffers, math::point, path::Path as LPath,
};

use crate::document::{self, Document, FillRule, ImageMode, Paint, Shape, ShapeKind};
use crate::fonts::{FontManager, TextLayout};
use crate::geom;

#[derive(Clone, Copy, Debug)]
pub struct View {
    pub zoom: f32,
    /// Screen position of the document origin.
    pub origin: egui::Vec2,
}

impl View {
    pub fn to_screen(&self, p: Point) -> Pos2 {
        Pos2::new(p.x as f32 * self.zoom + self.origin.x, p.y as f32 * self.zoom + self.origin.y)
    }
    pub fn to_doc(&self, p: Pos2) -> Point {
        Point::new(((p.x - self.origin.x) / self.zoom) as f64, ((p.y - self.origin.y) / self.zoom) as f64)
    }
    pub fn rect_to_screen(&self, r: Rect) -> egui::Rect {
        egui::Rect::from_two_pos(self.to_screen(Point::new(r.x0, r.y0)), self.to_screen(Point::new(r.x1, r.y1)))
    }
    pub fn affine(&self) -> Affine {
        Affine::new([self.zoom as f64, 0.0, 0.0, self.zoom as f64, self.origin.x as f64, self.origin.y as f64])
    }
}

pub fn to_lyon(path: &BezPath) -> LPath {
    let mut b = LPath::builder();
    let mut open = false;
    let p = |q: Point| point(q.x as f32, q.y as f32);
    for el in path.elements() {
        match *el {
            PathEl::MoveTo(a) => {
                if open {
                    b.end(false);
                }
                b.begin(p(a));
                open = true;
            }
            PathEl::LineTo(a) => {
                if open {
                    b.line_to(p(a));
                }
            }
            PathEl::QuadTo(a, c) => {
                if open {
                    b.quadratic_bezier_to(p(a), p(c));
                }
            }
            PathEl::CurveTo(a, c, d) => {
                if open {
                    b.cubic_bezier_to(p(a), p(c), p(d));
                }
            }
            PathEl::ClosePath => {
                if open {
                    b.end(true);
                    open = false;
                }
            }
        }
    }
    if open {
        b.end(false);
    }
    b.build()
}

pub fn tessellate_fill_raw(path: &BezPath, tol: f64, rule: FillRule) -> (Vec<[f32; 2]>, Vec<u32>) {
    let lp = to_lyon(path);
    let mut geo: VertexBuffers<[f32; 2], u32> = VertexBuffers::new();
    let opts = FillOptions::tolerance(tol as f32).with_fill_rule(match rule {
        FillRule::NonZero => lyon_tessellation::FillRule::NonZero,
        FillRule::EvenOdd => lyon_tessellation::FillRule::EvenOdd,
    });
    let _ = FillTessellator::new().tessellate_path(
        &lp,
        &opts,
        &mut BuffersBuilder::new(&mut geo, |v: FillVertex| v.position().to_array()),
    );
    (geo.vertices, geo.indices)
}

pub fn tessellate_stroke_raw(path: &BezPath, tol: f64, s: &document::Stroke) -> (Vec<[f32; 2]>, Vec<u32>) {
    let lp = to_lyon(path);
    let mut geo: VertexBuffers<[f32; 2], u32> = VertexBuffers::new();
    let opts = StrokeOptions::tolerance(tol as f32)
        .with_line_width(s.width as f32)
        .with_miter_limit(s.miter_limit.max(1.0) as f32)
        .with_line_join(match s.join {
            document::LineJoin::Miter => LineJoin::Miter,
            document::LineJoin::Round => LineJoin::Round,
            document::LineJoin::Bevel => LineJoin::Bevel,
        })
        .with_line_cap(match s.cap {
            document::LineCap::Butt => LineCap::Butt,
            document::LineCap::Round => LineCap::Round,
            document::LineCap::Square => LineCap::Square,
        });
    let _ = StrokeTessellator::new().tessellate_path(
        &lp,
        &opts,
        &mut BuffersBuilder::new(&mut geo, |v: StrokeVertex| v.position().to_array()),
    );
    (geo.vertices, geo.indices)
}

pub struct MeshData {
    pub verts: Vec<[f32; 2]>,
    pub uvs: Vec<[f32; 2]>,
    pub indices: Vec<u32>,
    pub texture: Option<TexKey>,
    pub color: Color32,
    /// Gradient and image fills: what the CPU rasterizer paints.
    pub shade: Option<Shade>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TexKey {
    /// (image id, tiled)
    Image(u64, bool),
    /// A gradient's colour ramp (see `Gradient::ramp_key`).
    Gradient(u64, document::GradientKind),
}

/// Evaluates a gradient fill at document points.
pub struct GradSampler {
    pub grad: document::Gradient,
    /// Document space → bounding-box units.
    pub to_unit: Affine,
    pub opacity: f32,
    /// Mesh gradients: the mesh raster (sampled per pixel).
    pub mesh: Option<Arc<Vec<document::Rgba>>>,
}

impl GradSampler {
    pub fn new(shape: &Shape, lb: Rect, grad: &document::Gradient, opacity: f32) -> Self {
        let (bw, bh) = (lb.width().max(1e-9), lb.height().max(1e-9));
        let unit = Affine::new([1.0 / bw, 0.0, 0.0, 1.0 / bh, -lb.x0 / bw, -lb.y0 / bh]);
        let mesh = grad.mesh.as_ref().filter(|_| grad.kind == document::GradientKind::Mesh).map(|m| m.raster(document::MeshGrid::RASTER));
        GradSampler { grad: grad.clone(), to_unit: unit * shape.transform.inverse(), opacity, mesh }
    }

    pub fn unit(&self, p: Point) -> [f64; 2] {
        let u = self.to_unit * p;
        [u.x, u.y]
    }

    /// Premultiplied colour at a document point.
    pub fn premul_at(&self, p: Point) -> [f32; 4] {
        let c = match &self.mesh {
            Some(img) => document::MeshGrid::sample(img, document::MeshGrid::RASTER, self.unit(p)),
            None => self.grad.color_at_unit(self.unit(p)),
        };
        let a = c.a * self.opacity;
        [c.r * a, c.g * a, c.b * a, a]
    }

    /// Texture coordinates for the ramp texture.
    pub fn uv(&self, p: Point) -> [f32; 2] {
        let g = &self.grad;
        let u = self.unit(p);
        match g.kind {
            document::GradientKind::Linear => {
                let t = g.t_at(u);
                [(t * (RAMP - 1) as f32 + 0.5) / RAMP as f32, 0.5]
            }
            document::GradientKind::Radial => {
                let r = ((g.end[0] - g.start[0]).powi(2) + (g.end[1] - g.start[1]).powi(2)).sqrt().max(1e-9);
                [(0.5 + 0.5 * (u[0] - g.start[0]) / r) as f32, (0.5 + 0.5 * (u[1] - g.start[1]) / r) as f32]
            }
            // Baked over the bounding box.
            document::GradientKind::Conic | document::GradientKind::Mesh => [u[0] as f32, u[1] as f32],
        }
    }
}

/// A conic or mesh gradient as an `n` × `n` image of the unit box
/// (straight alpha).
pub fn bake_gradient(g: &document::Gradient, n: usize) -> image::RgbaImage {
    let n = n.max(2);
    if let (document::GradientKind::Mesh, Some(m)) = (g.kind, &g.mesh) {
        let img = m.raster(n);
        return image::RgbaImage::from_fn(n as u32, n as u32, |x, y| {
            let c = img[y as usize * n + x as usize];
            image::Rgba([c.r, c.g, c.b, c.a].map(|v| (v.clamp(0.0, 1.0) * 255.0).round() as u8))
        });
    }
    image::RgbaImage::from_fn(n as u32, n as u32, |x, y| {
        let c = g.color_at_unit([(x as f64 + 0.5) / n as f64, (y as f64 + 0.5) / n as f64]);
        image::Rgba([c.r, c.g, c.b, c.a].map(|v| (v.clamp(0.0, 1.0) * 255.0).round() as u8))
    })
}

/// Ramp texture size (linear: RAMP × 1, radial: RAMP × RAMP covering t ∈ [-1, 1]²).
const RAMP: usize = 256;

/// Fill of a rasterized layer.
#[derive(Clone)]
pub enum Shade {
    /// Premultiplied colour.
    Flat([f32; 4]),
    Grad(Arc<GradSampler>),
    Image(Arc<ImageFill>),
}

/// An image fill for the CPU rasterizer.
#[derive(Clone)]
pub struct ImageFill {
    rgba: Arc<Vec<u8>>,
    w: u32,
    h: u32,
    /// Document point to image position (0..1 across the image).
    to_uv: Affine,
    tiled: bool,
    opacity: f32,
}

/// A premultiplied image copy and its size.
type ImageCopy = (Arc<Vec<u8>>, u32, u32);

impl ImageFill {
    fn new(shape: &Shape, img: &document::ImageFill, asset: &document::ImageAsset, lb: Rect, opacity: f32) -> Option<Self> {
        let (w, h) = (asset.width.max(1), asset.height.max(1));
        let rgba = asset.rgba.clone().filter(|p| p.len() == w as usize * h as usize * 4)?;
        let uv = |x: f64, y: f64| image_uv(img.mode, img.scale as f64, lb, w as f64, h as f64, Point::new(x, y));
        let (o, x, y) = (uv(0.0, 0.0), uv(1.0, 0.0), uv(0.0, 1.0));
        let to_uv = Affine::new([x.x - o.x, x.y - o.y, y.x - o.x, y.y - o.y, o.x, o.y]) * shape.transform.inverse();
        Some(ImageFill { rgba, w, h, to_uv, tiled: img.mode == ImageMode::Tile, opacity: opacity * img.opacity })
    }

    /// The image about as large as it is drawn at `scale` px per document
    /// unit (or up to twice that), kept for the next frames.
    fn copy(&self, scale: f64) -> ImageCopy {
        thread_local! {
            /// Copies by image and halvings, oldest first.
            static COPIES: RefCell<Vec<(std::sync::Weak<Vec<u8>>, i32, ImageCopy)>> = const { RefCell::new(Vec::new()) };
        }
        const MAX_BYTES: usize = 128 << 20;
        let [a, b, c, d, ..] = self.to_uv.as_coeffs();
        let drawn = |g: f64, n: u32| scale / g.max(1e-12) / n as f64;
        let k = drawn(a.hypot(c), self.w).max(drawn(b.hypot(d), self.h));
        let halvings = (-k.log2()).floor().clamp(0.0, 16.0) as i32;
        COPIES.with_borrow_mut(|list| {
            list.retain(|(src, ..)| src.strong_count() > 0);
            if let Some((.., copy)) = list.iter().find(|(src, n, _)| *n == halvings && std::ptr::eq(src.as_ptr(), Arc::as_ptr(&self.rgba))) {
                return copy.clone();
            }
            let (w, h) = ((self.w >> halvings).max(1), (self.h >> halvings).max(1));
            let copy = (Arc::new(mtzd_pixels::reduce_premultiplying(&self.rgba, self.w, self.h, w, h)), w, h);
            list.push((Arc::downgrade(&self.rgba), halvings, copy.clone()));
            while list.len() > 1 && list.iter().map(|(.., c)| c.0.len()).sum::<usize>() > MAX_BYTES {
                list.remove(0);
            }
            copy
        })
    }
}

pub struct CachedShape {
    pub rev: u64,
    font_gen: u64,
    /// Drawn with older outline rings while new ones are worked out in the
    /// background: rebuilt once `geo_memo::generation` moves past this.
    stale_gen: Option<u64>,
    pub doc_path: Arc<BezPath>,
    pub bounds: Option<Rect>,
    pub text: Option<Arc<TextLayout>>,
    bucket: i32,
    pub fill: Option<MeshData>,
    pub stroke: Option<MeshData>,
    /// Stroke geometry (dashes, alignment, arrowheads), per revision.
    pub stroke_parts: Option<Arc<Vec<crate::strokes::StrokePart>>>,
    /// Visible fill geometry (the outline, intersected with the clip).
    pub fill_path: Arc<BezPath>,
    pub fill_rule: FillRule,
    /// Clip mask polygons in document space.
    pub clip: Option<Arc<crate::boolean::Polys>>,
    /// Outline-effect rings (already clipped).
    pub rings: Arc<Rings>,
    /// Outermost extent of the outline effect (for hit testing).
    pub ring_area: Option<Arc<crate::boolean::Polys>>,
    pub ring_meshes: Vec<MeshData>,
    /// Text with per-range colours: those glyphs (document space, clipped);
    /// `fill_path` then holds only the glyphs in the shape's own fill.
    pub text_colors: Arc<Vec<(BezPath, document::Rgba)>>,
    /// Meshes painted over the fill: coloured text ranges.
    pub extra_meshes: Vec<MeshData>,
    /// Extra fills (over the fill) and strokes (under the stroke).
    pub fill_extra: Vec<MeshData>,
    pub stroke_extra: Vec<MeshData>,
    /// Groups of clipped shapes: the clip's outline (what the selection
    /// shows instead of every shape inside).
    pub frame: Option<Arc<BezPath>>,
}

impl CachedShape {
    /// Whether `p` is inside the clip mask (always true without a clip).
    /// Every mesh in paint order: rings under, fills, coloured text,
    /// strokes, rings over.
    pub fn meshes(&self) -> impl Iterator<Item = &MeshData> {
        let (under, over) = self.ring_meshes.split_at(self.ring_meshes.len().saturating_sub(self.rings.over));
        under.iter().chain(self.fill.iter()).chain(self.fill_extra.iter()).chain(self.extra_meshes.iter()).chain(self.stroke_extra.iter()).chain(self.stroke.iter()).chain(over.iter())
    }

    /// How many ring meshes are painted under the shape.
    pub fn rings_under(&self) -> usize {
        self.ring_meshes.len().saturating_sub(self.rings.over)
    }

    pub fn clip_contains(&self, p: Point) -> bool {
        self.clip.as_ref().map(|c| geom::point_in_polys(c, p)).unwrap_or(true)
    }

    pub fn ring_contains(&self, p: Point) -> bool {
        self.ring_area.as_ref().map(|c| geom::point_in_polys(c, p)).unwrap_or(false)
    }
}

/// Geometry derived from a shape's effects: clipped fill and stroke, outline rings.
struct Effects {
    fill_path: BezPath,
    fill_rule: FillRule,
    stroke_parts: Option<Vec<crate::strokes::StrokePart>>,
    clip: Option<crate::boolean::Polys>,
    rings: Rings,
    ring_area: Option<crate::boolean::Polys>,
}

/// Outline / extrusion rings: first those painted under the shape
/// (outermost first), then the last `over` ones, painted over it (inside and
/// centred outlines, in stack order).
#[derive(Clone, Debug, Default)]
pub struct Rings {
    pub list: Vec<(BezPath, Paint)>,
    pub over: usize,
    /// The stack step each ring comes from.
    pub steps: Vec<document::GeoStep>,
}

impl Rings {
    pub fn under(&self) -> &[(BezPath, Paint)] {
        &self.list[..self.list.len() - self.over]
    }

    pub fn over(&self) -> &[(BezPath, Paint)] {
        &self.list[self.list.len() - self.over..]
    }

    pub fn is_empty(&self) -> bool {
        self.list.is_empty()
    }
}

/// Outline-effect rings of a shape (unclipped).
pub fn outline_rings(shape: &Shape, path: &BezPath, fonts: &mut FontManager) -> Rings {
    rings_of(shape, path, None, fonts).0
}

/// What a group visibly covers: its descendants' fills and strokes.
pub fn group_area(shape: &Shape, fonts: &mut FontManager) -> crate::boolean::Polys {
    let (_, area, at) = silhouette(shape, fonts);
    shift_polys(&area, at)
}

/// Effect geometry is worked out relative to an anchor (the first point of
/// the outline, a group's first child's), and memoised by keys that hash
/// coordinates relative to it: a moved shape, or a whole moved group, reuses
/// its rings and only shifts them. (memo key, area relative to the anchor, anchor)
pub type RelArea = (u64, Arc<crate::boolean::Polys>, kurbo::Vec2);

/// Where relative geometry of `path` is measured from.
fn path_anchor(path: &BezPath) -> kurbo::Vec2 {
    match path.elements().first() {
        Some(kurbo::PathEl::MoveTo(p)) => p.to_vec2(),
        _ => kurbo::Vec2::ZERO,
    }
}

pub fn shift_polys(p: &crate::boolean::Polys, d: kurbo::Vec2) -> crate::boolean::Polys {
    if d == kurbo::Vec2::ZERO {
        return p.clone();
    }
    p.iter().map(|c| c.iter().map(|q| [q[0] + d.x, q[1] + d.y]).collect()).collect()
}

/// The stroke's geometry only (its colour doesn't change any area).
fn stroke_geometry_key(k: crate::geo_memo::Key, st: Option<&document::Stroke>) -> crate::geo_memo::Key {
    match st {
        Some(st) => {
            let mut g = st.clone();
            g.color = document::Rgba::BLACK;
            k.json(&g)
        }
        None => k.u64(0),
    }
}

/// What a shape visibly covers, with its memo key: its fill and stroke and
/// its outline rings / extrusion (for groups, all of that of its visible
/// children).
pub fn silhouette(shape: &Shape, fonts: &mut FontManager) -> RelArea {
    silhouette_with(shape, fonts, true)
}

/// A shape's outline, memoised for text (layout) and compounds (booleans).
fn memo_outline(shape: &Shape, fonts: &mut FontManager) -> Arc<BezPath> {
    match &shape.kind {
        ShapeKind::Text(_) | ShapeKind::Compound { .. } => {
            let key = crate::geo_memo::Key::new("outline").json(&shape.kind).json(&shape.transform).u64(fonts.generation).finish();
            crate::geo_memo::path(key, || compute_outline(shape, fonts).0)
        }
        _ => Arc::new(compute_outline(shape, fonts).0),
    }
}

/// [`silhouette`]; a group's own rings only with `own_rings`.
fn silhouette_with(shape: &Shape, fonts: &mut FontManager, own_rings: bool) -> RelArea {
    use crate::boolean::{self, BoolOp};
    use crate::geo_memo::{self, Key};
    if let Some(children) = shape.kind.children().filter(|_| matches!(shape.kind, ShapeKind::Group { .. })) {
        let parts: Vec<RelArea> = children.iter().filter(|c| c.visible).map(|c| silhouette(c, fonts)).collect();
        // From the first child's anchor: where the others sit counts, not where all are.
        let at = parts.first().map_or(kurbo::Vec2::ZERO, |p| p.2);
        let mut key = Key::new("group-area");
        for (k, _, a) in &parts {
            key = key.u64(*k).vec(*a - at);
        }
        let mut key = key.finish();
        let mut area = geo_memo::area(key, || {
            let shifted: Vec<boolean::Polys> = parts.iter().map(|(_, p, a)| shift_polys(p, *a - at)).collect();
            let refs: Vec<&boolean::Polys> = shifted.iter().collect();
            boolean::union_many(&refs)
        });
        // The group's own rings wrap it too.
        if own_rings && shape.has_rings() {
            let (k, a) = ring_chain(shape, &BezPath::new(), key, area, fonts);
            (key, area) = (k, a.last().map(|s| Arc::new(s.1.0.clone())).unwrap_or_else(|| Arc::new(Vec::new())));
        }
        return (key, area, at);
    }
    let path = memo_outline(shape, fonts);
    let at = path_anchor(&path);
    let path = kurbo::Affine::translate(-at) * (*path).clone();
    let path: &BezPath = &path;
    let stroke = shape.stroke.as_ref().filter(|s| s.width > 0.0);
    let filled = shape.fill.is_some() || !shape.fills.is_empty();
    if shape.has_rings() {
        // The rings' outermost area (they start from the outline itself).
        let (base_key, base) = leaf_base(shape, path);
        let (key, steps) = ring_chain(shape, path, base_key, base.clone(), fonts);
        let outer = steps.last().map(|s| Arc::new(s.1.0.clone())).unwrap_or(base);
        return (Key::new("leaf-area-rings").u64(key).finish(), outer, at);
    }
    let key = stroke_geometry_key(Key::new("leaf-area").path(path).u64(shape.fill_rule as u64).u64(filled as u64), stroke).finish();
    let area = geo_memo::area(key, || {
        let mut a: boolean::Polys = Vec::new();
        if filled {
            a = boolean::path_to_polys(path, shape.fill_rule);
        }
        if let Some(st) = stroke {
            let sa = crate::strokes::stroke_area(path, st, shape.fill_rule);
            a = if a.is_empty() { sa } else { boolean::op(&a, &sa, BoolOp::Union) };
        }
        a
    });
    (key, area, at)
}

/// A leaf's outline and stroke as one area (where its rings start).
fn leaf_base(shape: &Shape, path: &BezPath) -> (u64, Arc<crate::boolean::Polys>) {
    use crate::boolean::{self, BoolOp};
    let stroke = shape.stroke.as_ref().filter(|s| s.width > 0.0);
    let key = stroke_geometry_key(crate::geo_memo::Key::new("ring-base").path(path).u64(shape.fill_rule as u64), stroke).finish();
    let area = crate::geo_memo::area(key, || {
        let mut base = boolean::path_to_polys(path, shape.fill_rule);
        if let Some(st) = stroke {
            base = boolean::op(&base, &crate::strokes::stroke_area(path, st, shape.fill_rule), BoolOp::Union);
        }
        base
    });
    (key, area)
}

/// A group carries effects of its own (drawn around / over its children).
pub fn group_fx(shape: &Shape) -> bool {
    matches!(shape.kind, ShapeKind::Group { .. }) && (shape.shadow.is_some() || shape.inner_shadow.is_some() || shape.blur > 0.0 || shape.noise > 0.0 || shape.has_rings() || !shape.blend.is_normal() || shape.mask.is_some())
}

/// A ring's bounding box in the shape's local space (the unit box of a
/// gradient ring).
pub fn ring_bounds(shape: &Shape, ring: &BezPath) -> Rect {
    geom::path_bounds(&(shape.transform.inverse() * ring.clone())).unwrap_or(Rect::new(0.0, 0.0, 1.0, 1.0))
}

/// An outline step's area and ring with the holes inside the area (up to
/// `max` across; 0 = any) filled: by the ring, so in the outline's paint.
/// Islands inside a hole stay as they are.
fn fill_holes(outer: crate::boolean::Polys, ring: crate::boolean::Polys, max: Option<f64>) -> (crate::boolean::Polys, crate::boolean::Polys) {
    use crate::boolean::{self, BoolOp};
    let Some(max) = max else { return (outer, ring) };
    // Holes wind the other way from outer contours (the largest is one).
    let Some(sign) = outer.iter().map(|c| geom::poly_area(c)).max_by(|a, b| a.abs().total_cmp(&b.abs())).map(f64::signum) else {
        return (outer, ring);
    };
    let small = |c: &Vec<[f64; 2]>| {
        let (lo, hi) = c.iter().fold(([f64::MAX; 2], [f64::MIN; 2]), |(lo, hi), q| ([lo[0].min(q[0]), lo[1].min(q[1])], [hi[0].max(q[0]), hi[1].max(q[1])]));
        max <= 0.0 || (hi[0] - lo[0]).max(hi[1] - lo[1]) <= max
    };
    let holes: boolean::Polys = outer.iter().filter(|c| geom::poly_area(c) * sign < 0.0 && small(c)).cloned().collect();
    if holes.is_empty() {
        return (outer, ring);
    }
    let patch = boolean::op(&holes, &outer, BoolOp::Subtract);
    (boolean::op(&outer, &patch, BoolOp::Union), boolean::op(&ring, &patch, BoolOp::Union))
}

/// One computed step of the outline / extrusion stack: its memo key, the
/// area after it and its ring, which step, and whether it paints over.
type ChainStep = (u64, crate::geo_memo::StepGeo, document::GeoStep, bool);

/// The memo key of each geometry step of `shape`, chained from `base_key`.
fn step_key(shape: &Shape, st: document::GeoStep, key: u64) -> u64 {
    use crate::geo_memo::Key;
    match st {
        document::GeoStep::Outline(i) => {
            let step = &shape.outlines[i];
            let k = Key::new("outline").u64(key).f64(step.width.max(0.0)).u64(step.align as u64).u64(step.join as u64);
            match step.fill_holes {
                Some(max) => k.str("fill-holes").f64(max).finish(),
                None => k.finish(),
            }
        }
        document::GeoStep::Extrude => {
            let ex = shape.extrude.as_ref().unwrap();
            Key::new("extrude").u64(key).f64(ex.dx).f64(ex.dy).finish()
        }
    }
}

/// [`ring_chain_now`], from the background while the canvas draws (see
/// `geo_memo::chain`): an edit inside a big group with outlines doesn't wait
/// for its rings.
fn ring_chain(shape: &Shape, path: &BezPath, base_key: u64, base: Arc<crate::boolean::Polys>, _fonts: &mut FontManager) -> (u64, Vec<ChainStep>) {
    let key = shape.geometry_steps().into_iter().fold(base_key, |k, st| step_key(shape, st, k));
    // What the steps read: no children, no fills.
    let mut owned = Shape::new(match shape.kind {
        ShapeKind::Group { .. } => ShapeKind::Group { children: Vec::new() },
        _ => ShapeKind::Path(Default::default()),
    });
    owned.stroke = shape.stroke.clone();
    owned.outlines = shape.outlines.clone();
    owned.extrude = shape.extrude.clone();
    let path = path.clone();
    let c = crate::geo_memo::chain(shape.id, key, move || Arc::new(ring_chain_now(&owned, &path, base_key, base)));
    (c.0, c.1.clone())
}

/// The outline / extrusion stack applied to `base` (memoised per step: a
/// step is only recomputed when it or one before it changes shape).
fn ring_chain_now(shape: &Shape, path: &BezPath, base_key: u64, base: Arc<crate::boolean::Polys>) -> (u64, Vec<ChainStep>) {
    use crate::boolean::{self, BoolOp};
    use document::OutlineAlign;
    let group = matches!(shape.kind, ShapeKind::Group { .. });
    let (path, sr) = if group {
        (geom::polys_to_bez(&base), 0.0)
    } else {
        (path.clone(), shape.stroke.as_ref().filter(|s| s.width > 0.0).map(|s| s.reach()).unwrap_or(0.0))
    };
    let path = &path;
    // Exact growth from the shape's own outline holds while every step so
    // far grew it with the same corners (and no extrusion): `exact_join`.
    let mut exact_join: Option<document::LineJoin> = None;
    // Each step wraps everything before it; its ring is the new area
    // minus the old (one ring per step, even when empty).
    let mut inner: Arc<boolean::Polys> = base.clone();
    // How far `inner` is grown from `base` (while that's all it is).
    let mut acc = 0.0;
    let mut swept = false;
    let mut key = base_key;
    let mut out = Vec::new();
    for st in shape.geometry_steps() {
        let (geo, on_top) = match st {
            document::GeoStep::Outline(i) => {
                let step = &shape.outlines[i];
                let w = step.width.max(0.0);
                let join = step.join;
                let exact = !swept && exact_join.is_none_or(|j| j == join);
                key = step_key(shape, st, key);
                let (acc0, cur) = (acc, inner.clone());
                let grow = |d: f64| {
                    if exact {
                        // Straight from the shape's own outline (exact curves).
                        let st = document::Stroke { join, cap: document::LineCap::Round, miter_limit: 4.0, ..Default::default() };
                        let grown = crate::strokes::outline(path, &st, 2.0 * (sr + acc0 + d));
                        boolean::op(&base, &boolean::path_to_polys(&grown, FillRule::NonZero), BoolOp::Union)
                    } else {
                        // Around what is there now (extruded, or other corners).
                        boolean::op(&cur, &boolean::offset_polys_join(&cur, d, join), BoolOp::Union)
                    }
                };
                if step.align != OutlineAlign::Inside && w > 0.0 {
                    if !exact {
                        // Grown from the current area: later steps must be too.
                        swept = true;
                    }
                    exact_join = Some(join);
                }
                let holes = step.fill_holes;
                match step.align {
                    OutlineAlign::Outside => {
                        acc += w;
                        (crate::geo_memo::step(key, || {
                            let outer = grow(w);
                            let ring = boolean::op(&outer, &cur, BoolOp::Subtract);
                            fill_holes(outer, ring, holes)
                        }), false)
                    }
                    OutlineAlign::Inside => (crate::geo_memo::step(key, || {
                        let ring = boolean::op(&cur, &boolean::offset_polys_join(&cur, -w, join), BoolOp::Subtract);
                        fill_holes((*cur).clone(), ring, holes)
                    }), true),
                    OutlineAlign::Center => {
                        acc += w / 2.0;
                        (crate::geo_memo::step(key, || {
                            let outer = grow(w / 2.0);
                            let ring = boolean::op(&outer, &boolean::offset_polys_join(&cur, -w / 2.0, join), BoolOp::Subtract);
                            fill_holes(outer, ring, holes)
                        }), true)
                    }
                }
            }
            document::GeoStep::Extrude => {
                let ex = shape.extrude.as_ref().unwrap();
                swept = true;
                key = step_key(shape, st, key);
                let cur = inner.clone();
                (crate::geo_memo::step(key, || {
                    let outer = boolean::sweep(&cur, ex.dx, ex.dy);
                    let ring = boolean::op(&outer, &cur, BoolOp::Subtract);
                    (outer, ring)
                }), false)
            }
        };
        inner = Arc::new(geo.0.clone());
        out.push((key, geo, st, on_top));
    }
    (key, out)
}

fn rings_of(shape: &Shape, path: &BezPath, clip: Option<&crate::boolean::Polys>, fonts: &mut FontManager) -> (Rings, Option<crate::boolean::Polys>) {
    use crate::boolean::{self, BoolOp};
    if !shape.has_rings() {
        return (Rings::default(), None);
    }
    // Worked out relative to an anchor (see `RelArea`), shifted back here.
    let (base_key, base, at, rel) = if matches!(shape.kind, ShapeKind::Group { .. }) {
        // Around everything the group shows (children's effects included).
        let (k, b, at) = silhouette_with(shape, fonts, false);
        (k, b, at, BezPath::new())
    } else {
        let at = path_anchor(path);
        let rel = kurbo::Affine::translate(-at) * path.clone();
        let (k, b) = leaf_base(shape, &rel);
        (k, b, at, rel)
    };
    let (_, chain) = ring_chain(shape, &rel, base_key, base.clone(), fonts);
    let clip = clip.map(|c| shift_polys(c, -at));
    let clip = clip.as_ref();
    let back = kurbo::Affine::translate(at);
    let mut under: Vec<(BezPath, Paint, document::GeoStep)> = Vec::new();
    let mut over: Vec<(BezPath, Paint, document::GeoStep)> = Vec::new();
    for (_, geo, st, on_top) in &chain {
        let paint = match st {
            document::GeoStep::Outline(i) => shape.outlines[*i].paint(),
            document::GeoStep::Extrude => shape.extrude.as_ref().unwrap().paint(),
        };
        let ring = back
            * match clip {
                Some(c) => geom::polys_to_bez(&boolean::op(&geo.1, c, BoolOp::Intersect)),
                None => geom::polys_to_bez(&geo.1),
            };
        if *on_top {
            over.push((ring, paint, *st));
        } else {
            under.push((ring, paint, *st));
        }
    }
    under.reverse();
    let n_over = over.len();
    let (mut list, mut steps) = (Vec::new(), Vec::new());
    for (p, paint, st) in under.into_iter().chain(over) {
        list.push((p, paint));
        steps.push(st);
    }
    let last: &boolean::Polys = chain.last().map(|s| &s.1.0).unwrap_or(&base);
    let area = match clip {
        Some(c) => boolean::op(last, c, BoolOp::Intersect),
        None => last.clone(),
    };
    (Rings { list, over: n_over, steps }, Some(shift_polys(&area, at)))
}

/// Text with per-range colours: the fill keeps the glyphs in the shape's own
/// fill; the others come back by colour (document space, clipped).
fn split_text_colors(shape: &Shape, t: &TextLayout, fx: &mut Effects) -> Vec<(BezPath, document::Rgba)> {
    if t.colored.is_empty() {
        return Vec::new();
    }
    let clipped = |p: BezPath| match &fx.clip {
        Some(c) => geom::polys_to_bez(&crate::boolean::op(&crate::boolean::path_to_polys(&p, FillRule::NonZero), c, crate::boolean::BoolOp::Intersect)),
        None => p,
    };
    fx.fill_path = clipped(shape.transform * t.path.clone());
    fx.fill_rule = FillRule::NonZero;
    t.colored.iter().map(|(p, c)| (clipped(shape.transform * p.clone()), *c)).collect()
}

fn effects(shape: &Shape, path: &BezPath, fonts: &mut FontManager) -> Effects {
    use crate::boolean::{self, BoolOp};
    use crate::strokes::StrokePart;
    let stroke = shape.stroke.as_ref().filter(|s| s.width > 0.0);
    let mut stroke_parts = stroke.map(|s| crate::strokes::stroke_parts(path, s, shape.fill_rule));
    let clip = shape.clip.as_ref().map(|c| {
        let (cp, _) = compute_outline(c, fonts);
        boolean::path_to_polys(&cp, c.fill_rule)
    });
    let (rings, ring_area) = rings_of(shape, path, clip.as_ref(), fonts);
    let (fill_path, fill_rule) = match &clip {
        Some(c) => {
            let f = boolean::op(&boolean::path_to_polys(path, shape.fill_rule), c, BoolOp::Intersect);
            if let (Some(st), Some(parts)) = (stroke, &mut stroke_parts) {
                let area = boolean::op(&crate::strokes::stroke_area(path, st, shape.fill_rule), c, BoolOp::Intersect);
                *parts = vec![StrokePart::Fill(geom::polys_to_bez(&area), FillRule::EvenOdd)];
            }
            (geom::polys_to_bez(&f), FillRule::EvenOdd)
        }
        None => (path.clone(), shape.fill_rule),
    };
    Effects { fill_path, fill_rule, stroke_parts, clip, rings, ring_area }
}

#[derive(Default)]
pub struct GeoCache {
    map: HashMap<u64, CachedShape>,
    textures: HashMap<TexKey, TextureHandle>,
    shadows: HashMap<u64, ShadowTex>,
    blurs: HashMap<u64, BlurTex>,
    inner: HashMap<u64, InnerTex>,
    noise: Option<TextureHandle>,
    /// Document state `prune` last ran for.
    pruned: Option<(u64, usize, usize)>,
    /// Top-level shapes' hit areas (bounds grown by their effects) for a
    /// document revision: hit-testing scans this flat list first.
    hit_boxes: Option<((u64, u64, usize), std::sync::Arc<Vec<Rect>>)>,
    /// Textures of shapes drawn through SVG (blend modes, masks).
    /// By shape, and whether it's for a thumbnail.
    svg_tex: HashMap<(u64, bool), svg_paint::SvgTex>,
    /// A thumbnail is being painted.
    thumbnail: bool,
}

#[path = "render_svg.rs"]
pub mod svg_paint;

const NOISE_TILE: usize = 128;

/// A document's images by id.
pub type Images = std::collections::BTreeMap<u64, document::ImageAsset>;

/// Triangles with their fill.
type Layer<'a> = (&'a [[f32; 2]], &'a [u32], Shade);

fn mesh_shade(m: &MeshData) -> Shade {
    if let Some(s) = &m.shade {
        return s.clone();
    }
    // Images without pixels: a neutral grey.
    let col = if m.texture.is_some() { Color32::from_gray(160).gamma_multiply(m.color.a() as f32 / 255.0) } else { m.color };
    Shade::Flat([col.r(), col.g(), col.b(), col.a()].map(|v| v as f32 / 255.0))
}

/// Paint layers bottom-up into premultiplied RGBA planes.
fn composite(layers: &[Layer], rect: Rect, scale: f64, w: usize, h: usize) -> [Vec<f32>; 4] {
    use mtzd_pixels::raster::{self, Fill};
    let mut planes = raster::planes(w, h);
    let mut mask = vec![0.0f32; w * h];
    for (n, (verts, indices, shade)) in layers.iter().enumerate() {
        if n > 0 {
            mask.fill(0.0);
        }
        raster_triangles(&mut mask, w, h, rect, scale, verts, indices);
        match shade {
            Shade::Flat(c) => raster::paint(&mut planes, &mask, w, h, &Fill::Flat(*c)),
            Shade::Grad(g) => {
                let at = |x: usize, y: usize| g.premul_at(Point::new(rect.x0 + (x as f64 + 0.5) / scale, rect.y0 + (y as f64 + 0.5) / scale));
                raster::paint(&mut planes, &mask, w, h, &Fill::With(&at));
            }
            Shade::Image(f) => {
                let (px, iw, ih) = f.copy(scale);
                let to_uv = (f.to_uv * Affine::translate((rect.x0, rect.y0)) * Affine::scale(1.0 / scale)).as_coeffs();
                let img = raster::Image { px: &px, w: iw as usize, h: ih as usize, to_uv, tiled: f.tiled, opacity: f.opacity };
                raster::paint(&mut planes, &mask, w, h, &Fill::Image(img));
            }
        }
    }
    planes
}

/// Grain value for a pixel: (strength 0..1, lighten?) — same distribution as
/// the on-screen noise texture.
fn grain(x: usize, y: usize) -> (f32, bool) {
    let mut h = (x as u32).wrapping_mul(0x9E37_79B1) ^ (y as u32).wrapping_mul(0x85EB_CA77) ^ 0xC2B2_AE3D;
    h ^= h >> 15;
    h = h.wrapping_mul(0x2C1B_3C6D);
    h ^= h >> 12;
    let v = (h >> 24) as i32;
    (((v - 128).unsigned_abs() * 2).min(255) as f32 / 255.0, v >= 128)
}

/// A rasterized shape: straight-alpha RGBA8 covering `rect` (document space).
pub struct Raster {
    pub rect: Rect,
    pub w: usize,
    pub h: usize,
    pub rgba: Vec<u8>,
}

/// Pixel scale for `rect` at `scale` px per document unit, capped in size.
fn raster_dims(rect: Rect, scale: f64, max_px: f64) -> (f64, usize, usize) {
    let scale = scale.min(max_px / rect.width().max(rect.height()).max(1e-6));
    (scale, ((rect.width() * scale).ceil() as usize).max(1), ((rect.height() * scale).ceil() as usize).max(1))
}

fn to_raster(planes: &[Vec<f32>; 4], rect: Rect, w: usize, h: usize) -> Raster {
    let mut rgba = Vec::with_capacity(w * h * 4);
    for i in 0..w * h {
        let a = planes[3][i].clamp(0.0, 1.0);
        let un = |v: f32| if a > 1e-6 { (v / a).clamp(0.0, 1.0) } else { 0.0 };
        rgba.extend([un(planes[0][i]), un(planes[1][i]), un(planes[2][i]), a].map(|v| (v * 255.0).round() as u8));
    }
    Raster { rect, w, h, rgba }
}

/// Tessellated layers of a shape (rings, fill, stroke), with clip applied.
/// Fill of an outline ring for the CPU rasterizer.
fn ring_shade(shape: &Shape, ring: &BezPath, paint: &Paint, opacity: f32) -> Option<Shade> {
    match paint {
        Paint::Gradient(g) => Some(Shade::Grad(Arc::new(GradSampler::new(shape, ring_bounds(shape, ring), g, opacity)))),
        Paint::Solid(c) => {
            let a = c.a * opacity;
            Some(Shade::Flat([c.r * a, c.g * a, c.b * a, a]))
        }
        Paint::Image(_) => None,
    }
}

/// A layer drawn `k` times as opaque (group opacity).
fn scale_shade(sh: Shade, k: f32) -> Shade {
    match sh {
        Shade::Flat(c) => Shade::Flat(c.map(|v| v * k)),
        Shade::Grad(g) => Shade::Grad(Arc::new(GradSampler { grad: g.grad.clone(), to_unit: g.to_unit, opacity: g.opacity * k, mesh: g.mesh.clone() })),
        Shade::Image(f) => Shade::Image(Arc::new(ImageFill { opacity: f.opacity * k, ..(*f).clone() })),
    }
}

fn shape_layers(shape: &Shape, images: &Images, fonts: &mut FontManager, tol: f64) -> (Vec<(Vec<[f32; 2]>, Vec<u32>, Shade)>, Option<Rect>, usize) {
    if let ShapeKind::Group { children } = &shape.kind {
        // The group's rings, then its children (with the group's opacity).
        let (path, _) = compute_outline(shape, fonts);
        let (rings, _) = rings_of(shape, &path, None, fonts);
        let mut out = Vec::new();
        let mut bounds = None;
        let mut add_rings = |list: &[(BezPath, Paint)], out: &mut Vec<_>| {
            for (p, paint) in list {
                if let Some(sh) = ring_shade(shape, p, paint, shape.opacity) {
                    let (v, i) = tessellate_fill_raw(p, tol, FillRule::EvenOdd);
                    out.push((v, i, sh));
                }
                bounds = geom::union_rect(bounds, geom::path_bounds(p).unwrap_or_default());
            }
        };
        add_rings(rings.under(), &mut out);
        let n = out.len();
        let mut kids = Vec::new();
        let mut kb = None;
        for c in children.iter().filter(|c| c.visible) {
            let (layers, b, _) = shape_layers(c, images, fonts, tol);
            kids.extend(layers.into_iter().map(|(v, i, sh)| (v, i, scale_shade(sh, shape.opacity))));
            if let Some(b) = b {
                kb = geom::union_rect(kb, b);
            }
        }
        out.extend(kids);
        add_rings(rings.over(), &mut out);
        if let Some(b) = kb {
            bounds = geom::union_rect(bounds, b);
        }
        return (out, bounds, n);
    }
    let (path, text) = compute_outline(shape, fonts);
    let mut fx = effects(shape, &path, fonts);
    let text_colors = text.as_ref().map(|t| split_text_colors(shape, t, &mut fx)).unwrap_or_default();
    let mut out = Vec::new();
    let pm = |c: document::Rgba, o: f32| {
        let a = c.a * o;
        [c.r * a, c.g * a, c.b * a, a]
    };
    let ring_layer = |p: &BezPath, paint: &Paint| ring_shade(shape, p, paint, shape.opacity).map(|sh| (tessellate_fill_raw(p, tol, FillRule::EvenOdd), sh));
    for (p, paint) in fx.rings.under() {
        if let Some(((v, i), sh)) = ring_layer(p, paint) {
            out.push((v, i, sh));
        }
    }
    let rings = out.len();
    for paint in shape.fill.iter().chain(shape.fills.iter()) {
        let (v, i) = tessellate_fill_raw(&fx.fill_path, tol, fx.fill_rule);
        let col = match paint {
            Paint::Solid(c) => Shade::Flat(pm(*c, shape.opacity)),
            Paint::Image(img) => {
                let fill = images.get(&img.image).and_then(|a| ImageFill::new(shape, img, a, shape_local_bounds(shape, &path), shape.opacity));
                match fill {
                    Some(f) => Shade::Image(Arc::new(f)),
                    None => Shade::Flat(pm(document::Rgba::rgb(0.63, 0.63, 0.63), img.opacity * shape.opacity)),
                }
            }
            Paint::Gradient(g) => {
                let lb = shape_local_bounds(shape, &path);
                Shade::Grad(Arc::new(GradSampler::new(shape, lb, g, shape.opacity)))
            }
        };
        out.push((v, i, col));
    }
    for (p, c) in &text_colors {
        let (v, i) = tessellate_fill_raw(p, tol, FillRule::NonZero);
        out.push((v, i, Shade::Flat(pm(*c, shape.opacity))));
    }
    for st in &shape.strokes {
        for part in crate::strokes::stroke_parts(&path, st, shape.fill_rule) {
            let (v, i) = match &part {
                crate::strokes::StrokePart::Line(p) => tessellate_stroke_raw(p, tol, st),
                crate::strokes::StrokePart::Fill(p, rule) => tessellate_fill_raw(p, tol, *rule),
            };
            out.push((v, i, Shade::Flat(pm(st.color, shape.opacity))));
        }
    }
    if let (Some(st), Some(parts)) = (&shape.stroke, &fx.stroke_parts) {
        for part in parts {
            let (v, i) = match part {
                crate::strokes::StrokePart::Line(p) => tessellate_stroke_raw(p, tol, st),
                crate::strokes::StrokePart::Fill(p, rule) => tessellate_fill_raw(p, tol, *rule),
            };
            out.push((v, i, Shade::Flat(pm(st.color, shape.opacity))));
        }
    }
    // Inside / centred outlines over everything.
    for (p, paint) in fx.rings.over() {
        if let Some(((v, i), sh)) = ring_layer(p, paint) {
            out.push((v, i, sh));
        }
    }
    let mut bounds = match &text {
        Some(t) => Some(shape.transform.transform_rect_bbox(t.bounds)),
        None => geom::path_bounds(&path),
    };
    if let (Some(b), Some(c)) = (bounds, fx.clip.as_ref().and_then(|c| crate::boolean::bounds(c))) {
        bounds = Some(b.intersect(c));
    }
    (out, bounds, rings)
}

/// How strongly an inner shadow darkens each pixel of a shape whose
/// coverage is `cover` (0..1 per pixel, already scaled by colour alpha
/// and opacity: multiply by the shadow colour). The raster must extend
/// `sh.reach()` beyond the shape.
fn inner_shadow_mask(cover: &[f32], w: usize, h: usize, scale: f64, sh: &document::Shadow) -> Vec<f32> {
    let off = [(sh.dx * scale).round() as isize, (sh.dy * scale).round() as isize];
    mtzd_pixels::raster::inner_shadow(cover, w, h, sh.sigma() * scale, off, sh.color.a)
}

/// Inner shadow composited over premultiplied planes, keeping their alpha.
fn apply_inner_shadow(planes: &mut [Vec<f32>; 4], w: usize, h: usize, scale: f64, sh: &document::Shadow, opacity: f32) {
    let k = inner_shadow_mask(&planes[3], w, h, scale, sh);
    let c = [sh.color.r, sh.color.g, sh.color.b];
    for i in 0..w * h {
        let a = k[i] * opacity;
        if a <= 0.0 {
            continue;
        }
        for ch in 0..3 {
            planes[ch][i] = planes[ch][i] * (1.0 - a) + c[ch] * a * planes[3][i];
        }
    }
}

/// How far the layer blur spreads beyond the shape.
pub fn blur_reach(shape: &Shape) -> f64 {
    if shape.blur_keep_edges { 0.0 } else { shape.blur.max(0.0) * 1.5 }
}

/// How far the inner shadow needs to look outside the shape.
pub fn inner_reach(shape: &Shape) -> f64 {
    shape.inner_shadow.as_ref().map(|s| s.reach() + 1.0).unwrap_or(0.0)
}

/// Rasterize a shape with its noise and blur (and drop shadow underneath),
/// at `scale` pixels per document unit. Used where the effect has no vector
/// equivalent (PDF).
pub fn rasterize_shape(shape: &Shape, images: &Images, fonts: &mut FontManager, scale: f64, max_px: f64) -> Option<Raster> {
    let (layers, bounds, rings) = shape_layers(shape, images, fonts, (0.25 / scale).clamp(1e-3, 1.0));
    let b = bounds?;
    let sigma = shape.blur.max(0.0) / 2.0;
    let pad = effect_reach(shape) + sigma * 3.0 + shadow_reach(shape) + inner_reach(shape) + 2.0;
    let rect = b.inflate(pad, pad);
    let (scale, w, h) = raster_dims(rect, scale, max_px);
    let refs: Vec<Layer> = layers.iter().map(|(v, i, c)| (v.as_slice(), i.as_slice(), c.clone())).collect();
    let mut planes = composite(&refs[..rings], rect, scale, w, h);
    // Inner shadow and noise apply to fill and stroke, like on screen.
    let mut top = composite(&refs[rings..], rect, scale, w, h);
    if let Some(sh) = &shape.inner_shadow {
        apply_inner_shadow(&mut top, w, h, scale, sh, shape.opacity);
    }
    if shape.noise > 0.0 {
        let n = shape.noise.clamp(0.0, 1.0);
        for y in 0..h {
            for x in 0..w {
                let i = y * w + x;
                let a = top[3][i];
                if a <= 0.0 {
                    continue;
                }
                let (g, light) = grain(x, y);
                let k = g * n;
                for ch in 0..3 {
                    top[ch][i] = top[ch][i] * (1.0 - k) + if light { a * k } else { 0.0 };
                }
            }
        }
    }
    mtzd_pixels::raster::over(&mut planes, &top);
    if sigma > 0.0 && shape.blur_keep_edges {
        mtzd_pixels::raster::blur_colour(&mut planes, w, h, sigma * scale, false);
    } else if sigma > 0.0 {
        mtzd_pixels::raster::blur_planes(&mut planes, w, h, sigma * scale);
    }
    if let Some(sh) = &shape.shadow {
        // Shadow: blurred alpha of the result, offset, under the shape.
        let mut mask = planes[3].clone();
        mtzd_pixels::raster::gaussian_blur(&mut mask, w, h, sh.sigma() * scale);
        let (dx, dy) = ((sh.dx * scale).round() as isize, (sh.dy * scale).round() as isize);
        let c = sh.color;
        let ca = c.a * shape.opacity;
        for y in 0..h as isize {
            for x in 0..w as isize {
                let (sx, sy) = (x - dx, y - dy);
                if sx < 0 || sy < 0 || sx >= w as isize || sy >= h as isize {
                    continue;
                }
                let m = mask[(sy as usize) * w + sx as usize] * ca;
                let i = y as usize * w + x as usize;
                let inv = 1.0 - planes[3][i];
                let sc = [c.r * m, c.g * m, c.b * m, m];
                for ch in 0..4 {
                    planes[ch][i] += sc[ch] * inv;
                }
            }
        }
    }
    Some(to_raster(&planes, rect, w, h))
}

/// Just the drop shadow of a shape as a raster (the shape stays vector).
pub fn rasterize_shadow(shape: &Shape, fonts: &mut FontManager, scale: f64, max_px: f64) -> Option<Raster> {
    let sh = shape.shadow.as_ref()?;
    let (layers, bounds, _) = shape_layers(shape, &Images::new(), fonts, (0.25 / scale).clamp(1e-3, 1.0));
    let b = bounds?;
    let pad = effect_reach(shape) + sh.sigma() * 3.0 + 2.0;
    let rect = b.inflate(pad, pad);
    let (scale, w, h) = raster_dims(rect, scale, max_px);
    let mut mask = vec![0.0f32; w * h];
    for (v, i, _) in &layers {
        raster_triangles(&mut mask, w, h, rect, scale, v, i);
    }
    mtzd_pixels::raster::gaussian_blur(&mut mask, w, h, sh.sigma() * scale);
    let c = sh.color;
    let ca = c.a * shape.opacity;
    let planes = [mask.iter().map(|m| m * ca * c.r).collect(), mask.iter().map(|m| m * ca * c.g).collect(), mask.iter().map(|m| m * ca * c.b).collect(), mask.iter().map(|m| m * ca).collect()];
    Some(to_raster(&planes, rect + kurbo::Vec2::new(sh.dx, sh.dy), w, h))
}

/// The mesh again, textured with screen-space grain.
fn noise_mesh(m: &MeshData, view: &View, tex: TextureId, alpha: u8) -> Mesh {
    let mut mesh = Mesh::with_texture(tex);
    let color = Color32::from_rgba_premultiplied(alpha, alpha, alpha, alpha);
    for v in &m.verts {
        let p = view.to_screen(Point::new(v[0] as f64, v[1] as f64));
        let uv = Pos2::new(p.x / NOISE_TILE as f32, p.y / NOISE_TILE as f32);
        mesh.vertices.push(Vertex { pos: p, uv, color });
    }
    mesh.indices = m.indices.clone();
    mesh
}

/// Inner shadow strength texture plus the geometry that clips it (the
/// shape's visible area, drawn textured so its edges stay crisp).
struct InnerTex {
    rev: u64,
    bucket: i32,
    rect: Rect,
    tex: TextureHandle,
    verts: Vec<[f32; 2]>,
    indices: Vec<u32>,
}

/// A blurred shape. Keeping its edges: also the geometry that cuts it out,
/// so they are as crisp as without the blur.
struct BlurTex {
    rev: u64,
    bucket: i32,
    rect: Rect,
    tex: TextureHandle,
    area: Option<(Vec<[f32; 2]>, Vec<u32>)>,
}

impl BlurTex {
    fn mesh(&self, view: &View) -> Mesh {
        let mut mesh = Mesh::with_texture(self.tex.id());
        let r = self.rect;
        match &self.area {
            None => mesh.add_rect_with_uv(view.rect_to_screen(r), egui::Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)), Color32::WHITE),
            Some((verts, indices)) => {
                let (z, o) = (view.zoom, view.origin);
                mesh.vertices = verts
                    .iter()
                    .map(|v| Vertex {
                        pos: Pos2::new(v[0] * z + o.x, v[1] * z + o.y),
                        uv: Pos2::new(((v[0] as f64 - r.x0) / r.width()) as f32, ((v[1] as f64 - r.y0) / r.height()) as f32),
                        color: Color32::WHITE,
                    })
                    .collect();
                mesh.indices = indices.clone();
            }
        }
        mesh
    }
}

/// Blurred alpha mask of a shape, rasterized at a zoom bucket.
struct ShadowTex {
    rev: u64,
    bucket: i32,
    /// Document-space rectangle the texture covers (before the offset).
    rect: Rect,
    tex: Option<TextureHandle>,
}

/// How far stroke and outline rings extend beyond the outline.
pub fn effect_reach(shape: &Shape) -> f64 {
    let own = shape.stroke.as_ref().map(|s| s.reach()).unwrap_or(0.0) + shape.outlines.iter().map(|o| o.width.max(0.0)).sum::<f64>() + shape.extrude.as_ref().map(|e| e.len()).unwrap_or(0.0);
    match &shape.kind {
        // Children's strokes and outlines reach past the group's outline.
        ShapeKind::Group { children } => own + children.iter().filter(|c| c.visible).map(effect_reach).fold(0.0, f64::max),
        _ => own,
    }
}

pub fn shadow_reach(shape: &Shape) -> f64 {
    shape.shadow.as_ref().map(|s| s.reach()).unwrap_or(0.0)
}

/// Largest shadow texture side in pixels.
const SHADOW_MAX_PX: f64 = 1024.0;

/// Rasterize triangles (document space) into an alpha mask.
fn raster_triangles(mask: &mut [f32], w: usize, h: usize, rect: Rect, scale: f64, verts: &[[f32; 2]], indices: &[u32]) {
    mtzd_pixels::raster::triangles(mask, w, h, [rect.x0, rect.y0], scale, verts, indices);
}

/// Upload a texture, scaled down to fit the GPU's largest texture side
/// (egui panics on bigger ones; images can be any size).
pub fn load_texture(ctx: &egui::Context, name: impl Into<String>, img: egui::ColorImage, opts: egui::TextureOptions) -> TextureHandle {
    let max = ctx.input(|i| i.max_texture_side).max(1);
    ctx.load_texture(name, fit_texture(img, max), opts)
}

/// `img` scaled down (keeping its aspect) so neither side exceeds `max`.
pub fn fit_texture(img: egui::ColorImage, max: usize) -> egui::ColorImage {
    let [w, h] = img.size;
    if w <= max && h <= max {
        return img;
    }
    let k = max as f64 / w.max(h) as f64;
    let (nw, nh) = (((w as f64 * k).round() as u32).clamp(1, max as u32), ((h as f64 * k).round() as u32).clamp(1, max as u32));
    // Premultiplied pixels average correctly.
    let out = mtzd_pixels::reduce_premultiplied(img.as_raw(), w as u32, h as u32, nw, nh);
    egui::ColorImage::from_rgba_premultiplied([nw as usize, nh as usize], &out)
}

pub fn zoom_bucket(zoom: f32) -> i32 {
    zoom.max(1e-4).log2().floor() as i32
}

/// Outline + optional text layout for a shape in document space.
pub fn compute_outline(shape: &Shape, fonts: &mut FontManager) -> (BezPath, Option<TextLayout>) {
    match &shape.kind {
        ShapeKind::Text(td) => {
            fonts.ensure_available(&td.family, td.weight, td.italic);
            let layout = fonts.layout(td);
            let mut all = layout.path.clone();
            for (p, _) in &layout.colored {
                all.extend(p.elements().iter().copied());
            }
            (shape.transform * all, Some(layout))
        }
        ShapeKind::Compound { op, children } => (compound_outline(*op, children, fonts), None),
        // A group's outline is all of its children's (for bounds and outlines).
        ShapeKind::Group { children } => {
            let mut p = BezPath::new();
            // A bone: its own outline (an empty bone still has bounds).
            if let Some(b) = &shape.bone {
                let d = b.tail - b.head;
                let n = kurbo::Vec2::new(-d.y, d.x) * 0.1;
                let m = b.head + d * 0.18;
                p.move_to(b.head);
                p.line_to(m + n);
                p.line_to(b.tail);
                p.line_to(m - n);
                p.close_path();
            }
            for c in children.iter().filter(|c| c.visible) {
                p.extend(compute_outline(c, fonts).0.iter());
            }
            (p, None)
        }
        kind => (shape.transform * geom::local_path(kind), None),
    }
}

/// Whether the shape paints anything (an empty frame rectangle doesn't).
fn paints(s: &Shape) -> bool {
    match &s.kind {
        ShapeKind::Group { children } => children.iter().any(|c| c.visible && paints(c)),
        ShapeKind::Text(_) => true,
        _ => s.fill.is_some() || !s.fills.is_empty() || s.stroke.as_ref().is_some_and(|st| st.width > 0.0) || !s.strokes.is_empty() || s.has_rings(),
    }
}

/// Whether the shape, or one inside it, is clipped or masked (shows less
/// than its outline).
pub fn has_clip(s: &Shape) -> bool {
    s.clip.is_some() || s.mask.as_ref().is_some_and(|m| !m.invert) || matches!(s.kind, ShapeKind::Group { .. }) && s.kind.children().is_some_and(|c| c.iter().any(has_clip))
}

/// Live boolean of a compound's children (document space).
pub fn compound_outline(op: crate::boolean::BoolOp, children: &[Shape], fonts: &mut FontManager) -> BezPath {
    let mut acc: Option<crate::boolean::Polys> = None;
    for c in children {
        let (p, _) = compute_outline(c, fonts);
        let polys = crate::boolean::path_to_polys(&p, c.fill_rule);
        acc = Some(match acc {
            None => polys,
            Some(a) => crate::boolean::op(&a, &polys, op),
        });
    }
    acc.map(|p| geom::polys_to_bez(&p)).unwrap_or_default()
}

/// Local-space bounds used for image fills.
fn local_bounds(shape: &Shape, cache: &CachedShape) -> Rect {
    if let Some((w, h)) = shape.kind.size() {
        return Rect::new(0.0, 0.0, w, h);
    }
    let inv = shape.transform.inverse();
    let local = inv * (*cache.doc_path).clone();
    geom::path_bounds(&local).unwrap_or(Rect::new(0.0, 0.0, 1.0, 1.0))
}

impl GeoCache {
    pub fn get(&self, id: u64) -> Option<&CachedShape> {
        self.map.get(&id)
    }

    pub fn invalidate_all(&mut self) {
        self.map.clear();
    }

    /// Ensure outline geometry is up to date.
    /// Hit areas of the top-level shapes (same order): bounds grown by effect
    /// reach; groups cover everything (their children are tested).
    pub fn hit_boxes(&mut self, doc: &Document, fonts: &mut FontManager) -> std::sync::Arc<Vec<Rect>> {
        let key = (doc.revision(), fonts.generation, doc.shapes().len());
        if let Some((k, v)) = &self.hit_boxes {
            if *k == key {
                return v.clone();
            }
        }
        let all = Rect::new(f64::NEG_INFINITY, f64::NEG_INFINITY, f64::INFINITY, f64::INFINITY);
        let none = Rect::new(f64::NAN, f64::NAN, f64::NAN, f64::NAN);
        let boxes: Vec<Rect> = doc
            .shapes()
            .iter()
            .map(|s| {
                if matches!(s.kind, ShapeKind::Group { .. }) {
                    return all;
                }
                let r = effect_reach(s);
                self.update(s, fonts).bounds.map(|b| b.inflate(r, r)).unwrap_or(none)
            })
            .collect();
        let v = std::sync::Arc::new(boxes);
        self.hit_boxes = Some((key, v.clone()));
        v
    }

    pub fn update(&mut self, shape: &Shape, fonts: &mut FontManager) -> &CachedShape {
        let font_gen = if matches!(shape.kind, ShapeKind::Text(_)) { fonts.generation } else { 0 };
        let stale = match self.map.get(&shape.id) {
            Some(c) => c.rev != shape.rev || c.font_gen != font_gen || c.stale_gen.is_some_and(|g| g != crate::geo_memo::generation()),
            None => true,
        };
        if stale {
            let gen_before = crate::geo_memo::generation();
            let (path, text) = compute_outline(shape, fonts);
            let mut bounds = match &text {
                Some(t) => Some(shape.transform.transform_rect_bbox(t.bounds)),
                None => geom::path_bounds(&path),
            };
            let (mut fx, rings_stale) = crate::geo_memo::allow_stale(|| effects(shape, &path, fonts));
            let text_colors = text.as_ref().map(|t| split_text_colors(shape, t, &mut fx)).unwrap_or_default();
            if let Some(c) = &fx.clip {
                let cb = crate::boolean::bounds(c);
                bounds = match (bounds, cb) {
                    (Some(b), Some(cb)) => {
                        let i = b.intersect(cb);
                        Some(if i.width() < 0.0 || i.height() < 0.0 { Rect::from_origin_size(cb.origin(), (0.0, 0.0)) } else { i })
                    }
                    (b, _) => b,
                };
                // Tighter: what's left of the fill and stroke after clipping.
                let mut shown: Option<Rect> = None;
                let mut add = |p: &BezPath| {
                    if let Some(b) = geom::path_bounds(p) {
                        shown = geom::union_rect(shown, b);
                    }
                };
                if shape.fill.is_some() || !shape.fills.is_empty() || text.is_some() {
                    add(&fx.fill_path);
                }
                for (p, _) in &text_colors {
                    add(p);
                }
                for part in fx.stroke_parts.iter().flatten() {
                    match part {
                        crate::strokes::StrokePart::Line(p) | crate::strokes::StrokePart::Fill(p, _) => add(p),
                    }
                }
                if let Some(sb) = shown {
                    bounds = Some(bounds.map_or(sb, |b| b.intersect(sb)));
                }
            }
            // A group with clipped (or masked) shapes inside: only what
            // shows counts, and its outline is the clip (a frame's edge).
            let mut frame = None;
            if let ShapeKind::Group { children } = &shape.kind
                && children.iter().any(has_clip)
            {
                bounds = None;
                for c in children.iter().filter(|c| c.visible) {
                    let b = self.update(c, fonts).bounds;
                    if let Some(b) = b.filter(|_| paints(c)) {
                        bounds = geom::union_rect(bounds, b);
                    }
                }
                if bounds.is_none() {
                    for c in children.iter().filter(|c| c.visible) {
                        if let Some(b) = self.update(c, fonts).bounds {
                            bounds = geom::union_rect(bounds, b);
                        }
                    }
                }
                // The distinct clips of the shapes inside, merged.
                // (Only when everything inside is clipped: a frame.)
                let mut clips: Vec<&Shape> = Vec::new();
                let mut leaves = Vec::new();
                let mut all = true;
                fn walk<'a>(s: &'a Shape, clips: &mut Vec<&'a Shape>, leaves: &mut Vec<&'a Shape>, all: &mut bool) {
                    match &s.kind {
                        ShapeKind::Group { children } => children.iter().filter(|c| c.visible).for_each(|c| walk(c, clips, leaves, all)),
                        _ => match s.clip.as_deref() {
                            Some(c) if !clips.contains(&c) => {
                                clips.push(c);
                                leaves.push(s);
                            }
                            Some(_) => {}
                            None => *all = false,
                        },
                    }
                }
                walk(shape, &mut clips, &mut leaves, &mut all);
                if !all {
                    leaves.clear();
                }
                let polys: Vec<Arc<crate::boolean::Polys>> = leaves.iter().filter_map(|l| self.update(l, fonts).clip.clone()).collect();
                let refs: Vec<&crate::boolean::Polys> = polys.iter().map(|p| p.as_ref()).collect();
                let merged = if refs.len() == 1 { refs[0].clone() } else { crate::boolean::union_all(&refs) };
                if !merged.is_empty() {
                    if let Some(fb) = crate::boolean::bounds(&merged) {
                        bounds = bounds.map(|b| {
                            let i = b.intersect(fb);
                            if i.width() < 0.0 || i.height() < 0.0 { b } else { i }
                        });
                    }
                    frame = Some(Arc::new(geom::polys_to_bez(&merged)));
                }
            }
            // A mask hides everything outside its shape.
            if let (Some(b), Some(m)) = (bounds, shape.mask.as_ref().filter(|m| !m.invert)) {
                let mb = kurbo::Shape::bounding_box(&compute_outline(&m.shape, fonts).0);
                let i = b.intersect(mb);
                bounds = Some(if i.width() < 0.0 || i.height() < 0.0 { Rect::from_origin_size(mb.origin(), (0.0, 0.0)) } else { i });
            }
            self.map.insert(
                shape.id,
                CachedShape {
                    rev: shape.rev,
                    font_gen,
                    stale_gen: rings_stale.then_some(gen_before),
                    doc_path: Arc::new(path),
                    bounds,
                    text: text.map(Arc::new),
                    bucket: i32::MIN,
                    fill: None,
                    stroke: None,
                    stroke_parts: fx.stroke_parts.map(Arc::new),
                    fill_path: Arc::new(fx.fill_path),
                    fill_rule: fx.fill_rule,
                    clip: fx.clip.map(Arc::new),
                    rings: Arc::new(fx.rings),
                    ring_area: fx.ring_area.map(Arc::new),
                    ring_meshes: Vec::new(),
                    text_colors: Arc::new(text_colors),
                    extra_meshes: Vec::new(),
                    fill_extra: Vec::new(),
                    stroke_extra: Vec::new(),
                    frame,
                },
            );
        }
        self.map.get(&shape.id).unwrap()
    }

    fn ensure_meshes(&mut self, shape: &Shape, doc: &Document, bucket: i32) {
        let Some(c) = self.map.get_mut(&shape.id) else { return };
        if c.bucket == bucket {
            return;
        }
        c.bucket = bucket;
        let tol = 0.2 / 2f64.powi(bucket);
        let tol = tol.clamp(1e-4, 5.0);
        c.fill = None;
        c.stroke = None;
        c.extra_meshes = c
            .text_colors
            .iter()
            .map(|(p, col)| {
                let (verts, indices) = tessellate_fill_raw(p, tol, FillRule::NonZero);
                MeshData { verts, uvs: Vec::new(), indices, texture: None, color: col.to_color32(shape.opacity), shade: None }
            })
            .collect();
        c.ring_meshes = c
            .rings
            .list
            .iter()
            .map(|(p, paint)| {
                let (verts, indices) = tessellate_fill_raw(p, tol, FillRule::EvenOdd);
                match paint {
                    Paint::Gradient(g) => {
                        let gs = GradSampler::new(shape, ring_bounds(shape, p), g, shape.opacity);
                        let uvs = verts.iter().map(|v| gs.uv(Point::new(v[0] as f64, v[1] as f64))).collect();
                        MeshData {
                            verts,
                            uvs,
                            indices,
                            texture: Some(TexKey::Gradient(g.ramp_key(), g.kind)),
                            color: Color32::from_white_alpha((shape.opacity * 255.0).round() as u8),
                            shade: Some(Shade::Grad(Arc::new(gs))),
                        }
                    }
                    other => {
                        let col = other.solid().unwrap_or(document::Rgba::BLACK);
                        MeshData { verts, uvs: Vec::new(), indices, texture: None, color: col.to_color32(shape.opacity), shade: None }
                    }
                }
            })
            .collect();
        let lb = local_bounds(shape, c);
        c.fill_extra.clear();
        if shape.fill.is_some() || !shape.fills.is_empty() {
            let (verts, indices) = tessellate_fill_raw(&c.fill_path, tol, c.fill_rule);
            c.fill = shape.fill.as_ref().and_then(|p| paint_mesh(shape, p, verts.clone(), indices.clone(), lb, doc));
            c.fill_extra = shape.fills.iter().filter_map(|p| paint_mesh(shape, p, verts.clone(), indices.clone(), lb, doc)).collect();
        }
        if let (Some(s), Some(parts)) = (&shape.stroke, &c.stroke_parts) {
            c.stroke = stroke_mesh(s, parts, tol, shape.opacity);
        }
        c.stroke_extra = shape
            .strokes
            .iter()
            .filter_map(|st| {
                let parts = match &c.clip {
                    // Clipped like the main stroke.
                    Some(clip) => {
                        let area = crate::boolean::op(&crate::strokes::stroke_area(&c.doc_path, st, shape.fill_rule), clip, crate::boolean::BoolOp::Intersect);
                        vec![crate::strokes::StrokePart::Fill(geom::polys_to_bez(&area), FillRule::EvenOdd)]
                    }
                    None => crate::strokes::stroke_parts(&c.doc_path, st, shape.fill_rule),
                };
                stroke_mesh(st, &parts, tol, shape.opacity)
            })
            .collect();
    }

    fn texture(&mut self, ctx: &egui::Context, doc: &Document, key: TexKey, shape: &Shape) -> Option<TextureId> {
        if let Some(t) = self.textures.get(&key) {
            return Some(t.id());
        }
        let (image, tiled) = match key {
            TexKey::Image(i, t) => (i, t),
            TexKey::Gradient(rk, _) => {
                // The fill's gradient, or an outline step's.
                let fills = shape.fill.iter().chain(shape.fills.iter()).filter_map(|p| match p {
                    Paint::Gradient(g) => Some(g.clone()),
                    _ => None,
                });
                let g = fills.chain(shape.ring_gradients().cloned()).find(|g| g.ramp_key() == rk)?;
                let g = &g;
                let img = ramp_image(g);
                let handle = load_texture(ctx, format!("grad-{:x}", g.ramp_key()), img, egui::TextureOptions::LINEAR);
                let id = handle.id();
                self.textures.insert(key, handle);
                return Some(id);
            }
        };
        let asset = doc.images.get(&image)?;
        let rgba = asset.rgba.as_ref()?;
        let (w, h) = (asset.width as usize, asset.height as usize);
        let img = if tiled {
            egui::ColorImage::from_rgba_unmultiplied([w, h], rgba)
        } else {
            let (pw, ph) = (w + 2, h + 2);
            let mut padded = vec![0u8; pw * ph * 4];
            for y in 0..h {
                let src = &rgba[y * w * 4..(y + 1) * w * 4];
                let dst = ((y + 1) * pw + 1) * 4;
                padded[dst..dst + w * 4].copy_from_slice(src);
            }
            egui::ColorImage::from_rgba_unmultiplied([pw, ph], &padded)
        };
        let opts = egui::TextureOptions {
            wrap_mode: if tiled { egui::TextureWrapMode::Repeat } else { egui::TextureWrapMode::ClampToEdge },
            ..egui::TextureOptions::LINEAR
        };
        let handle = load_texture(ctx, format!("img-{image}-{tiled}"), img, opts);
        let id = handle.id();
        self.textures.insert(key, handle);
        Some(id)
    }

    /// Build (or reuse) the blurred shadow texture of a shape.
    fn shadow_texture(&mut self, ctx: &egui::Context, shape: &Shape, doc: &Document, bucket: i32, fonts: &mut FontManager) -> Option<(TextureId, Rect)> {
        let sh = shape.shadow.as_ref()?;
        if let Some(t) = self.shadows.get(&shape.id) {
            if t.rev == shape.rev && t.bucket == bucket {
                return t.tex.as_ref().map(|x| (x.id(), t.rect));
            }
        }
        let c = self.map.get(&shape.id)?;
        let b = c.bounds?;
        let pad = effect_reach(shape) + sh.sigma() * 3.0 + 1.0;
        let rect = b.inflate(pad, pad);
        let zoom = 2f64.powi(bucket);
        let scale = zoom.min(SHADOW_MAX_PX / rect.width().max(rect.height()).max(1e-6));
        let (w, h) = (((rect.width() * scale).ceil() as usize).max(1), ((rect.height() * scale).ceil() as usize).max(1));
        let mut mask = vec![0.0f32; w * h];
        if matches!(shape.kind, ShapeKind::Group { .. }) {
            let (layers, _, _) = shape_layers(shape, &doc.images, fonts, (0.2 / zoom).clamp(1e-4, 5.0));
            for (v, i, _) in &layers {
                raster_triangles(&mut mask, w, h, rect, scale, v, i);
            }
        } else {
            for m in c.meshes() {
                raster_triangles(&mut mask, w, h, rect, scale, &m.verts, &m.indices);
            }
        }
        mtzd_pixels::raster::gaussian_blur(&mut mask, w, h, sh.sigma() * scale);
        let img = egui::ColorImage::from_rgba_premultiplied([w, h], &mtzd_pixels::raster::mask_to_rgba8(&mask));
        let tex = load_texture(ctx, format!("shadow-{}", shape.id), img, egui::TextureOptions::LINEAR);
        let id = tex.id();
        self.shadows.insert(shape.id, ShadowTex { rev: shape.rev, bucket, rect, tex: Some(tex) });
        Some((id, rect))
    }

    fn paint_shadow(&mut self, painter: &egui::Painter, shape: &Shape, doc: &Document, view: &View, bucket: i32, alpha: f32, fonts: &mut FontManager) {
        let Some(sh) = shape.shadow.clone() else { return };
        let color = sh.color.to_color32(shape.opacity).gamma_multiply(alpha);
        let off = kurbo::Vec2::new(sh.dx, sh.dy);
        let group = matches!(shape.kind, ShapeKind::Group { .. });
        if sh.sigma() * view.zoom as f64 <= 0.35 && !group {
            // Hard shadow: repaint the geometry offset.
            let Some(c) = self.map.get(&shape.id) else { return };
            for m in c.meshes() {
                let mut mesh = Mesh::default();
                for v in &m.verts {
                    let p = view.to_screen(Point::new(v[0] as f64, v[1] as f64) + off);
                    mesh.vertices.push(Vertex { pos: p, uv: egui::epaint::WHITE_UV, color });
                }
                mesh.indices = m.indices.clone();
                if !mesh.indices.is_empty() {
                    painter.add(mesh);
                }
            }
            return;
        }
        let ctx = painter.ctx().clone();
        if let Some((tex, rect)) = self.shadow_texture(&ctx, shape, doc, bucket, fonts) {
            let r = view.rect_to_screen(rect + off);
            let mut mesh = Mesh::with_texture(tex);
            mesh.add_rect_with_uv(r, egui::Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)), color);
            painter.add(mesh);
        }
    }

    /// Build (or reuse) the inner shadow of a shape: a texture of the
    /// shadow's strength (extending past the edges) and the area it covers.
    fn inner_texture(&mut self, ctx: &egui::Context, shape: &Shape, bucket: i32, fonts: &mut FontManager) -> Option<&InnerTex> {
        let sh = shape.inner_shadow.as_ref()?;
        let fresh = self.inner.get(&shape.id).is_some_and(|t| t.rev == shape.rev && t.bucket == bucket);
        if !fresh {
            let c = self.map.get(&shape.id)?;
            let b = c.bounds?;
            let zoom = 2f64.powi(bucket);
            let tol = (0.2 / zoom).clamp(1e-4, 5.0);
            // The covered area: the fill mesh itself when that's all there is
            // (identical edges), else the union of fill and stroke.
            let (verts, indices) = match (&c.fill, &c.stroke, &shape.kind) {
                (Some(f), None, k) if !matches!(k, ShapeKind::Group { .. }) => (f.verts.clone(), f.indices.clone()),
                _ => {
                    use crate::boolean::{self, BoolOp};
                    let mut area = if matches!(shape.kind, ShapeKind::Group { .. }) {
                        group_area(shape, fonts)
                    } else {
                        let path = c.doc_path.clone();
                        let mut a: boolean::Polys = Vec::new();
                        if shape.fill.is_some() {
                            a = boolean::path_to_polys(&path, shape.fill_rule);
                        }
                        if let Some(st) = shape.stroke.as_ref().filter(|s| s.width > 0.0) {
                            let sa = crate::strokes::stroke_area(&path, st, shape.fill_rule);
                            a = if a.is_empty() { sa } else { boolean::op(&a, &sa, BoolOp::Union) };
                        }
                        a
                    };
                    if let Some(clip) = &c.clip {
                        area = boolean::op(&area, clip, BoolOp::Intersect);
                    }
                    tessellate_fill_raw(&geom::polys_to_bez(&area), tol, FillRule::EvenOdd)
                }
            };
            let pad = effect_reach(shape) + inner_reach(shape);
            let rect = b.inflate(pad, pad);
            let scale = zoom.min(SHADOW_MAX_PX / rect.width().max(rect.height()).max(1e-6));
            let (w, h) = (((rect.width() * scale).ceil() as usize).max(1), ((rect.height() * scale).ceil() as usize).max(1));
            let mut cover = vec![0.0f32; w * h];
            raster_triangles(&mut cover, w, h, rect, scale, &verts, &indices);
            cover.iter_mut().for_each(|v| *v = v.clamp(0.0, 1.0));
            let k = inner_shadow_mask(&cover, w, h, scale, sh);
            let img = egui::ColorImage::from_rgba_premultiplied([w, h], &mtzd_pixels::raster::mask_to_rgba8(&k));
            let tex = load_texture(ctx, format!("inner-{}", shape.id), img, egui::TextureOptions::LINEAR);
            self.inner.insert(shape.id, InnerTex { rev: shape.rev, bucket, rect, tex, verts, indices });
        }
        self.inner.get(&shape.id)
    }

    fn paint_inner_shadow(&mut self, painter: &egui::Painter, shape: &Shape, view: &View, bucket: i32, alpha: f32, fonts: &mut FontManager) {
        let Some(sh) = shape.inner_shadow.clone() else { return };
        let ctx = painter.ctx().clone();
        let Some(t) = self.inner_texture(&ctx, shape, bucket, fonts) else { return };
        // Alpha already carries the shadow colour's alpha.
        let color = sh.color.with_alpha(1.0).to_color32(shape.opacity).gamma_multiply(alpha);
        let mut mesh = Mesh::with_texture(t.tex.id());
        let (r, z, o) = (t.rect, view.zoom, view.origin);
        mesh.vertices = t
            .verts
            .iter()
            .map(|v| Vertex {
                pos: Pos2::new(v[0] * z + o.x, v[1] * z + o.y),
                uv: Pos2::new(((v[0] as f64 - r.x0) / r.width()) as f32, ((v[1] as f64 - r.y0) / r.height()) as f32),
                color,
            })
            .collect();
        mesh.indices = t.indices.clone();
        if !mesh.indices.is_empty() {
            painter.add(mesh);
        }
    }

    pub fn prune(&mut self, doc: &Document) {
        let key = (doc.revision(), doc.shapes().len(), doc.images.len());
        if self.pruned == Some(key) {
            return;
        }
        self.pruned = Some(key);
        let ids: std::collections::HashSet<u64> = doc.all_ids().into_iter().collect();
        self.map.retain(|k, _| ids.contains(k));
        self.shadows.retain(|k, _| doc.get(*k).map(|s| s.shadow.is_some()).unwrap_or(false));
        self.blurs.retain(|k, _| doc.get(*k).map(|s| s.blur > 0.0).unwrap_or(false));
        self.inner.retain(|k, _| doc.get(*k).map(|s| s.inner_shadow.is_some()).unwrap_or(false));
        self.svg_tex.retain(|k, _| doc.get(k.0).is_some_and(svg_paint::needs_svg));
        let ramps: std::collections::HashSet<u64> = ids
            .iter()
            .filter_map(|id| doc.get(*id))
            .flat_map(|s| {
                let fills: Vec<u64> = s
                    .fill
                    .iter()
                    .chain(s.fills.iter())
                    .filter_map(|p| match p {
                        Paint::Gradient(g) => Some(g.ramp_key()),
                        _ => None,
                    })
                    .collect();
                fills.into_iter().chain(s.ring_gradients().map(|g| g.ramp_key()))
            })
            .collect();
        self.textures.retain(|k, _| match k {
            TexKey::Image(img, _) => doc.images.contains_key(img),
            TexKey::Gradient(r, _) => ramps.contains(r),
        });
    }

    /// Draw all visible shapes.
    pub fn paint_document(
        &mut self,
        painter: &egui::Painter,
        doc: &Document,
        fonts: &mut FontManager,
        view: &View,
        hidden: Option<u64>,
    ) {
        let bucket = zoom_bucket(view.zoom);
        let clipping = doc.artboards.iter().any(|a| a.clip);
        for shape in doc.shapes() {
            // Artwork of a clipping artboard is cut at its edges.
            let clip = if clipping { doc.home_of(shape, self.update(shape, fonts).bounds).and_then(|a| doc.artboard(a)).filter(|a| a.clip) } else { None };
            match clip {
                Some(a) => {
                    let p = painter.with_clip_rect(view.rect_to_screen(a.rect()).intersect(painter.clip_rect()));
                    self.paint_shape(&p, shape, doc, fonts, view, hidden, bucket, 1.0);
                }
                None => self.paint_shape(painter, shape, doc, fonts, view, hidden, bucket, 1.0),
            }
        }
    }

    /// Outline view: every visible shape as a hairline (booleans show their result).
    pub fn paint_outlines(&mut self, painter: &egui::Painter, doc: &Document, fonts: &mut FontManager, view: &View) {
        fn walk(cache: &mut GeoCache, painter: &egui::Painter, s: &Shape, fonts: &mut FontManager, view: &View) {
            if !s.visible {
                return;
            }
            if let ShapeKind::Group { children } = &s.kind {
                for c in children {
                    walk(cache, painter, c, fonts, view);
                }
                return;
            }
            let path = cache.update(s, fonts).doc_path.clone();
            outline(painter, &path, view, egui::Stroke::new(1.0, Color32::from_gray(0x22)));
        }
        for s in doc.shapes() {
            walk(self, painter, s, fonts, view);
        }
    }

    /// Small preview of a shape fitted into `rect` (Layers). Reuses the
    /// meshes of the canvas zoom level `canvas_zoom` so nothing is re-tessellated.
    pub fn paint_thumbnail(&mut self, painter: &egui::Painter, shape: &Shape, doc: &Document, fonts: &mut FontManager, rect: egui::Rect, canvas_zoom: f32) {
        let Some(b) = self.update(shape, fonts).bounds else { return };
        let pad = 2.0;
        let z = ((rect.width() - pad * 2.0) as f64 / b.width().max(1e-6)).min((rect.height() - pad * 2.0) as f64 / b.height().max(1e-6)) as f32;
        let c = b.center();
        let view = View { zoom: z, origin: egui::vec2(rect.center().x - c.x as f32 * z, rect.center().y - c.y as f32 * z) };
        let p = painter.with_clip_rect(rect);
        let mut s = shape.clone();
        s.visible = true;
        s.shadow = None;
        self.thumbnail = true;
        self.paint_shape(&p, &s, doc, fonts, &view, None, zoom_bucket(canvas_zoom), 1.0);
        self.thumbnail = false;
    }

    /// Paint one shape (groups recurse). `alpha` is the inherited group opacity.
    #[allow(clippy::too_many_arguments)]
    fn paint_shape(&mut self, painter: &egui::Painter, shape: &Shape, doc: &Document, fonts: &mut FontManager, view: &View, hidden: Option<u64>, bucket: i32, alpha: f32) {
        if !shape.visible || Some(shape.id) == hidden {
            return;
        }
        if svg_paint::needs_svg(shape) {
            self.paint_via_svg(painter, shape, doc, fonts, view, alpha);
            return;
        }
        if let ShapeKind::Group { children } = &shape.kind {
            if group_fx(shape) {
                self.paint_group_fx(painter, shape, doc, fonts, view, hidden, bucket, alpha);
                return;
            }
            for c in children {
                self.paint_shape(painter, c, doc, fonts, view, hidden, bucket, alpha * shape.opacity);
            }
            return;
        }
        let add = |mut m: Mesh| {
            // Degenerate geometry tessellates to vertices without triangles;
            // wgpu panics on such a mesh when it gets a draw call of its own.
            if m.indices.is_empty() {
                return;
            }
            if alpha < 1.0 {
                for v in &mut m.vertices {
                    v.color = v.color.gamma_multiply(alpha);
                }
            }
            painter.add(m);
        };
        let clip = painter.clip_rect();
        let ctx = painter.ctx().clone();
        {
            let bounds = self.update(shape, fonts).bounds;
            if let Some(b) = bounds {
                let pad = effect_reach(shape) + shadow_reach(shape) + blur_reach(shape);
                let sb = view.rect_to_screen(b.inflate(pad, pad));
                if !sb.intersects(clip) {
                    return;
                }
            }
            self.ensure_meshes(shape, doc, bucket);
            let tex = {
                let c = self.map.get(&shape.id).unwrap();
                c.fill.as_ref().and_then(|f| f.texture)
            };
            let tex_id = tex.and_then(|key| self.texture(&ctx, doc, key, shape));
            if shape.shadow.is_some() {
                self.paint_shadow(painter, shape, doc, view, bucket, alpha, fonts);
            }
            if shape.blur > 0.0 && shape.blur * view.zoom as f64 > 0.3 {
                if let Some(mesh) = self.blur_mesh(&ctx, shape, view, bucket, doc, fonts) {
                    add(mesh);
                }
                return;
            }
            let noise_tex = (shape.noise > 0.0).then(|| self.noise_texture(&ctx));
            let ring_keys: Vec<Option<TexKey>> = self.map.get(&shape.id).unwrap().ring_meshes.iter().map(|m| m.texture).collect();
            let ring_tex: Vec<Option<TextureId>> = ring_keys.into_iter().map(|k| k.and_then(|k| self.texture(&ctx, doc, k, shape))).collect();
            let extra_keys: Vec<Option<TexKey>> = self.map.get(&shape.id).unwrap().fill_extra.iter().map(|m| m.texture).collect();
            let extra_tex: Vec<Option<TextureId>> = extra_keys.into_iter().map(|k| k.and_then(|k| self.texture(&ctx, doc, k, shape))).collect();
            let c = self.map.get(&shape.id).unwrap();
            let under = c.rings_under();
            for (r, t) in c.ring_meshes.iter().zip(ring_tex.iter().copied()).take(under) {
                if r.texture.is_none() || t.is_some() {
                    add(to_mesh(r, view, t));
                }
            }
            if let Some(f) = &c.fill {
                if f.texture.is_none() || tex_id.is_some() {
                    add(to_mesh(f, view, tex_id));
                }
            }
            // More fills over the first, more strokes under the main one.
            for (m, t) in c.fill_extra.iter().zip(extra_tex) {
                if m.texture.is_none() || t.is_some() {
                    add(to_mesh(m, view, t));
                }
            }
            for m in &c.extra_meshes {
                add(to_mesh(m, view, None));
            }
            for m in &c.stroke_extra {
                add(to_mesh(m, view, None));
            }
            if let Some(s) = &c.stroke {
                add(to_mesh(s, view, None));
            }
            // Inside / centred outlines over the shape.
            for (r, t) in c.ring_meshes.iter().zip(ring_tex).skip(under) {
                if r.texture.is_none() || t.is_some() {
                    add(to_mesh(r, view, t));
                }
            }
            if shape.inner_shadow.is_some() {
                self.paint_inner_shadow(painter, shape, view, bucket, alpha, fonts);
            }
            let c = self.map.get(&shape.id).unwrap();
            if let Some(nt) = noise_tex {
                let a = (shape.noise.clamp(0.0, 1.0) * shape.opacity * 255.0) as u8;
                for m in [&c.fill, &c.stroke].into_iter().flatten().chain(c.extra_meshes.iter()) {
                    add(noise_mesh(m, view, nt, a));
                }
            }
                }
    }

    /// A group with effects: shadow under, rings, children, noise over (or
    /// everything blurred together).
    fn paint_group_fx(&mut self, painter: &egui::Painter, shape: &Shape, doc: &Document, fonts: &mut FontManager, view: &View, hidden: Option<u64>, bucket: i32, alpha: f32) {
        let ShapeKind::Group { children } = &shape.kind else { return };
        let add = |mut m: Mesh| {
            // Degenerate geometry tessellates to vertices without triangles;
            // wgpu panics on such a mesh when it gets a draw call of its own.
            if m.indices.is_empty() {
                return;
            }
            if alpha < 1.0 {
                for v in &mut m.vertices {
                    v.color = v.color.gamma_multiply(alpha);
                }
            }
            painter.add(m);
        };
        let ctx = painter.ctx().clone();
        if let Some(b) = self.update(shape, fonts).bounds {
            let pad = effect_reach(shape) + shadow_reach(shape) + blur_reach(shape);
            if !view.rect_to_screen(b.inflate(pad, pad)).intersects(painter.clip_rect()) {
                return;
            }
        }
        self.ensure_meshes(shape, doc, bucket);
        if shape.shadow.is_some() {
            self.paint_shadow(painter, shape, doc, view, bucket, alpha, fonts);
        }
        if shape.blur > 0.0 && shape.blur * view.zoom as f64 > 0.3 {
            if let Some(mesh) = self.blur_mesh(&ctx, shape, view, bucket, doc, fonts) {
                add(mesh);
            }
            return;
        }
        let ring_keys: Vec<Option<TexKey>> = self.map.get(&shape.id).map(|c| c.ring_meshes.iter().map(|m| m.texture).collect()).unwrap_or_default();
        let ring_tex: Vec<Option<TextureId>> = ring_keys.into_iter().map(|k| k.and_then(|k| self.texture(&ctx, doc, k, shape))).collect();
        let under = self.map.get(&shape.id).map(|c| c.rings_under()).unwrap_or(0);
        if let Some(c) = self.map.get(&shape.id) {
            for (r, t) in c.ring_meshes.iter().zip(ring_tex.iter().copied()).take(under) {
                if r.texture.is_none() || t.is_some() {
                    add(to_mesh(r, view, t));
                }
            }
        }
        for c in children {
            self.paint_shape(painter, c, doc, fonts, view, hidden, bucket, alpha * shape.opacity);
        }
        if let Some(c) = self.map.get(&shape.id) {
            for (r, t) in c.ring_meshes.iter().zip(ring_tex).skip(under) {
                if r.texture.is_none() || t.is_some() {
                    add(to_mesh(r, view, t));
                }
            }
        }
        if shape.inner_shadow.is_some() {
            self.paint_inner_shadow(painter, shape, view, bucket, alpha, fonts);
        }
        if shape.noise > 0.0 {
            let nt = self.noise_texture(&ctx);
            let a = (shape.noise.clamp(0.0, 1.0) * shape.opacity * 255.0) as u8;
            fn leaves(s: &Shape, out: &mut Vec<u64>) {
                if !s.visible {
                    return;
                }
                match &s.kind {
                    ShapeKind::Group { children } => children.iter().for_each(|c| leaves(c, out)),
                    _ => out.push(s.id),
                }
            }
            let mut ids = Vec::new();
            children.iter().for_each(|c| leaves(c, &mut ids));
            for id in ids {
                if let Some(c) = self.map.get(&id) {
                    for m in [&c.fill, &c.stroke].into_iter().flatten() {
                        add(noise_mesh(m, view, nt, a));
                    }
                }
            }
        }
    }

    fn noise_texture(&mut self, ctx: &egui::Context) -> TextureId {
        if let Some(t) = &self.noise {
            return t.id();
        }
        let n = NOISE_TILE;
        let mut seed = 0x9E37_79B9u32;
        let pixels = (0..n * n)
            .map(|_| {
                seed ^= seed << 13;
                seed ^= seed >> 17;
                seed ^= seed << 5;
                let v = (seed >> 24) as u8;
                // Grain is a light/dark mix around mid-grey, composited with alpha.
                let a = ((v as i32 - 128).unsigned_abs() * 2).min(255) as u8;
                if v >= 128 { Color32::from_rgba_premultiplied(a, a, a, a) } else { Color32::from_rgba_premultiplied(0, 0, 0, a) }
            })
            .collect();
        let img = egui::ColorImage { size: [n, n], source_size: egui::vec2(n as f32, n as f32), pixels };
        let opts = egui::TextureOptions { wrap_mode: egui::TextureWrapMode::Repeat, ..egui::TextureOptions::NEAREST };
        let t = load_texture(ctx, "noise", img, opts);
        let id = t.id();
        self.noise = Some(t);
        id
    }

    /// Colored raster of the shape (rings, fill, stroke), Gaussian blurred.
    fn blur_mesh(&mut self, ctx: &egui::Context, shape: &Shape, view: &View, bucket: i32, doc: &Document, fonts: &mut FontManager) -> Option<Mesh> {
        if let Some(t) = self.blurs.get(&shape.id) {
            if t.rev == shape.rev && t.bucket == bucket {
                return Some(t.mesh(view));
            }
        }
        let c = self.map.get(&shape.id)?;
        let b = c.bounds?;
        let sigma = shape.blur / 2.0;
        let pad = effect_reach(shape) + sigma * 3.0 + inner_reach(shape) + 1.0;
        let rect = b.inflate(pad, pad);
        let zoom = 2f64.powi(bucket);
        let scale = zoom.min(SHADOW_MAX_PX / rect.width().max(rect.height()).max(1e-6));
        let (w, h) = (((rect.width() * scale).ceil() as usize).max(1), ((rect.height() * scale).ceil() as usize).max(1));
        let owned;
        let (layers, rings): (Vec<Layer>, usize) = if matches!(shape.kind, ShapeKind::Group { .. }) {
            let n;
            (owned, _, n) = shape_layers(shape, &doc.images, fonts, (0.2 / zoom).clamp(1e-4, 5.0));
            (owned.iter().map(|(v, i, sh)| (v.as_slice(), i.as_slice(), sh.clone())).collect(), n)
        } else {
            (c.meshes().map(|m| (m.verts.as_slice(), m.indices.as_slice(), mesh_shade(m))).collect(), c.ring_meshes.len())
        };
        let mut planes = composite(&layers[..rings], rect, scale, w, h);
        let mut top = composite(&layers[rings..], rect, scale, w, h);
        if let Some(sh) = &shape.inner_shadow {
            apply_inner_shadow(&mut top, w, h, scale, sh, shape.opacity);
        }
        mtzd_pixels::raster::over(&mut planes, &top);
        let area = if shape.blur_keep_edges {
            mtzd_pixels::raster::blur_colour(&mut planes, w, h, sigma * scale, true);
            Some(match &c.fill {
                // Only fills: their own mesh.
                Some(f) if c.ring_meshes.is_empty() && c.stroke.is_none() && c.stroke_extra.is_empty() && c.extra_meshes.is_empty() => (f.verts.clone(), f.indices.clone()),
                _ => {
                    let mut area = group_area(shape, fonts);
                    if let Some(clip) = &c.clip {
                        area = crate::boolean::op(&area, clip, crate::boolean::BoolOp::Intersect);
                    }
                    tessellate_fill_raw(&geom::polys_to_bez(&area), (0.2 / zoom).clamp(1e-4, 5.0), FillRule::EvenOdd)
                }
            })
        } else {
            mtzd_pixels::raster::blur_planes(&mut planes, w, h, sigma * scale);
            None
        };
        let img = egui::ColorImage::from_rgba_premultiplied([w, h], &mtzd_pixels::raster::to_rgba8(&planes));
        let tex = load_texture(ctx, format!("blur-{}", shape.id), img, egui::TextureOptions::LINEAR);
        let t = BlurTex { rev: shape.rev, bucket, rect, tex, area };
        let mesh = t.mesh(view);
        self.blurs.insert(shape.id, t);
        Some(mesh)
    }
}

/// Fill mesh for one paint over the tessellated fill area.
fn paint_mesh(shape: &Shape, paint: &Paint, verts: Vec<[f32; 2]>, indices: Vec<u32>, lb: Rect, doc: &Document) -> Option<MeshData> {
    match paint {
        Paint::Solid(col) => Some(MeshData { uvs: Vec::new(), verts, indices, texture: None, color: col.to_color32(shape.opacity), shade: None }),
        Paint::Gradient(g) => {
            let gs = GradSampler::new(shape, lb, g, shape.opacity);
            let uvs = verts.iter().map(|v| gs.uv(Point::new(v[0] as f64, v[1] as f64))).collect();
            Some(MeshData {
                verts,
                uvs,
                indices,
                texture: Some(TexKey::Gradient(g.ramp_key(), g.kind)),
                color: Color32::from_white_alpha((shape.opacity * 255.0).round() as u8),
                shade: Some(Shade::Grad(Arc::new(gs))),
            })
        }
        Paint::Image(img) => {
            let asset = doc.images.get(&img.image)?;
            let inv = shape.transform.inverse();
            let (iw, ih) = (asset.width.max(1) as f64, asset.height.max(1) as f64);
            let tiled = img.mode == ImageMode::Tile;
            let shade = ImageFill::new(shape, img, asset, lb, shape.opacity).map(|f| Shade::Image(Arc::new(f)));
            let uvs = verts
                .iter()
                .map(|v| {
                    let lp = inv * Point::new(v[0] as f64, v[1] as f64);
                    let uv = image_uv(img.mode, img.scale as f64, lb, iw, ih, lp);
                    if tiled {
                        [uv.x as f32, uv.y as f32]
                    } else {
                        // Account for the 1px transparent padding.
                        [((uv.x * iw + 1.0) / (iw + 2.0)) as f32, ((uv.y * ih + 1.0) / (ih + 2.0)) as f32]
                    }
                })
                .collect();
            Some(MeshData { verts, uvs, indices, texture: Some(TexKey::Image(img.image, tiled)), color: Color32::from_white_alpha((img.opacity * shape.opacity * 255.0) as u8), shade })
        }
        // Drawn through the SVG renderer (see `needs_svg`).
    }
}

/// Mesh of a stroke's parts.
fn stroke_mesh(s: &document::Stroke, parts: &[crate::strokes::StrokePart], tol: f64, opacity: f32) -> Option<MeshData> {
    if s.width <= 0.0 || parts.is_empty() {
        return None;
    }
    let mut verts = Vec::new();
    let mut indices = Vec::new();
    // See-through strokes are filled as their outline: stroke triangles
    // overlap at bends and would show as darker seams.
    let see_through = s.color.a < 1.0 || opacity < 1.0;
    for part in parts.iter() {
        let (v, i) = match part {
            crate::strokes::StrokePart::Line(p) if see_through => tessellate_fill_raw(&crate::strokes::outline(p, s, s.width), tol, FillRule::NonZero),
            crate::strokes::StrokePart::Line(p) => tessellate_stroke_raw(p, tol, s),
            crate::strokes::StrokePart::Fill(p, rule) => tessellate_fill_raw(p, tol, *rule),
        };
        let base = verts.len() as u32;
        verts.extend(v);
        indices.extend(i.into_iter().map(|k| k + base));
    }
    Some(MeshData { verts, uvs: Vec::new(), indices, texture: None, color: s.color.to_color32(opacity), shade: None })
}

/// Colour ramp texture of a gradient (straight alpha).
fn ramp_image(g: &document::Gradient) -> egui::ColorImage {
    let px = |c: document::Rgba| Color32::from_rgba_unmultiplied((c.r * 255.0).round() as u8, (c.g * 255.0).round() as u8, (c.b * 255.0).round() as u8, (c.a * 255.0).round() as u8);
    if g.is_baked() {
        let img = bake_gradient(g, RAMP);
        let pixels = img.pixels().map(|p| Color32::from_rgba_unmultiplied(p[0], p[1], p[2], p[3])).collect();
        return egui::ColorImage { size: [RAMP, RAMP], source_size: egui::vec2(RAMP as f32, RAMP as f32), pixels };
    }
    match g.kind {
        document::GradientKind::Linear => {
            let pixels = (0..RAMP).map(|i| px(g.color_at(i as f32 / (RAMP - 1) as f32))).collect();
            egui::ColorImage { size: [RAMP, 1], source_size: egui::vec2(RAMP as f32, 1.0), pixels }
        }
        _ => {
            let ramp: Vec<Color32> = (0..=RAMP * 2).map(|i| px(g.color_at(i as f32 / RAMP as f32))).collect();
            let mut pixels = Vec::with_capacity(RAMP * RAMP);
            for y in 0..RAMP {
                for x in 0..RAMP {
                    let dx = (x as f32 + 0.5) / RAMP as f32 * 2.0 - 1.0;
                    let dy = (y as f32 + 0.5) / RAMP as f32 * 2.0 - 1.0;
                    let t = (dx * dx + dy * dy).sqrt();
                    pixels.push(ramp[((t * RAMP as f32) as usize).min(RAMP * 2)]);
                }
            }
            egui::ColorImage { size: [RAMP, RAMP], source_size: egui::vec2(RAMP as f32, RAMP as f32), pixels }
        }
    }
}

pub fn image_uv(mode: ImageMode, scale: f64, lb: Rect, iw: f64, ih: f64, lp: Point) -> Point {
    let (bw, bh) = (lb.width().max(1e-9), lb.height().max(1e-9));
    match mode {
        ImageMode::Stretch => Point::new((lp.x - lb.x0) / bw, (lp.y - lb.y0) / bh),
        ImageMode::Fill | ImageMode::Fit => {
            let s = if mode == ImageMode::Fill { (bw / iw).max(bh / ih) } else { (bw / iw).min(bh / ih) };
            let (dw, dh) = (iw * s, ih * s);
            let x0 = lb.x0 + (bw - dw) / 2.0;
            let y0 = lb.y0 + (bh - dh) / 2.0;
            Point::new((lp.x - x0) / dw, (lp.y - y0) / dh)
        }
        ImageMode::Tile => {
            let s = scale.max(0.01);
            Point::new((lp.x - lb.x0) / (iw * s), (lp.y - lb.y0) / (ih * s))
        }
    }
}

/// Placement rectangle (local coords) of an image fill, for exporters.
pub fn image_rect(mode: ImageMode, lb: Rect, iw: f64, ih: f64) -> Rect {
    let (bw, bh) = (lb.width(), lb.height());
    match mode {
        ImageMode::Stretch | ImageMode::Tile => lb,
        ImageMode::Fill | ImageMode::Fit => {
            let s = if mode == ImageMode::Fill { (bw / iw).max(bh / ih) } else { (bw / iw).min(bh / ih) };
            let (dw, dh) = (iw * s, ih * s);
            let x0 = lb.x0 + (bw - dw) / 2.0;
            let y0 = lb.y0 + (bh - dh) / 2.0;
            Rect::new(x0, y0, x0 + dw, y0 + dh)
        }
    }
}

/// Maps a shape's gradient units (its bounding box, 0..1) to document space.
pub fn unit_frame(shape: &Shape, fonts: &mut FontManager) -> Affine {
    let (path, _) = compute_outline(shape, fonts);
    let lb = shape_local_bounds(shape, &path);
    shape.transform * Affine::new([lb.width().max(1e-9), 0.0, 0.0, lb.height().max(1e-9), lb.x0, lb.y0])
}

/// After replacing `old`'s geometry with `new`'s, keep a gradient fill where
/// it was on the canvas (its units follow the bounding box otherwise).
pub fn keep_gradient(old: &Shape, new: &mut Shape, fonts: &mut FontManager) {
    if !matches!(new.fill, Some(Paint::Gradient(_))) {
        return;
    }
    let m = unit_frame(new, fonts).inverse() * unit_frame(old, fonts);
    if let Some(Paint::Gradient(g)) = &mut new.fill {
        for p in [&mut g.start, &mut g.end] {
            let q = m * Point::new(p[0], p[1]);
            *p = [q.x, q.y];
        }
    }
}

/// Local bounds helper for exporters.
pub fn shape_local_bounds(shape: &Shape, doc_path: &BezPath) -> Rect {
    if let Some((w, h)) = shape.kind.size() {
        return Rect::new(0.0, 0.0, w, h);
    }
    let local = shape.transform.inverse() * doc_path.clone();
    geom::path_bounds(&local).unwrap_or(Rect::new(0.0, 0.0, 1.0, 1.0))
}

fn to_mesh(m: &MeshData, view: &View, tex: Option<TextureId>) -> Mesh {
    let mut mesh = match tex {
        Some(t) => Mesh::with_texture(t),
        None => Mesh::default(),
    };
    mesh.vertices.reserve(m.verts.len());
    let z = view.zoom;
    let o = view.origin;
    for (i, v) in m.verts.iter().enumerate() {
        let uv = if tex.is_some() {
            let u = m.uvs[i];
            Pos2::new(u[0], u[1])
        } else {
            egui::epaint::WHITE_UV
        };
        mesh.vertices.push(Vertex { pos: Pos2::new(v[0] * z + o.x, v[1] * z + o.y), uv, color: m.color });
    }
    mesh.indices = m.indices.clone();
    mesh
}

/// Paint a raw mesh (e.g. a font preview) at a screen offset and scale.
pub fn paint_raw_mesh(painter: &egui::Painter, verts: &[[f32; 2]], indices: &[u32], offset: Pos2, scale: f32, color: Color32) {
    let mut mesh = Mesh::default();
    mesh.vertices.reserve(verts.len());
    for v in verts {
        mesh.vertices.push(Vertex {
            pos: Pos2::new(offset.x + v[0] * scale, offset.y + v[1] * scale),
            uv: egui::epaint::WHITE_UV,
            color,
        });
    }
    mesh.indices = indices.to_vec();
    if !mesh.indices.is_empty() {
        painter.add(mesh);
    }
}

/// Stroke a document-space path as a thin screen-space outline.
pub fn outline(painter: &egui::Painter, path: &BezPath, view: &View, stroke: egui::Stroke) {
    let screen = view.affine() * path.clone();
    let mut pts: Vec<Pos2> = Vec::new();
    let flush = |pts: &mut Vec<Pos2>, closed: bool| {
        if pts.len() > 1 {
            let shape = if closed {
                egui::Shape::closed_line(std::mem::take(pts), stroke)
            } else {
                egui::Shape::line(std::mem::take(pts), stroke)
            };
            painter.add(shape);
        }
        pts.clear();
    };
    kurbo::flatten(screen.iter(), 0.25, |el| match el {
        PathEl::MoveTo(p) => {
            flush(&mut pts, false);
            pts.push(Pos2::new(p.x as f32, p.y as f32));
        }
        PathEl::LineTo(p) => pts.push(Pos2::new(p.x as f32, p.y as f32)),
        PathEl::ClosePath => flush(&mut pts, true),
        _ => {}
    });
    flush(&mut pts, false);
}
