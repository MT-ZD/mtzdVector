//! SVG import (via usvg) and export.

use std::fmt::Write as _;
use std::sync::Arc;

use base64::Engine;
use kurbo::{Affine, BezPath, PathEl, Point};

use super::{Item, coeffs, num};
use crate::document::{
    Document, FillRule, ImageAsset, ImageFill, ImageMode, LineCap, LineJoin, Paint, Rgba, Shape, ShapeKind, Stroke,
};
use crate::fonts::FontManager;
use crate::{geom, render, strokes};

pub fn path_d(path: &BezPath) -> String {
    let mut s = String::new();
    for el in path.elements() {
        match *el {
            PathEl::MoveTo(p) => write!(s, "M{} {}", num(p.x), num(p.y)),
            PathEl::LineTo(p) => write!(s, "L{} {}", num(p.x), num(p.y)),
            PathEl::QuadTo(a, p) => write!(s, "Q{} {} {} {}", num(a.x), num(a.y), num(p.x), num(p.y)),
            PathEl::CurveTo(a, b, p) => write!(
                s,
                "C{} {} {} {} {} {}",
                num(a.x),
                num(a.y),
                num(b.x),
                num(b.y),
                num(p.x),
                num(p.y)
            ),
            PathEl::ClosePath => write!(s, "Z"),
        }
        .unwrap();
    }
    s
}

fn esc(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

/// Width/height attribute in the document unit (plain px stays unitless).
fn physical(doc: &Document, px: f64) -> String {
    match doc.unit {
        crate::units::Unit::Px => num(px),
        u => format!("{}{}", num(px * u.per_px(doc.dpi)), u.suffix()),
    }
}

/// Native stroke attributes (alignment and arrowheads handled by the caller).
fn stroke_attrs(s: &Stroke) -> String {
    let mut a = stroke_attrs_solid(s);
    if s.is_dashed() {
        let d: Vec<String> = s.dash_px().iter().map(|v| num(*v)).collect();
        write!(a, r#" stroke-dasharray="{}""#, d.join(" ")).unwrap();
        if s.dash_offset != 0.0 {
            write!(a, r#" stroke-dashoffset="{}""#, num(s.dash_offset * s.width)).unwrap();
        }
    }
    a
}

fn stroke_attrs_solid(s: &Stroke) -> String {
    let mut a = format!(r#" stroke="{}" stroke-width="{}""#, s.color.to_hex(), num(s.width));
    if s.join == LineJoin::Miter && (s.miter_limit - 4.0).abs() > 1e-9 {
        write!(a, r#" stroke-miterlimit="{}""#, num(s.miter_limit)).unwrap();
    }
    if s.color.a < 1.0 {
        write!(a, r#" stroke-opacity="{}""#, num(s.color.a as f64)).unwrap();
    }
    match s.join {
        LineJoin::Miter => {}
        LineJoin::Round => a.push_str(r#" stroke-linejoin="round""#),
        LineJoin::Bevel => a.push_str(r#" stroke-linejoin="bevel""#),
    }
    match s.cap {
        LineCap::Butt => {}
        LineCap::Round => a.push_str(r#" stroke-linecap="round""#),
        LineCap::Square => a.push_str(r#" stroke-linecap="square""#),
    }
    a
}

/// Stroke markup for a path: native attributes when SVG can express it,
/// otherwise separate elements built from the stroke geometry.
enum StrokeSvg {
    Attrs(String),
    Elements(String),
}

fn stroke_svg(s: &crate::document::Shape, path: &kurbo::BezPath, d: &str, indent: &str) -> StrokeSvg {
    let Some(st) = s.stroke.as_ref().filter(|st| st.width > 0.0) else { return StrokeSvg::Attrs(String::new()) };
    if strokes::is_plain(st, path) {
        return StrokeSvg::Attrs(stroke_attrs(st));
    }
    let _ = d;
    let mut out = String::new();
    let opacity = if st.color.a < 1.0 { format!(r#" fill-opacity="{}""#, num(st.color.a as f64)) } else { String::new() };
    for part in strokes::stroke_parts(path, st, s.fill_rule) {
        match part {
            strokes::StrokePart::Line(l) => {
                writeln!(out, r#"{indent}<path d="{}" fill="none"{}/>"#, path_d(&l), stroke_attrs_solid(st)).unwrap();
            }
            strokes::StrokePart::Fill(f, rule) => {
                let r = if rule == FillRule::EvenOdd { r#" fill-rule="evenodd""# } else { "" };
                writeln!(out, r#"{indent}<path d="{}" fill="{}"{opacity}{r}/>"#, path_d(&f), st.color.to_hex()).unwrap();
            }
        }
    }
    StrokeSvg::Elements(out)
}

/// `<filter>` for a drop shadow covering `bounds` (document space).
fn shadow_filter(id: &str, sh: &crate::document::Shadow, bounds: kurbo::Rect) -> String {
    let r = bounds.inflate(sh.sigma() * 3.0 + 2.0, sh.sigma() * 3.0 + 2.0);
    let r = r.union(r + kurbo::Vec2::new(sh.dx, sh.dy));
    format!(
        r#"    <filter id="{id}" filterUnits="userSpaceOnUse" x="{}" y="{}" width="{}" height="{}" color-interpolation-filters="sRGB"><feDropShadow dx="{}" dy="{}" stdDeviation="{}" flood-color="{}" flood-opacity="{}"/></filter>"#,
        num(r.x0),
        num(r.y0),
        num(r.width()),
        num(r.height()),
        num(sh.dx),
        num(sh.dy),
        num(sh.sigma()),
        sh.color.to_hex(),
        num(sh.color.a as f64)
    )
}

/// Drop and/or inner shadow as one `<filter id="shadow{i}">`: the drop
/// shadow under the graphic, the inner shadow over it (clipped to it).
fn shadows_filter(id: &str, drop: Option<&crate::document::Shadow>, inner: Option<&crate::document::Shadow>, bounds: kurbo::Rect) -> String {
    let (drop, inner) = match (drop, inner) {
        (Some(d), None) => return shadow_filter(id, d, bounds),
        (d, Some(n)) => (d, n),
        (None, None) => return String::new(),
    };
    let mut r = bounds.inflate(inner.reach() + 2.0, inner.reach() + 2.0);
    if let Some(d) = drop {
        let dr = bounds.inflate(d.sigma() * 3.0 + 2.0, d.sigma() * 3.0 + 2.0);
        r = r.union(dr).union(dr + kurbo::Vec2::new(d.dx, d.dy));
    }
    let mut f = format!(r#"    <filter id="{id}" {} color-interpolation-filters="sRGB">"#, region(r));
    let mut merge = String::new();
    if let Some(d) = drop {
        write!(
            f,
            r#"<feGaussianBlur in="SourceAlpha" stdDeviation="{}"/><feOffset dx="{}" dy="{}" result="dropOff"/><feFlood flood-color="{}" flood-opacity="{}"/><feComposite in2="dropOff" operator="in" result="drop"/>"#,
            num(d.sigma()),
            num(d.dx),
            num(d.dy),
            d.color.to_hex(),
            num(d.color.a as f64)
        )
        .unwrap();
        merge.push_str(r#"<feMergeNode in="drop"/>"#);
    }
    // Inner: the blurred, offset outside of the shape, kept inside it.
    write!(
        f,
        r#"<feComponentTransfer in="SourceAlpha" result="outside"><feFuncA type="table" tableValues="1 0"/></feComponentTransfer><feGaussianBlur in="outside" stdDeviation="{}"/><feOffset dx="{}" dy="{}" result="innerOff"/><feFlood flood-color="{}" flood-opacity="{}"/><feComposite in2="innerOff" operator="in"/><feComposite in2="SourceAlpha" operator="in" result="inner"/>"#,
        num(inner.sigma()),
        num(inner.dx),
        num(inner.dy),
        inner.color.to_hex(),
        num(inner.color.a as f64)
    )
    .unwrap();
    write!(f, r#"<feMerge>{merge}<feMergeNode in="SourceGraphic"/><feMergeNode in="inner"/></feMerge></filter>"#).unwrap();
    f
}

fn region(r: kurbo::Rect) -> String {
    format!(r#"filterUnits="userSpaceOnUse" x="{}" y="{}" width="{}" height="{}""#, num(r.x0), num(r.y0), num(r.width()), num(r.height()))
}

/// Wrap the markup written for `item` since `start` with its noise filter,
/// outline rings, clip mask and layer blur.
fn wrap_effects(i: usize, item: &Item, bounds: Option<kurbo::Rect>, start: usize, body: &mut String, defs: &mut String) {
    let s: &Shape = &item.shape;
    if s.noise <= 0.0 && s.blur <= 0.0 && item.clip.is_none() && item.rings.is_empty() {
        return;
    }
    let mut inner = body.split_off(start);
    let b = bounds.unwrap_or(kurbo::Rect::new(0.0, 0.0, 1.0, 1.0));
    if s.noise > 0.0 {
        writeln!(
            defs,
            r#"    <filter id="noise{i}" {} color-interpolation-filters="sRGB"><feTurbulence type="fractalNoise" baseFrequency="0.9" numOctaves="3" stitchTiles="stitch" result="t"/><feColorMatrix in="t" type="saturate" values="0" result="g"/><feComponentTransfer in="g" result="n"><feFuncA type="linear" slope="0" intercept="{}"/></feComponentTransfer><feComposite in="n" in2="SourceGraphic" operator="in" result="m"/><feBlend in="m" in2="SourceGraphic" mode="overlay"/></filter>"#,
            region(b),
            num(s.noise.clamp(0.0, 1.0) as f64)
        )
        .unwrap();
        inner = format!("  <g filter=\"url(#noise{i})\">\n{inner}  </g>\n");
    }
    let mut attrs = String::new();
    if let Some((cp, rule)) = &item.clip {
        let r = if *rule == FillRule::EvenOdd { r#" clip-rule="evenodd""# } else { "" };
        writeln!(defs, r#"    <clipPath id="mask{i}"><path d="{}"{r}/></clipPath>"#, path_d(cp)).unwrap();
        write!(attrs, r#" clip-path="url(#mask{i})""#).unwrap();
    }
    if s.blur > 0.0 {
        // Keeping the edges: the blurred colour made opaque, cut to the
        // original's alpha.
        let keep = if s.blur_keep_edges { r#"<feComponentTransfer><feFuncA type="linear" slope="0" intercept="1"/></feComponentTransfer><feComposite in2="SourceAlpha" operator="in"/>"# } else { "" };
        writeln!(defs, r#"    <filter id="blur{i}" {} color-interpolation-filters="sRGB"><feGaussianBlur stdDeviation="{}"/>{keep}</filter>"#, region(b), num(s.blur / 2.0)).unwrap();
        write!(attrs, r#" filter="url(#blur{i})""#).unwrap();
    }
    let mut out = format!("  <g{attrs}>\n");
    let op = if s.opacity < 1.0 { format!(r#" opacity="{}""#, num(s.opacity as f64)) } else { String::new() };
    let n_under = item.rings.list.len() - item.rings.over;
    let mut ring = |k: usize, out: &mut String| {
        let (p, paint) = &item.rings.list[k];
        let fill = match paint {
            Paint::Gradient(g) => {
                let id = format!("ring{i}_{k}");
                writeln!(defs, "{}", gradient_def(&id, g, s.transform, render::ring_bounds(s, p))).unwrap();
                format!(r#"url(#{id})""#)
            }
            other => {
                let c = other.solid().unwrap_or(crate::document::Rgba::BLACK);
                let a = if c.a < 1.0 { format!(r#" fill-opacity="{}""#, num(c.a as f64)) } else { String::new() };
                format!(r#"{}"{a}"#, c.to_hex())
            }
        };
        writeln!(out, r#"    <path d="{}" fill="{fill} fill-rule="evenodd"{op}/>"#, path_d(p)).unwrap();
    };
    for k in 0..n_under {
        ring(k, &mut out);
    }
    out.push_str(&inner);
    // Inside / centred outlines over the shape.
    for k in n_under..item.rings.list.len() {
        ring(k, &mut out);
    }
    out.push_str("  </g>\n");
    body.push_str(&out);
}

/// Wrap a group's members (written since `start`) with the group's
/// effects, and its drop shadow outermost.
fn close_group(i: usize, item: &Item, start: usize, body: &mut String, defs: &mut String) {
    let s: &Shape = &item.shape;
    let bounds = crate::geom::path_bounds(&item.path).map(|b| {
        let r = render::effect_reach(s) + render::blur_reach(s) + 2.0;
        b.inflate(r, r)
    });
    // Inner shadow over the members (not the rings), drop shadow outermost.
    let id = layer_id(&s.name);
    let wrap = |filter: String, fid: String, named: bool, body: &mut String, defs: &mut String| {
        writeln!(defs, "{filter}").unwrap();
        let inner = body.split_off(start);
        let name = if named && !id.is_empty() { format!(r#" id="{id}""#) } else { String::new() };
        writeln!(body, r#"  <g{name} filter="url(#{fid})">"#).unwrap();
        body.push_str(&inner);
        body.push_str("  </g>\n");
    };
    if let (Some(sh), Some(b)) = (&s.inner_shadow, bounds) {
        wrap(shadows_filter(&format!("inner{i}"), None, Some(sh), b), format!("inner{i}"), false, body, defs);
    }
    wrap_effects(i, item, bounds, start, body, defs);
    if let (Some(sh), Some(b)) = (&s.shadow, bounds) {
        wrap(shadow_filter(&format!("shadow{i}"), sh, b), format!("shadow{i}"), true, body, defs);
    }
}

/// Real text: a `<text>` with one `<tspan>` per glyph run, positioned as
/// laid out (per character where glyphs map one-to-one), plus underline
/// and strike bars. Local coordinates; the caller wraps it in the shape's
/// transform.
fn text_svg(t: &crate::text::TextLayout, fill_attr: &str, base: Option<Rgba>, indent: &str) -> String {
    let mut out = String::new();
    writeln!(out, r#"{indent}<text xml:space="preserve"{fill_attr}>"#).unwrap();
    for run in &t.runs {
        let face = t.faces.get(run.face);
        let st = &run.style;
        let mut fam = Vec::new();
        if let Some(f) = face {
            fam.push(f.family.clone());
        }
        if !fam.contains(&st.family) {
            fam.push(st.family.clone());
        }
        let family = fam.iter().map(|f| format!("'{}'", esc(&f.replace('\'', "")))).collect::<Vec<_>>().join(", ");
        let mut attrs = format!(r#" font-family="{family}" font-size="{}""#, num(st.size));
        if st.weight != 400 {
            write!(attrs, r#" font-weight="{}""#, st.weight).unwrap();
        }
        if st.italic {
            attrs.push_str(r#" font-style="italic""#);
        }
        if let Some(c) = st.fill.filter(|c| Some(*c) != base) {
            write!(attrs, r#" fill="{}""#, c.to_hex()).unwrap();
            if c.a < 1.0 {
                write!(attrs, r#" fill-opacity="{}""#, num(c.a as f64)).unwrap();
            }
        }
        let mut css = Vec::new();
        if !st.features.is_empty() {
            css.push(format!("font-feature-settings:{}", st.features.iter().map(|f| format!("'{}' {}", f.tag, f.value)).collect::<Vec<_>>().join(",")));
        }
        if !st.variations.is_empty() {
            css.push(format!("font-variation-settings:{}", st.variations.iter().map(|v| format!("'{}' {}", v.tag, num(v.value as f64))).collect::<Vec<_>>().join(",")));
        }
        if !css.is_empty() {
            write!(attrs, r#" style="{}""#, esc(&css.join(";"))).unwrap();
        }
        let chars = run.text.chars().count();
        let simple = !run.rtl && chars == run.glyphs.len() && run.glyphs.iter().all(|g| g.text.chars().count() == 1);
        let y = run.glyphs.first().map(|g| g.y).unwrap_or(run.origin.y);
        if simple {
            let xs: Vec<String> = run.glyphs.iter().map(|g| num(g.x)).collect();
            writeln!(out, r#"{indent}  <tspan x="{}" y="{}"{attrs}>{}</tspan>"#, xs.join(" "), num(y), esc(&run.text)).unwrap();
        } else {
            writeln!(out, r#"{indent}  <tspan x="{}" y="{}" textLength="{}"{attrs}>{}</tspan>"#, num(run.origin.x), num(y), num(run.width.max(0.0)), esc(&run.text)).unwrap();
        }
    }
    writeln!(out, "{indent}</text>").unwrap();
    // Decorations, grouped by colour.
    let mut by_color: Vec<(Option<Rgba>, kurbo::BezPath)> = Vec::new();
    for (r, c) in &t.decorations {
        let c = c.filter(|c| Some(*c) != base);
        let i = match by_color.iter().position(|(k, _)| *k == c) {
            Some(i) => i,
            None => {
                by_color.push((c, kurbo::BezPath::new()));
                by_color.len() - 1
            }
        };
        by_color[i].1.extend(kurbo::Shape::to_path(r, 0.1).elements().iter().copied());
    }
    for (c, p) in by_color {
        let fill = match c {
            Some(c) => format!(r#" fill="{}""#, c.to_hex()),
            None => String::new(),
        };
        writeln!(out, r#"{indent}<path d="{}"{fill}/>"#, path_d(&p)).unwrap();
    }
    out
}

/// SVG export settings.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct SvgOptions {
    /// Text as `<text>` (else outlines).
    pub real_text: bool,
    /// Decimal places of coordinates.
    pub precision: usize,
    /// Layer names as element ids (made unique).
    pub ids: bool,
    /// No indentation or line breaks.
    pub minify: bool,
    /// No width/height: scales to its container (viewBox only).
    pub responsive: bool,
}

impl Default for SvgOptions {
    fn default() -> Self {
        SvgOptions { real_text: true, precision: 3, ids: true, minify: false, responsive: false }
    }
}

thread_local! {
    /// Pixels per document unit when the SVG is about to be rasterized
    /// (resvg): embedded images are then reduced to about the size they
    /// appear at. resvg samples a large image shrunk many times over
    /// without averaging, so it comes out jagged and shimmers in video.
    static RASTER_SCALE: std::cell::Cell<Option<f64>> = const { std::cell::Cell::new(None) };
    /// For the live canvas: images are cut to what shows on the page (and
    /// this far around it) and sampled bilinearly (resvg's default, bicubic,
    /// takes several times as long).
    static LIVE: std::cell::Cell<Option<f64>> = const { std::cell::Cell::new(None) };
}

/// Export for rasterizing at `scale` pixels per document unit (see `RASTER_SCALE`).
pub fn for_raster<R>(scale: f64, f: impl FnOnce() -> R) -> R {
    let prev = RASTER_SCALE.with(|c| c.replace(Some(scale)));
    let r = f();
    RASTER_SCALE.with(|c| c.set(prev));
    r
}

/// [`for_raster`] for drawing on the canvas, where speed matters more.
/// `reach`: how far effects can carry pixels from outside the page onto it.
pub fn for_canvas<R>(scale: f64, reach: f64, f: impl FnOnce() -> R) -> R {
    let prev = LIVE.with(|c| c.replace(Some(reach)));
    let r = for_raster(scale, f);
    LIVE.with(|c| c.set(prev));
    r
}

/// (pixels, size, encoded length, crop, target size).
type HrefKey = (usize, [u32; 2], usize, [u32; 4], [u32; 2]);
/// Embedded images made for rasterizing: data URIs.
static REDUCED: std::sync::Mutex<Option<std::collections::HashMap<HrefKey, std::sync::Arc<String>>>> = std::sync::Mutex::new(None);
/// The most text `REDUCED` holds.
const REDUCED_MAX: usize = 192 << 20;

/// `data:` URI for the part `crop` (x, y, w, h in pixels; all of it: None)
/// of `asset`, the whole drawn `drawn_w` × `drawn_h` document units:
/// the original, or (when rasterizing) a copy reduced to about the pixels
/// it covers. Sizes step by sixteenths of an octave, so a zoom animation reuses a
/// few copies, and stay at least as large as needed.
fn image_href(asset: &crate::document::ImageAsset, drawn_w: f64, drawn_h: f64, crop: Option<[u32; 4]>) -> std::sync::Arc<String> {
    let uri = |mime: &str, data: &[u8]| std::sync::Arc::new(format!("data:{mime};base64,{}", base64::engine::general_purpose::STANDARD.encode(data)));
    let full = || {
        let (mime, data) = asset.web_bytes();
        uri(mime, &data)
    };
    let Some(scale) = RASTER_SCALE.with(|c| c.get()) else { return full() };
    let need = (drawn_w * scale).abs().max((drawn_h * scale).abs() * asset.width as f64 / asset.height.max(1) as f64).max(1.0);
    let f = asset.width as f64 / need;
    let k = if f.is_finite() && f >= 1.5 { 2f64.powf((f.log2() * 16.0).floor() / 16.0) } else { 1.0 };
    let [x, y, w, h] = crop.unwrap_or([0, 0, asset.width, asset.height]);
    let (tw, th) = (((w as f64 / k).round() as u32).max(1), ((h as f64 / k).round() as u32).max(1));
    let key = (asset.rgba.as_ref().map_or(0, |a| std::sync::Arc::as_ptr(a) as usize), [asset.width, asset.height], asset.encoded.len(), [x, y, w, h], [tw, th]);
    if key.0 != 0
        && let Some(h) = REDUCED.lock().unwrap().as_ref().and_then(|m| m.get(&key))
    {
        return h.clone();
    }
    let href = match &asset.rgba {
        Some(px) if k > 1.0 || crop.is_some() => {
            let part = match crop {
                Some(_) => std::borrow::Cow::Owned(mtzd_pixels::crop(px, asset.width, [x, y, w, h])),
                None => std::borrow::Cow::Borrowed(&px[..]),
            };
            let small = if k > 1.0 { mtzd_pixels::reduce(&part, w, h, tw, th).into() } else { part };
            match mtzd_pixels::png(&small, tw, th, true) {
                Some(png) => uri("image/png", &png),
                None => full(),
            }
        }
        _ => full(),
    };
    if key.0 != 0 {
        let mut g = REDUCED.lock().unwrap();
        let m = g.get_or_insert_with(Default::default);
        if m.len() >= 32 || m.values().map(|v| v.len()).sum::<usize>() + href.len() > REDUCED_MAX {
            m.clear();
        }
        m.insert(key, href.clone());
    }
    href
}

/// The pixels (x, y, w, h) of an `iw` × `ih` image filling `r` (in the
/// space of `t`) that can show on the canvas; None: (nearly) all of them,
/// or not drawing for the canvas.
fn visible_pixels(doc: &Document, t: Affine, r: kurbo::Rect, iw: f64, ih: f64) -> Option<[u32; 4]> {
    let reach = LIVE.with(|c| c.get())?;
    let page = doc.primary().rect().inflate(reach, reach);
    if t.determinant().abs() < 1e-12 || r.width() <= 0.0 || r.height() <= 0.0 {
        return None;
    }
    let v = t.inverse().transform_rect_bbox(page);
    let (kx, ky) = (iw / r.width(), ih / r.height());
    let px = kurbo::Rect::new((v.x0 - r.x0) * kx, (v.y0 - r.y0) * ky, (v.x1 - r.x0) * kx, (v.y1 - r.y0) * ky);
    // Coarse steps, so nearby views share a crop, and room for sampling.
    let step = (px.width().max(px.height()) / 8.0).max(16.0);
    let cut = |a: f64, b: f64, n: f64| (((a / step).floor() - 1.0) * step, ((b / step).ceil() + 1.0) * step, n);
    let range = |(a, b, n): (f64, f64, f64)| (a.clamp(0.0, n).floor(), b.clamp(0.0, n).ceil());
    let ((x0, x1), (y0, y1)) = (range(cut(px.x0, px.x1, iw)), range(cut(px.y0, px.y1, ih)));
    let (w, h) = (x1 - x0, y1 - y0);
    if w * h > 0.7 * iw * ih {
        return None;
    }
    // Out of sight entirely: a token pixel.
    let (x0, y0) = (x0.min(iw - 1.0), y0.min(ih - 1.0));
    Some([x0 as u32, y0 as u32, w.max(1.0) as u32, h.max(1.0) as u32])
}

thread_local! {
    /// Layer ids of the export in progress: on, and those used so far.
    static IDS: std::cell::RefCell<(bool, std::collections::HashSet<String>)> = std::cell::RefCell::new((true, Default::default()));
}

/// A unique, valid id from a layer name ("" when ids are off).
fn layer_id(name: &str) -> String {
    IDS.with(|c| {
        let mut c = c.borrow_mut();
        if !c.0 {
            return String::new();
        }
        let mut base: String = name.chars().map(|ch| if ch.is_alphanumeric() || ch == '-' || ch == '_' || ch == '.' { ch } else { '_' }).collect();
        if base.is_empty() || !base.starts_with(|ch: char| ch.is_alphabetic() || ch == '_') {
            base.insert(0, '_');
        }
        let mut id = base.clone();
        let mut n = 2;
        while c.1.contains(&id) {
            id = format!("{base}-{n}");
            n += 1;
        }
        c.1.insert(id.clone());
        esc(&id)
    })
}

thread_local! {
    /// Wrap each top-level item's markup in `<g class="m{index}">`, for
    /// animated SVG to target.
    static TAG: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// `export_svg`, each export item `i` wrapped in `<g class="m{i}">`.
pub fn export_svg_tagged(doc: &Document, fonts: &mut FontManager, opts: &SvgOptions) -> String {
    TAG.with(|t| t.set(true));
    let out = export_svg(doc, fonts, opts);
    TAG.with(|t| t.set(false));
    out
}

/// SVG of the first artboard with `opts`.
pub fn export_svg(doc: &Document, fonts: &mut FontManager, opts: &SvgOptions) -> String {
    let prev = crate::io::PRECISION.with(|p| p.replace(opts.precision.clamp(0, 8)));
    IDS.with(|c| *c.borrow_mut() = (opts.ids, Default::default()));
    let mut out = export_with(doc, fonts, opts.real_text);
    crate::io::PRECISION.with(|p| p.set(prev));
    IDS.with(|c| *c.borrow_mut() = (true, Default::default()));
    if opts.responsive {
        if let (Some(a), Some(b)) = (out.find(" width=\""), out.find(" viewBox=")) {
            if a < b {
                out.replace_range(a..b, "");
            }
        }
    }
    if opts.minify {
        out = minify(&out);
    }
    out
}

/// Drop indentation and line breaks between tags (kept inside `<text>`,
/// where whitespace is content).
fn minify(svg: &str) -> String {
    let mut out = String::with_capacity(svg.len());
    let mut in_text = 0usize;
    for line in svg.lines() {
        let t = line.trim_start();
        if in_text > 0 {
            out.push_str(line);
            out.push('\n');
        } else {
            out.push_str(t);
        }
        in_text += t.matches("<text").count();
        in_text = in_text.saturating_sub(t.matches("</text>").count());
    }
    out.push('\n');
    out
}

/// SVG of the first artboard, text as outlines.
pub fn export(doc: &Document, fonts: &mut FontManager) -> String {
    export_with(doc, fonts, false)
}

/// SVG of the first artboard; `real_text` keeps text as `<text>`.
pub fn export_with(doc: &Document, fonts: &mut FontManager, real_text: bool) -> String {
    IDS.with(|c| c.borrow_mut().1.clear());
    let doc = &*doc.at_origin();
    let items = crate::io::prepare_with(doc, fonts, real_text);
    export_items(doc, &items)
}

/// `items` must come from `doc` with its first artboard at the origin.
pub fn export_items(doc: &Document, items: &[Item]) -> String {
    // Layer ids are unique per file (left over ids made every render slower).
    IDS.with(|c| c.borrow_mut().1.clear());
    let (dw, dh, bg) = (doc.primary().w, doc.primary().h, doc.primary().background);
    let mut out = String::new();
    let mut defs = String::new();
    let mut body = String::new();
    writeln!(
        out,
        r#"<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" width="{pw}" height="{ph}" viewBox="0 0 {w} {h}">"#,
        pw = physical(doc, dw),
        ph = physical(doc, dh),
        w = num(dw),
        h = num(dh)
    )
    .unwrap();
    if bg.a > 0.0 {
        writeln!(
            body,
            r#"  <rect width="{}" height="{}" fill="{}"{}/>"#,
            num(dw),
            num(dh),
            bg.to_hex(),
            if bg.a < 1.0 { format!(r#" fill-opacity="{}""#, num(bg.a as f64)) } else { String::new() }
        )
        .unwrap();
    }
    let (d, b) = items_markup(doc, items);
    defs.push_str(&d);
    body.push_str(&b);
    if !defs.is_empty() {
        writeln!(out, "  <defs>\n{defs}  </defs>").unwrap();
    }
    out.push_str(&body);
    out.push_str("</svg>\n");
    out
}

/// Prefix every id (and reference to one) in generated markup.
fn prefix_ids(s: &str, p: &str) -> String {
    s.replace("id=\"", &format!("id=\"{p}")).replace("url(#", &format!("url(#{p}")).replace("href=\"#", &format!("href=\"#{p}"))
}

/// Wrap the markup written for item `i` since `start` with its blend mode
/// and mask.
fn wrap_blend_mask(doc: &Document, i: usize, item: &Item, start: usize, body: &mut String, defs: &mut String) {
    let s: &Shape = &item.shape;
    if s.blend.is_normal() && item.mask.is_none() {
        return;
    }
    let mut attrs = String::new();
    if !s.blend.is_normal() {
        write!(attrs, r#" style="mix-blend-mode:{}""#, s.blend.css()).unwrap();
    }
    if let Some((mitems, mode, invert)) = &item.mask {
        let p = format!("mk{i}_");
        let (md, mb) = items_markup(doc, mitems);
        defs.push_str(&prefix_ids(&md, &p));
        let mb = prefix_ids(&mb, &p);
        // Generous region: the shape, its mask and effects.
        let mut r = crate::geom::path_bounds(&item.path).unwrap_or_default();
        for it in mitems {
            if let Some(b) = crate::geom::path_bounds(&it.path) {
                r = r.union(b);
            }
        }
        let reach = render::effect_reach(s) + render::shadow_reach(s) + s.blur * 1.5 + 4.0;
        let r = r.inflate(reach, reach);
        let reg = format!(r#"x="{}" y="{}" width="{}" height="{}""#, num(r.x0), num(r.y0), num(r.width()), num(r.height()));
        let ty = if *mode == crate::document::MaskMode::Alpha { r#" mask-type="alpha" style="mask-type:alpha""# } else { "" };
        let content = if *invert {
            let f = if *mode == crate::document::MaskMode::Alpha {
                r#"<feComponentTransfer><feFuncA type="table" tableValues="1 0"/></feComponentTransfer>"#
            } else {
                r#"<feColorMatrix type="matrix" values="-1 0 0 0 1 0 -1 0 0 1 0 0 -1 0 1 0 0 0 1 0"/>"#
            };
            writeln!(defs, r#"    <filter id="mkinv{i}" filterUnits="userSpaceOnUse" {reg} color-interpolation-filters="sRGB">{f}</filter>"#).unwrap();
            let bg = if *mode == crate::document::MaskMode::Alpha { String::new() } else { format!(r##"<rect {reg} fill="#000000"/>"##) };
            format!("<g filter=\"url(#mkinv{i})\">{bg}\n{mb}</g>")
        } else {
            mb
        };
        writeln!(defs, r#"    <mask id="mask_{i}" maskUnits="userSpaceOnUse" maskContentUnits="userSpaceOnUse" {reg}{ty}>{content}</mask>"#).unwrap();
        write!(attrs, r#" mask="url(#mask_{i})""#).unwrap();
    }
    let inner = body.split_off(start);
    body.push_str(&format!("  <g{attrs}>\n{inner}  </g>\n"));
}

/// Defs and body markup of export items.
fn items_markup(doc: &Document, items: &[Item]) -> (String, String) {
    // Only the top level is tagged (not mask contents).
    let tag = TAG.with(|t| t.replace(false));
    let (defs, body) = items_markup_inner(doc, items, tag);
    TAG.with(|t| t.set(tag));
    (defs, body)
}

fn tag_item(tag: bool, i: usize, start: usize, body: &mut String) {
    if tag {
        let inner = body.split_off(start);
        body.push_str(&format!("  <g class=\"m{i}\">\n{inner}  </g>\n"));
    }
}

fn items_markup_inner(doc: &Document, items: &[Item], tag: bool) -> (String, String) {
    let mut defs = String::new();
    let mut body = String::new();
    // Open effect groups: (item index, body offset where their members start).
    let mut open: Vec<(usize, usize)> = Vec::new();
    // Open plain groups (`<g id>`): their id and how many effect groups
    // were open when they were.
    let mut plain: Vec<(u64, usize)> = Vec::new();
    let close_plain = |plain: &mut Vec<(u64, usize)>, keep: usize, body: &mut String| {
        while plain.len() > keep {
            plain.pop();
            body.push_str("  </g>\n");
        }
    };
    for (i, item) in items.iter().enumerate() {
        while open.last().is_some_and(|&(g, _)| i > g + items[g].span) {
            // Plain groups inside it end with it.
            let keep = plain.iter().take_while(|p| p.1 < open.len()).count();
            close_plain(&mut plain, keep, &mut body);
            let (g, start) = open.pop().unwrap();
            close_group(g, &items[g], start, &mut body, &mut defs);
            wrap_blend_mask(doc, g, &items[g], start, &mut body, &mut defs);
        }
        // Follow the item's plain groups: close the ones it left, open the
        // ones it entered.
        let same = plain.iter().zip(item.groups.iter()).take_while(|(p, g)| p.0 == g.id).count();
        close_plain(&mut plain, same, &mut body);
        for g in &item.groups[same..] {
            let id = match layer_id(&g.name) {
                n if n.is_empty() => String::new(),
                n => format!(r#" id="{n}""#),
            };
            writeln!(body, "  <g{id}>").unwrap();
            plain.push((g.id, open.len()));
        }
        if item.span > 0 {
            open.push((i, body.len()));
            continue;
        }
        let s: &Shape = &item.shape;
        let d = path_d(&item.path);
        if d.is_empty() {
            continue;
        }
        let start = body.len();
        let fx_bounds = crate::geom::path_bounds(&item.path).map(|b| {
            let r = crate::render::effect_reach(s) + crate::render::blur_reach(s) + 2.0;
            b.inflate(r, r)
        });
        let rule = if s.fill_rule == FillRule::EvenOdd { r#" fill-rule="evenodd""# } else { "" };
        let opacity = if s.opacity < 1.0 { format!(r#" opacity="{}""#, num(s.opacity as f64)) } else { String::new() };
        let id = match layer_id(&s.name) {
            n if n.is_empty() => String::new(),
            n => format!(r#" id="{n}""#),
        };
        let filter = match (s.shadow.is_some() || s.inner_shadow.is_some(), crate::geom::path_bounds(&item.path)) {
            (true, Some(b)) => {
                let reach = s.stroke.as_ref().map(|st| st.reach()).unwrap_or(0.0);
                writeln!(defs, "{}", shadows_filter(&format!("shadow{i}"), s.shadow.as_ref(), s.inner_shadow.as_ref(), b.inflate(reach, reach))).unwrap();
                format!(r#" filter="url(#shadow{i})""#)
            }
            _ => String::new(),
        };
        match &s.fill {
            Some(Paint::Image(img)) if doc.images.contains_key(&img.image) => {
                let asset = &doc.images[&img.image];
                let lb = render::shape_local_bounds(s, &item.path);
                let (iw, ih) = (asset.width as f64, asset.height as f64);
                // How large the image ends up: its rect, then the transform.
                let [a, b, c, d2, _, _] = s.transform.as_coeffs();
                let (sx, sy) = ((a * a + b * b).sqrt(), (c * c + d2 * d2).sqrt());
                let drawn = if img.mode == ImageMode::Tile {
                    let sc = img.scale.max(0.01) as f64;
                    (iw * sc * sx, ih * sc * sy)
                } else {
                    let r = render::image_rect(img.mode, lb, iw, ih);
                    (r.width() * sx, r.height() * sy)
                };
                let tiled = img.mode == ImageMode::Tile;
                let crop = if tiled || asset.rgba.is_none() { None } else { visible_pixels(doc, s.transform, render::image_rect(img.mode, lb, iw, ih), iw, ih) };
                let href = image_href(asset, drawn.0, drawn.1, crop);
                let sampling = if LIVE.with(|c| c.get()).is_some() { r#" image-rendering="smooth""# } else { "" };
                body.push_str(&format!("  <g{id}{opacity}{filter}>\n"));
                if img.mode == ImageMode::Tile {
                    let sc = img.scale.max(0.01) as f64;
                    writeln!(
                        defs,
                        r#"    <pattern id="pat{i}" patternUnits="userSpaceOnUse" x="{}" y="{}" width="{}" height="{}" patternTransform="matrix({})"><image width="{}" height="{}" preserveAspectRatio="none" opacity="{}"{sampling} xlink:href="{href}"/></pattern>"#,
                        num(lb.x0),
                        num(lb.y0),
                        num(iw * sc),
                        num(ih * sc),
                        coeffs(s.transform),
                        num(iw * sc),
                        num(ih * sc),
                        num(img.opacity as f64)
                    )
                    .unwrap();
                    writeln!(body, r#"    <path d="{d}" fill="url(#pat{i})"{rule}/>"#).unwrap();
                } else {
                    let r = render::image_rect(img.mode, lb, iw, ih);
                    let r = crop.map_or(r, |c| {
                        let [x, y, w, h] = c.map(|v| v as f64);
                        let (kx, ky) = (r.width() / iw, r.height() / ih);
                        kurbo::Rect::new(r.x0 + x * kx, r.y0 + y * ky, r.x0 + (x + w) * kx, r.y0 + (y + h) * ky)
                    });
                    writeln!(defs, r#"    <clipPath id="clip{i}"><path d="{d}"{}/></clipPath>"#, rule.replace("fill-rule", "clip-rule")).unwrap();
                    writeln!(
                        body,
                        r#"    <g clip-path="url(#clip{i})"><image transform="matrix({})" x="{}" y="{}" width="{}" height="{}" preserveAspectRatio="none" opacity="{}"{sampling} xlink:href="{href}"/></g>"#,
                        coeffs(s.transform),
                        num(r.x0),
                        num(r.y0),
                        num(r.width()),
                        num(r.height()),
                        num(img.opacity as f64)
                    )
                    .unwrap();
                }
                match stroke_svg(s, &item.path, &d, "    ") {
                    StrokeSvg::Attrs(a) if !a.is_empty() => writeln!(body, r#"    <path d="{d}" fill="none"{a}/>"#).unwrap(),
                    StrokeSvg::Attrs(_) => {}
                    StrokeSvg::Elements(e) => body.push_str(&e),
                }
                body.push_str("  </g>\n");
            }
            fill => {
                let fill_attr = match fill {
                    Some(Paint::Gradient(g)) => {
                        let lb = render::shape_local_bounds(s, &item.path);
                        writeln!(defs, "{}", gradient_def(&format!("grad{i}"), g, s.transform, lb)).unwrap();
                        format!(r#" fill="url(#grad{i})""#)
                    }
                    _ => match fill.as_ref().and_then(|f| f.solid()) {
                    Some(c) => {
                        let mut a = format!(r#" fill="{}""#, c.to_hex());
                        if c.a < 1.0 {
                            write!(a, r#" fill-opacity="{}""#, num(c.a as f64)).unwrap();
                        }
                        a
                    }
                    None => r#" fill="none""#.to_string(),
                    },
                };
                if let Some(t) = &item.text {
                    // Real text in the shape's frame; the stroke (in document
                    // space) is drawn from the outlines over it.
                    writeln!(body, r#"  <g{id}{opacity}{filter}>"#).unwrap();
                    if fill.is_some() {
                        writeln!(body, r#"    <g transform="matrix({})">"#, coeffs(s.transform)).unwrap();
                        body.push_str(&text_svg(t, &fill_attr, fill.as_ref().and_then(|f| f.solid()), "      "));
                        body.push_str("    </g>\n");
                    }
                    match stroke_svg(s, &item.path, &d, "    ") {
                        StrokeSvg::Attrs(a) if !a.is_empty() => writeln!(body, r#"    <path d="{d}" fill="none"{a}/>"#).unwrap(),
                        StrokeSvg::Attrs(_) => {}
                        StrokeSvg::Elements(e) => body.push_str(&e),
                    }
                    body.push_str("  </g>\n");
                    wrap_effects(i, item, fx_bounds, start, &mut body, &mut defs);
                    wrap_blend_mask(doc, i, item, start, &mut body, &mut defs);
                    tag_item(tag, i, start, &mut body);
                    continue;
                }
                match stroke_svg(s, &item.path, &d, "    ") {
                    StrokeSvg::Attrs(stroke) => {
                        writeln!(body, r#"  <path{id} d="{d}"{fill_attr}{rule}{stroke}{opacity}{filter}/>"#).unwrap();
                    }
                    StrokeSvg::Elements(e) => {
                        writeln!(body, r#"  <g{id}{opacity}{filter}>"#).unwrap();
                        if fill.is_some() {
                            writeln!(body, r#"    <path d="{d}"{fill_attr}{rule}/>"#).unwrap();
                        }
                        body.push_str(&e);
                        body.push_str("  </g>\n");
                    }
                }
            }
        }
        wrap_effects(i, item, fx_bounds, start, &mut body, &mut defs);
        wrap_blend_mask(doc, i, item, start, &mut body, &mut defs);
        tag_item(tag, i, start, &mut body);
    }
    while let Some((g, start)) = open.pop() {
        let keep = plain.iter().take_while(|p| p.1 < open.len()).count();
        close_plain(&mut plain, keep, &mut body);
        close_group(g, &items[g], start, &mut body, &mut defs);
        wrap_blend_mask(doc, g, &items[g], start, &mut body, &mut defs);
    }
    close_plain(&mut plain, 0, &mut body);
    (defs, body)
}

// ---------------------------------------------------------------------------
// Import
// ---------------------------------------------------------------------------

fn color_of(paint: &usvg::Paint, opacity: f32) -> Rgba {
    let c = match paint {
        usvg::Paint::Color(c) => *c,
        usvg::Paint::LinearGradient(g) => g.stops().first().map(|s| s.color()).unwrap_or(usvg::Color::black()),
        usvg::Paint::RadialGradient(g) => g.stops().first().map(|s| s.color()).unwrap_or(usvg::Color::black()),
        usvg::Paint::Pattern(_) => usvg::Color::new_rgb(128, 128, 128),
    };
    Rgba { r: c.red as f32 / 255.0, g: c.green as f32 / 255.0, b: c.blue as f32 / 255.0, a: opacity }
}

/// An SVG gradient as our gradient in the path's bounding-box units
/// (`t`: the path's transform to document space, `path`: in document space).
fn gradient_of(paint: &usvg::Paint, opacity: f32, t: Affine, path: &BezPath) -> Option<Paint> {
    use crate::document::{Gradient, GradientKind, GradientStop};
    let b = geom::path_bounds(path)?;
    let unit = Affine::new([b.width().max(1e-9), 0.0, 0.0, b.height().max(1e-9), b.x0, b.y0]).inverse();
    let stops_of = |st: &[usvg::Stop]| -> Vec<GradientStop> {
        st.iter()
            .map(|s| {
                let c = s.color();
                GradientStop::new(s.offset().get(), Rgba { r: c.red as f32 / 255.0, g: c.green as f32 / 255.0, b: c.blue as f32 / 255.0, a: s.opacity().get() * opacity })
            })
            .collect()
    };
    let pt = |m: Affine, x: f32, y: f32| {
        let q = m * kurbo::Point::new(x as f64, y as f64);
        [q.x, q.y]
    };
    match paint {
        usvg::Paint::LinearGradient(g) => {
            let m = unit * t * affine_of(g.transform());
            Some(Paint::Gradient(Gradient { kind: GradientKind::Linear, stops: stops_of(g.stops()), start: pt(m, g.x1(), g.y1()), end: pt(m, g.x2(), g.y2()), mesh: None }))
        }
        usvg::Paint::RadialGradient(g) => {
            let m = unit * t * affine_of(g.transform());
            let r = g.r().get();
            Some(Paint::Gradient(Gradient { kind: GradientKind::Radial, stops: stops_of(g.stops()), start: pt(m, g.cx(), g.cy()), end: pt(m, g.cx() + r, g.cy()), mesh: None }))
        }
        _ => None,
    }
}

fn affine_of(t: usvg::Transform) -> Affine {
    Affine::new([t.sx as f64, t.ky as f64, t.kx as f64, t.sy as f64, t.tx as f64, t.ty as f64])
}

fn bez_of(p: &usvg::tiny_skia_path::Path) -> BezPath {
    use usvg::tiny_skia_path::PathSegment as S;
    let mut b = BezPath::new();
    let pt = |p: usvg::tiny_skia_path::Point| Point::new(p.x as f64, p.y as f64);
    for seg in p.segments() {
        match seg {
            S::MoveTo(a) => b.move_to(pt(a)),
            S::LineTo(a) => b.line_to(pt(a)),
            S::QuadTo(a, c) => b.quad_to(pt(a), pt(c)),
            S::CubicTo(a, c, d) => b.curve_to(pt(a), pt(c), pt(d)),
            S::Close => b.close_path(),
        }
    }
    b
}

/// A drop shadow declared through `feDropShadow` on a group.
fn group_shadow(g: &usvg::Group) -> Option<crate::document::Shadow> {
    for f in g.filters() {
        for p in f.primitives() {
            if let usvg::filter::Kind::DropShadow(ds) = p.kind() {
                let c = ds.color();
                let color = Rgba { r: c.red as f32 / 255.0, g: c.green as f32 / 255.0, b: c.blue as f32 / 255.0, a: ds.opacity().get() };
                return Some(crate::document::Shadow { color, dx: ds.dx() as f64, dy: ds.dy() as f64, blur: ds.std_dev_x().get() as f64 * 2.0 });
            }
        }
    }
    None
}

fn blend_of(b: usvg::BlendMode) -> crate::document::BlendMode {
    use crate::document::BlendMode as B;
    match b {
        usvg::BlendMode::Normal | usvg::BlendMode::PlusLighter => B::Normal,
        usvg::BlendMode::Multiply => B::Multiply,
        usvg::BlendMode::Screen => B::Screen,
        usvg::BlendMode::Overlay => B::Overlay,
        usvg::BlendMode::Darken => B::Darken,
        usvg::BlendMode::Lighten => B::Lighten,
        usvg::BlendMode::ColorDodge => B::ColorDodge,
        usvg::BlendMode::ColorBurn => B::ColorBurn,
        usvg::BlendMode::HardLight => B::HardLight,
        usvg::BlendMode::SoftLight => B::SoftLight,
        usvg::BlendMode::Difference => B::Difference,
        usvg::BlendMode::Exclusion => B::Exclusion,
        usvg::BlendMode::Hue => B::Hue,
        usvg::BlendMode::Saturation => B::Saturation,
        usvg::BlendMode::Color => B::Color,
        usvg::BlendMode::Luminosity => B::Luminosity,
    }
}

/// The rectangle a path draws (document space, axis-aligned), with its
/// corner radii (↖ ↗ ↘ ↙): straight edges along its bounds, joined by
/// quarter circles or not at all.
fn rect_of(path: &BezPath) -> Option<(kurbo::Rect, [f64; 4])> {
    let b = geom::path_bounds(path)?;
    let (w, h) = (b.width(), b.height());
    if w < 1e-6 || h < 1e-6 {
        return None;
    }
    let eps = 1e-3 * w.max(h);
    let near = |a: f64, b: f64| (a - b).abs() <= eps;
    let mut radii: [Option<f64>; 4] = [None; 4];
    let mut at: Option<Point> = None;
    let mut moves = 0;
    for el in path.elements() {
        match *el {
            PathEl::MoveTo(p) => {
                moves += 1;
                if moves > 1 {
                    return None;
                }
                at = Some(p);
            }
            PathEl::LineTo(e) => {
                let s = at?;
                let vertical = near(s.x, e.x) && (near(s.x, b.x0) || near(s.x, b.x1));
                let horizontal = near(s.y, e.y) && (near(s.y, b.y0) || near(s.y, b.y1));
                if !vertical && !horizontal {
                    return None;
                }
                at = Some(e);
            }
            PathEl::CurveTo(_, _, e) => {
                let s = at?;
                let r = (e.x - s.x).abs();
                if !near(r, (e.y - s.y).abs()) || r <= eps {
                    return None;
                }
                let m = s.midpoint(e);
                let c = b.center();
                let corner = match (m.x < c.x, m.y < c.y) {
                    (true, true) => 0,
                    (false, true) => 1,
                    (false, false) => 2,
                    (true, false) => 3,
                };
                if radii[corner].is_some_and(|q| !near(q, r)) {
                    return None;
                }
                radii[corner] = Some(r);
                at = Some(e);
            }
            PathEl::QuadTo(..) => return None,
            PathEl::ClosePath => {}
        }
    }
    // Closed (an open one would gain its missing side).
    let first = path.elements().first().and_then(|e| if let PathEl::MoveTo(p) = e { Some(*p) } else { None })?;
    let closed = matches!(path.elements().last(), Some(PathEl::ClosePath)) || at.is_some_and(|p| near(p.x, first.x) && near(p.y, first.y));
    if !closed {
        return None;
    }
    let radii = radii.map(|r| r.unwrap_or(0.0));
    if radii.iter().any(|r| *r > w.min(h) / 2.0 + eps) {
        return None;
    }
    // Same area as the rectangle it would become (nothing left over).
    let rect = Affine::translate((b.x0, b.y0)) * geom::local_path(&ShapeKind::Rect { w, h, radii });
    let a = crate::boolean::path_to_polys(path, FillRule::NonZero);
    let r = crate::boolean::path_to_polys(&rect, FillRule::NonZero);
    let diff = crate::boolean::area(&crate::boolean::op(&a, &r, crate::boolean::BoolOp::Exclude));
    (diff <= 2e-3 * w * h).then_some((b, radii))
}

/// A `<clipPath>` as one shape in document space (`at`: the clipped
/// group's transform).
fn clip_shape(cp: &usvg::ClipPath, at: Affine) -> Option<Shape> {
    let mut md = Document::default();
    walk(cp.root(), 1.0, &mut md);
    let mut parts = Vec::new();
    fn leaves(s: &Shape, out: &mut Vec<Shape>) {
        match &s.kind {
            ShapeKind::Group { children } => children.iter().for_each(|c| leaves(c, out)),
            _ => out.push(s.clone()),
        }
    }
    md.shapes().iter().for_each(|s| leaves(s, &mut parts));
    let at = at * affine_of(cp.transform());
    parts.iter_mut().for_each(|s| s.apply_transform(at));
    let mut shape = if parts.len() == 1 {
        parts.pop().unwrap()
    } else {
        let polys: Vec<crate::boolean::Polys> = parts.iter().map(|s| crate::boolean::path_to_polys(&doc_path(s), s.fill_rule)).collect();
        let refs: Vec<&crate::boolean::Polys> = polys.iter().collect();
        let union = crate::boolean::union_all(&refs);
        if union.is_empty() {
            return None;
        }
        let mut s = Shape::new(ShapeKind::Path(geom::polys_to_pathdata(&union)));
        s.fill_rule = FillRule::EvenOdd;
        s
    };
    // A clip path can be clipped itself.
    if let Some(inner) = cp.clip_path().and_then(|c| clip_shape(c, at)) {
        shape = intersect_shapes(&shape, &inner);
    }
    shape.name = "Clip".into();
    shape.stroke = None;
    shape.clip = None;
    Some(shape)
}

/// Document-space outline of a (non-text) shape.
fn doc_path(s: &Shape) -> BezPath {
    s.transform * geom::local_path(&s.kind)
}

fn intersect_shapes(a: &Shape, b: &Shape) -> Shape {
    let pa = crate::boolean::path_to_polys(&doc_path(a), a.fill_rule);
    let pb = crate::boolean::path_to_polys(&doc_path(b), b.fill_rule);
    let mut s = Shape::new(ShapeKind::Path(geom::polys_to_pathdata(&crate::boolean::op(&pa, &pb, crate::boolean::BoolOp::Intersect))));
    s.fill_rule = FillRule::EvenOdd;
    s.name = "Clip".into();
    s
}

/// Clip every shape inside `s` (groups don't paint) to `mask`; a shape
/// already clipped keeps only what's inside both.
fn clip_leaves(s: &mut Shape, mask: &Shape) {
    if let ShapeKind::Group { children } = &mut s.kind {
        children.iter_mut().for_each(|c| clip_leaves(c, mask));
        return;
    }
    s.clip = Some(Box::new(match s.clip.as_deref() {
        Some(old) => intersect_shapes(old, mask),
        None => mask.clone(),
    }));
}

fn walk(group: &usvg::Group, opacity: f32, doc: &mut Document) {
    for node in group.children() {
        match node {
            usvg::Node::Group(g) => {
                let before = doc.shapes().len();
                walk(g, opacity * g.opacity().get(), doc);
                if let Some(sh) = group_shadow(g) {
                    let ids: Vec<u64> = doc.shapes()[before..].iter().map(|s| s.id).collect();
                    for id in ids {
                        if let Some(s) = doc.get_mut(id) {
                            s.shadow = Some(sh.clone());
                        }
                    }
                }
                // Clip path (a Figma frame with "Clip content"): the content
                // goes into a group whose shapes are all clipped to it, as
                // Clip to Top Shape does.
                if let Some(cp) = g.clip_path()
                    && let Some(mask) = clip_shape(cp, affine_of(g.abs_transform()))
                {
                    let ids: Vec<u64> = doc.shapes()[before.min(doc.shapes().len())..].iter().map(|s| s.id).collect();
                    if ids.is_empty() {
                        continue;
                    }
                    let mut children: Vec<Shape> = ids.iter().filter_map(|id| doc.get(*id).cloned()).collect();
                    for id in &ids {
                        doc.remove(*id);
                    }
                    children.iter_mut().for_each(|c| clip_leaves(c, &mask));
                    let mut grp = Shape::new(ShapeKind::Group { children });
                    grp.fill = None;
                    grp.name = if g.id().is_empty() { "Clip group".into() } else { g.id().to_string() };
                    doc.add_shape(grp);
                }
                // Blend mode and mask: on the one shape, or a group of them.
                let blend = blend_of(g.blend_mode());
                let mask = g.mask().and_then(|m| {
                    let mut md = Document::default();
                    walk(m.root(), 1.0, &mut md);
                    let mut shapes: Vec<Shape> = md.shapes().iter().map(|s| Shape::clone(s)).collect();
                    let shape = match shapes.len() {
                        0 => return None,
                        1 => shapes.pop().unwrap(),
                        _ => Shape::new(ShapeKind::Group { children: shapes }),
                    };
                    let mode = if m.kind() == usvg::MaskType::Alpha { crate::document::MaskMode::Alpha } else { crate::document::MaskMode::Luminance };
                    Some(Box::new(crate::document::Mask { shape, mode, invert: false }))
                });
                if !blend.is_normal() || mask.is_some() {
                    let ids: Vec<u64> = doc.shapes()[before..].iter().map(|s| s.id).collect();
                    let target = if ids.len() == 1 {
                        ids[0]
                    } else if ids.is_empty() {
                        continue;
                    } else {
                        let children: Vec<Shape> = ids.iter().filter_map(|id| doc.get(*id).cloned()).collect();
                        for id in &ids {
                            doc.remove(*id);
                        }
                        doc.add_shape(Shape::new(ShapeKind::Group { children }))
                    };
                    if let Some(s) = doc.get_mut(target) {
                        s.blend = blend;
                        if mask.is_some() {
                            s.mask = mask;
                        }
                    }
                }
                // Authored groups (with an id) stay groups, named after it.
                if !g.id().is_empty() {
                    let ids: Vec<u64> = doc.shapes()[before.min(doc.shapes().len())..].iter().map(|s| s.id).collect();
                    match ids.len() {
                        0 => {}
                        1 => {
                            if let Some(s) = doc.get_mut(ids[0])
                                && (s.kind.children().is_some() || s.name.is_empty() || s.name == Shape::new(ShapeKind::Group { children: vec![] }).name || s.name == "Path")
                            {
                                s.name = g.id().to_string();
                            }
                        }
                        _ => {
                            let children: Vec<Shape> = ids.iter().filter_map(|id| doc.get(*id).cloned()).collect();
                            for id in &ids {
                                doc.remove(*id);
                            }
                            let mut grp = Shape::new(ShapeKind::Group { children });
                            grp.fill = None;
                            grp.name = g.id().to_string();
                            doc.add_shape(grp);
                        }
                    }
                }
            }
            usvg::Node::Path(p) => {
                if !p.is_visible() {
                    continue;
                }
                let t = affine_of(p.abs_transform());
                let path = t * bez_of(p.data());
                let mut shape = Shape::new(ShapeKind::Path(geom::bez_to_pathdata(&path)));
                // A rectangle (Figma's frames and rectangles) stays one, with
                // its corner radius editable.
                if let Some((b, radii)) = rect_of(&path) {
                    shape = Shape::new(ShapeKind::Rect { w: b.width(), h: b.height(), radii });
                    shape.transform = Affine::translate((b.x0, b.y0));
                }
                if !p.id().is_empty() {
                    shape.name = p.id().to_string();
                }
                shape.opacity = opacity;
                shape.fill = p.fill().map(|f| gradient_of(f.paint(), f.opacity().get(), t, &path).unwrap_or_else(|| Paint::Solid(color_of(f.paint(), f.opacity().get()))));
                if let Some(f) = p.fill() {
                    shape.fill_rule = match f.rule() {
                        usvg::FillRule::EvenOdd => FillRule::EvenOdd,
                        usvg::FillRule::NonZero => FillRule::NonZero,
                    };
                }
                let scale = t.determinant().abs().sqrt();
                shape.stroke = p.stroke().map(|s| {
                    let width = s.width().get() as f64 * scale;
                    let rel = |v: f32| v as f64 * scale / width.max(1e-6);
                    Stroke {
                    color: color_of(s.paint(), s.opacity().get()),
                    width,
                    miter_limit: s.miterlimit().get() as f64,
                    dash: s.dasharray().map(|d| d.iter().map(|v| rel(*v)).collect()).unwrap_or_default(),
                    dash_offset: rel(s.dashoffset()),
                    join: match s.linejoin() {
                        usvg::LineJoin::Round => LineJoin::Round,
                        usvg::LineJoin::Bevel => LineJoin::Bevel,
                        _ => LineJoin::Miter,
                    },
                    cap: match s.linecap() {
                        usvg::LineCap::Round => LineCap::Round,
                        usvg::LineCap::Square => LineCap::Square,
                        usvg::LineCap::Butt => LineCap::Butt,
                    },
                    ..Default::default()
                }});
                // Strokes are solid colours: a gradient stroke becomes its
                // outline, filled with the gradient, over the shape.
                let gradient_stroke = p.stroke().filter(|st| !matches!(st.paint(), usvg::Paint::Color(_))).and_then(|st| {
                    let stroke = shape.stroke.clone()?;
                    let area = crate::strokes::stroke_area(&path, &stroke, shape.fill_rule);
                    let outline = geom::polys_to_pathdata_smooth(&area);
                    let paint = gradient_of(st.paint(), st.opacity().get(), t, &geom::pathdata_to_bez(&outline))?;
                    let mut out = Shape::new(ShapeKind::Path(outline));
                    out.fill = Some(paint);
                    out.fill_rule = FillRule::EvenOdd;
                    out.opacity = opacity;
                    out.name = if p.id().is_empty() { "Stroke".into() } else { format!("{} (stroke)", p.id()) };
                    Some(out)
                });
                if let Some(mut out) = gradient_stroke {
                    shape.stroke = None;
                    if shape.fill.is_some() {
                        doc.add_shape(shape);
                    } else if !p.id().is_empty() {
                        out.name = p.id().to_string();
                    }
                    doc.add_shape(out);
                } else {
                    doc.add_shape(shape);
                }
            }
            usvg::Node::Image(img) => {
                if !img.is_visible() {
                    continue;
                }
                let data: Option<Arc<Vec<u8>>> = match img.kind() {
                    usvg::ImageKind::PNG(d) | usvg::ImageKind::JPEG(d) | usvg::ImageKind::GIF(d) | usvg::ImageKind::WEBP(d) => {
                        Some(d.clone())
                    }
                    usvg::ImageKind::SVG(tree) => {
                        walk(tree.root(), opacity, doc);
                        None
                    }
                };
                if let Some(d) = data {
                    if let Ok(asset) = ImageAsset::from_encoded(d.as_ref().clone()) {
                        let id = doc.add_image(asset);
                        let size = img.size();
                        let mut shape =
                            Shape::new(ShapeKind::Rect { w: size.width() as f64, h: size.height() as f64, radii: [0.0; 4] });
                        shape.name = "Image".into();
                        shape.transform = affine_of(img.abs_transform());
                        shape.opacity = opacity;
                        shape.fill =
                            Some(Paint::Image(ImageFill { image: id, mode: ImageMode::Stretch, scale: 1.0, opacity: 1.0 }));
                        doc.add_shape(shape);
                    }
                }
            }
            usvg::Node::Text(t) => match text_shape(t, opacity) {
                Some(s) => {
                    doc.add_shape(s);
                }
                None => {
                    // Outlines, grouped and named so they read as text.
                    let before = doc.shapes().len();
                    walk(t.flattened(), opacity, doc);
                    let ids: Vec<u64> = doc.shapes()[before..].iter().map(|s| s.id).collect();
                    let name = if t.id().is_empty() { "Outlined text".to_string() } else { format!("{} (outlined text)", t.id()) };
                    match ids.as_slice() {
                        [] => {}
                        [one] => {
                            if let Some(s) = doc.get_mut(*one) {
                                s.name = name;
                            }
                        }
                        _ => {
                            let children: Vec<Shape> = ids.iter().filter_map(|id| doc.get(*id).cloned()).collect();
                            for id in &ids {
                                doc.remove(*id);
                            }
                            let mut grp = Shape::new(ShapeKind::Group { children });
                            grp.fill = None;
                            grp.name = name;
                            doc.add_shape(grp);
                        }
                    }
                }
            },
        }
    }
}

/// `<text>` as an editable text shape when it is plain horizontal text in
/// one style, on one line or on lines of the same x and even spacing (else
/// None: outlines). Its origin is the first baseline at the anchor;
/// `place_texts` turns that into the top-left once fonts can lay it out.
fn text_shape(t: &usvg::Text, opacity: f32) -> Option<Shape> {
    use crate::document::{TextAlign, TextData};
    if t.dx().iter().chain(t.dy()).chain(t.rotate()).any(|v| *v != 0.0) || t.writing_mode() != usvg::WritingMode::LeftToRight {
        return None;
    }
    let chunks = t.chunks();
    let first = chunks.first()?;
    let span = first.spans().first()?;
    let style = |s: &usvg::TextSpan| {
        (s.font().clone(), s.font_size().get().to_bits(), s.letter_spacing().to_bits(), format!("{:?}", s.fill()), format!("{:?}", s.stroke()), s.is_visible())
    };
    let key = style(span);
    let mut content = String::new();
    let mut spacing = None;
    let (x0, y0) = (first.x().unwrap_or(0.0), first.y().unwrap_or(0.0));
    let mut last_y = y0;
    for (i, c) in chunks.iter().enumerate() {
        if !matches!(c.text_flow(), usvg::TextFlow::Linear) || c.anchor() != first.anchor() || c.spans().iter().any(|s| style(s) != key) {
            return None;
        }
        if i > 0 {
            let (x, y) = (c.x().unwrap_or(x0), c.y().unwrap_or(last_y));
            let dy = y - last_y;
            if (x - x0).abs() > 0.01 || dy <= 0.0 || spacing.is_some_and(|s: f32| (s - dy).abs() > 0.5) {
                return None;
            }
            spacing = Some(dy);
            last_y = y;
            content.push('\n');
        }
        content.push_str(c.text());
    }
    if !span.is_visible() || content.trim().is_empty() {
        return None;
    }
    let size = span.font_size().get() as f64;
    let families: Vec<String> = span.font().families().iter().map(|f| f.to_string()).collect();
    let family = match families.iter().find(|f| f.starts_with('"')) {
        Some(f) => f.trim_matches('"').to_string(),
        None => match families.first().map(String::as_str) {
            Some("serif") => "Noto Serif".into(),
            Some("monospace") => "Noto Sans Mono".into(),
            _ => TextData::default().family,
        },
    };
    let td = TextData {
        content,
        family,
        weight: span.font().weight(),
        italic: span.font().style() != usvg::FontStyle::Normal,
        size,
        line_height: spacing.map(|s| s as f64 / size).unwrap_or(1.2),
        letter_spacing: span.letter_spacing() as f64,
        align: match first.anchor() {
            usvg::TextAnchor::Middle => TextAlign::Center,
            usvg::TextAnchor::End => TextAlign::Right,
            usvg::TextAnchor::Start => TextAlign::Left,
        },
        underline: span.decoration().underline().is_some(),
        strike: span.decoration().line_through().is_some(),
        ..Default::default()
    };
    let at = affine_of(t.abs_transform());
    let mut s = Shape::new(ShapeKind::Text(td));
    s.transform = at * Affine::translate((x0 as f64, y0 as f64));
    if !t.id().is_empty() {
        s.name = t.id().to_string();
    }
    s.opacity = opacity;
    // Gradients in document coordinates for now (a unit box): `place_texts`
    // maps them onto the laid-out letters.
    let unit = kurbo::Shape::to_path(&kurbo::Rect::new(0.0, 0.0, 1.0, 1.0), 0.1);
    s.fill = span.fill().map(|f| gradient_of(f.paint(), f.opacity().get(), Affine::IDENTITY, &unit).unwrap_or_else(|| Paint::Solid(color_of(f.paint(), f.opacity().get()))));
    let scale = at.determinant().abs().sqrt();
    s.stroke = span.stroke().map(|st| Stroke {
        color: color_of(st.paint(), st.opacity().get()),
        width: st.width().get() as f64 * scale,
        join: match st.linejoin() {
            usvg::LineJoin::Round => LineJoin::Round,
            usvg::LineJoin::Bevel => LineJoin::Bevel,
            _ => LineJoin::Miter,
        },
        ..Default::default()
    });
    Some(s)
}

/// Move imported texts from their baseline anchor to their top-left.
fn place_texts(doc: &mut Document, fonts: &mut FontManager) {
    use crate::document::TextAlign;
    for id in doc.all_ids() {
        let Some(ShapeKind::Text(td)) = doc.get(id).map(|s| &s.kind) else { continue };
        let l = fonts.layout(td);
        let baseline = l.lines.first().map(|l| l.baseline).unwrap_or(td.size * 0.8);
        let w = l.lines.iter().map(|l| l.x1).fold(0.0, f64::max);
        let dx = match td.align {
            TextAlign::Center => -w / 2.0,
            TextAlign::Right => -w,
            _ => 0.0,
        };
        let glyphs = geom::path_bounds(&l.path);
        if let Some(s) = doc.get_mut(id) {
            s.transform *= Affine::translate((dx, -baseline));
            // Gradient ends: document → the letters' local box units.
            if let (Some(Paint::Gradient(g)), Some(b)) = (&mut s.fill, glyphs) {
                let m = Affine::new([b.width().max(1e-9), 0.0, 0.0, b.height().max(1e-9), b.x0, b.y0]).inverse() * s.transform.inverse();
                for p in [&mut g.start, &mut g.end] {
                    let q = m * Point::new(p[0], p[1]);
                    *p = [q.x, q.y];
                }
            }
        }
    }
}

pub fn import(data: &[u8], fonts: &mut FontManager) -> Result<Document, String> {
    let opt = usvg::Options { fontdb: Arc::new(fonts.db.clone()), ..Default::default() };
    let tree = usvg::Tree::from_data(data, &opt).map_err(|e| e.to_string())?;
    let mut doc = Document::default();
    doc.set_size(tree.size().width() as f64, tree.size().height() as f64);
    walk(tree.root(), 1.0, &mut doc);
    place_texts(&mut doc, fonts);
    Ok(doc)
}

/// Import SVG content into an existing document (paste / place).
pub fn import_into(data: &[u8], fonts: &mut FontManager, target: &mut Document) -> Result<Vec<u64>, String> {
    let src = import(data, fonts)?;
    let mut ids = Vec::new();
    let mut map = std::collections::HashMap::new();
    for (k, img) in src.images.iter() {
        map.insert(*k, target.add_image(img.clone()));
    }
    for s in src.shapes() {
        let mut s = crate::document::Shape::clone(s);
        s.id = 0;
        if let Some(Paint::Image(f)) = &mut s.fill {
            f.image = map.get(&f.image).copied().unwrap_or(f.image);
        }
        ids.push(target.add_shape(s));
    }
    Ok(ids)
}

/// `<linearGradient>` / `<radialGradient>` for a gradient in the shape's
/// bounding-box units: user-space coordinates via a gradientTransform that
/// maps the unit box onto the shape.
pub fn gradient_def(id: &str, g: &crate::document::Gradient, transform: kurbo::Affine, lb: kurbo::Rect) -> String {
    let m = transform * kurbo::Affine::new([lb.width().max(1e-9), 0.0, 0.0, lb.height().max(1e-9), lb.x0, lb.y0]);
    let mut stops = String::new();
    for st in &g.linear_stops() {
        let op = if st.color.a < 1.0 { format!(r#" stop-opacity="{}""#, num(st.color.a as f64)) } else { String::new() };
        write!(stops, r#"<stop offset="{}" stop-color="{}"{op}/>"#, num(st.offset as f64), st.color.to_hex()).unwrap();
    }
    let [sx, sy] = g.start;
    let [ex, ey] = g.end;
    match g.kind {
        crate::document::GradientKind::Conic | crate::document::GradientKind::Mesh => {
            // No SVG equivalent: the gradient as an image over the unit box.
            let img = render::bake_gradient(g, 256);
            let mut png = Vec::new();
            let _ = image::DynamicImage::ImageRgba8(img).write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png);
            let b64 = base64::engine::general_purpose::STANDARD.encode(&png);
            format!(
                r#"    <pattern id="{id}" patternUnits="userSpaceOnUse" patternTransform="matrix({})" width="1" height="1"><image width="1" height="1" preserveAspectRatio="none" xlink:href="data:image/png;base64,{b64}"/></pattern>"#,
                coeffs(m)
            )
        }
        crate::document::GradientKind::Linear => format!(
            r#"    <linearGradient id="{id}" gradientUnits="userSpaceOnUse" gradientTransform="matrix({})" x1="{}" y1="{}" x2="{}" y2="{}">{stops}</linearGradient>"#,
            coeffs(m),
            num(sx),
            num(sy),
            num(ex),
            num(ey)
        ),
        crate::document::GradientKind::Radial => format!(
            r#"    <radialGradient id="{id}" gradientUnits="userSpaceOnUse" gradientTransform="matrix({})" cx="{}" cy="{}" r="{}">{stops}</radialGradient>"#,
            coeffs(m),
            num(sx),
            num(sy),
            num(((ex - sx).powi(2) + (ey - sy).powi(2)).sqrt())
        ),
    }
}
