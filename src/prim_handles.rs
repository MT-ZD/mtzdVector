//! On-canvas parameter handles (orange dots, like Affinity's) for
//! primitives, stars and polygons: drag to change a star's points, inner
//! radius and corners, a cog's teeth, a spiral's turns… and a rectangle's
//! corner radius (a dot in each corner, like Figma's).

use egui::{Color32, Pos2, Stroke};
use kurbo::Point;

use crate::app::{App, Tool};
use crate::document::{Shape, ShapeKind};
use crate::prims;

pub const PRIM_HANDLE: Color32 = Color32::from_rgb(0xFF, 0x8A, 0x1F);
/// Screen distance that keeps inset handles off the box's edge handles.
const INSET_PX: f64 = 14.0;

fn has_handles(k: &ShapeKind) -> bool {
    matches!(k, ShapeKind::Prim { .. } | ShapeKind::Star { .. } | ShapeKind::Polygon { .. } | ShapeKind::Rect { .. })
}

/// A rectangle's corners (in `radii` order: ↖ ↗ ↘ ↙) and their inward
/// directions.
fn rect_corners(w: f64, h: f64) -> [(Point, (f64, f64)); 4] {
    [(Point::new(0.0, 0.0), (1.0, 1.0)), (Point::new(w, 0.0), (-1.0, 1.0)), (Point::new(w, h), (-1.0, -1.0)), (Point::new(0.0, h), (1.0, -1.0))]
}

/// How far in (along each axis) a corner's dot sits for radius `r`: at the
/// inset `m` for no rounding, moving in from there, and on the corner's
/// centre (r, r) once the radius is past 2·m.
fn corner_offset(r: f64, m: f64) -> f64 {
    if r >= 2.0 * m { r } else { m + r / 2.0 }
}

/// The radius for a dot dragged `off` in (the inverse of `corner_offset`).
fn corner_radius(off: f64, m: f64) -> f64 {
    if off >= 2.0 * m { off } else { (2.0 * (off - m)).max(0.0) }
}

/// Drag corner `i` of a rectangle to local point `q`: all corners follow,
/// or only that one (`only`). Returns the new radius.
pub fn drag_rect_corner(kind: &mut ShapeKind, i: usize, q: Point, m: f64, only: bool) -> Option<f64> {
    let ShapeKind::Rect { w, h, radii } = kind else { return None };
    let (c, (dx, dy)) = rect_corners(*w, *h)[i];
    let off = ((q.x - c.x) * dx + (q.y - c.y) * dy) / 2.0;
    let r = (corner_radius(off, m).round()).clamp(0.0, w.abs().min(h.abs()) / 2.0);
    if only {
        radii[i] = r;
    } else {
        *radii = [r; 4];
    }
    Some(r)
}

/// Local positions of a shape's parameter handles.
pub fn local_handles(kind: &ShapeKind, m: f64) -> Vec<Point> {
    match kind {
        ShapeKind::Prim { w, h, prim } => prims::handles(prim, *w, *h, m),
        ShapeKind::Star { w, h, points, inner, corner } => prims::radial_handles(*points, Some(*inner), *corner, *w, *h, m),
        ShapeKind::Polygon { w, h, sides, corner } => prims::radial_handles(*sides, None, *corner, *w, *h, m),
        // Too small for dots that keep clear of the resize handles: none.
        ShapeKind::Rect { w, h, radii } if w.abs().min(h.abs()) >= 5.0 * m => rect_corners(*w, *h)
            .iter()
            .zip(radii)
            .map(|((c, (dx, dy)), r)| {
                let off = corner_offset(r.clamp(0.0, w.abs().min(h.abs()) / 2.0), m);
                Point::new(c.x + dx * off, c.y + dy * off)
            })
            .collect(),
        _ => Vec::new(),
    }
}

/// Move handle `i` of a shape kind to local point `q`.
pub fn drag_local(kind: &mut ShapeKind, i: usize, q: Point, m: f64) {
    match kind {
        ShapeKind::Prim { w, h, prim } => prims::drag_handle(prim, i, q, *w, *h, m),
        ShapeKind::Star { w, h, points, inner, corner } => {
            let (n, inr, c) = prims::radial_drag(i, q, *points, Some(*inner), *corner, *w, *h, m);
            (*points, *inner, *corner) = (n, inr.unwrap_or(*inner), c);
        }
        ShapeKind::Polygon { w, h, sides, corner } => {
            let (n, _, c) = prims::radial_drag(i, q, *sides, None, *corner, *w, *h, m);
            (*sides, *corner) = (n, c);
        }
        ShapeKind::Rect { .. } => {
            drag_rect_corner(kind, i, q, m, false);
        }
        _ => {}
    }
}

impl App {
    /// The single selected shape whose handles should show.
    fn prim_target(&self) -> Option<u64> {
        if self.selection.len() != 1 || !(self.tool == Tool::Select || self.tool.is_shape()) {
            return None;
        }
        let id = self.selection[0];
        let s = self.doc.get(id)?;
        (has_handles(&s.kind) && !s.locked && s.component.is_none()).then_some(id)
    }

    /// Inset in the shape's local units.
    fn handle_inset(&self, s: &Shape) -> f64 {
        let c = s.transform.as_coeffs();
        let scale = (c[2] * c[2] + c[3] * c[3]).sqrt().max(1e-9);
        INSET_PX / (self.view.zoom as f64 * scale)
    }

    /// Handle positions in screen space.
    fn prim_handle_points(&self) -> Option<(u64, Vec<Pos2>)> {
        let id = self.prim_target()?;
        let s = self.doc.get(id)?;
        let m = self.handle_inset(s);
        let pts = local_handles(&s.kind, m).into_iter().map(|q| self.view.to_screen(s.transform * q)).collect();
        Some((id, pts))
    }

    pub fn prim_handle_at(&self, sp: Pos2) -> Option<(u64, usize)> {
        let (id, pts) = self.prim_handle_points()?;
        // Nearest within reach (handles can sit close together).
        pts.iter()
            .enumerate()
            .map(|(i, p)| (i, p.distance(sp)))
            .filter(|(_, d)| *d <= 7.0)
            .min_by(|a, b| a.1.total_cmp(&b.1))
            .map(|(i, _)| (id, i))
    }

    /// Move handle `i` of shape `id` to document point `p`.
    /// A rectangle's corner: all corners, or with Alt only this one.
    pub fn drag_prim_handle(&mut self, id: u64, i: usize, p: Point, alt: bool) {
        let Some(s) = self.doc.get(id) else { return };
        let m = self.handle_inset(s);
        let q = s.transform.inverse() * p;
        let mut s = s.clone();
        if matches!(s.kind, ShapeKind::Rect { .. }) {
            drag_rect_corner(&mut s.kind, i, q, m, alt);
        } else {
            drag_local(&mut s.kind, i, q, m);
        }
        // New shapes of this kind start from the edited values.
        match &s.kind {
            ShapeKind::Prim { prim, .. } => {
                self.prim_params.insert(prim.kind, prim.clone());
            }
            ShapeKind::Star { points, inner, .. } => {
                self.star_points = *points;
                self.star_inner = *inner;
            }
            ShapeKind::Polygon { sides, .. } => self.polygon_sides = *sides,
            _ => {}
        }
        self.doc.replace(s);
    }

    pub fn paint_prim_handles(&self, painter: &egui::Painter) {
        let Some((_, pts)) = self.prim_handle_points() else { return };
        let hot = self.cursor_doc.map(|c| self.view.to_screen(c)).and_then(|c| self.prim_handle_at(c)).map(|(_, i)| i);
        let rect = self.prim_target().and_then(|id| self.doc.get(id)).and_then(|s| if let ShapeKind::Rect { radii, .. } = s.kind { Some(radii) } else { None });
        let dragged = match self.drag {
            crate::app::Drag::PrimHandle { i, .. } if self.dragging => Some(i),
            _ => None,
        };
        for (i, p) in pts.iter().copied().enumerate() {
            let r = if hot == Some(i) || dragged == Some(i) { 5.5 } else { 4.5 };
            if rect.is_some() {
                // Corner radius: white dots with an accent ring, like Figma's.
                painter.circle_filled(p, r + 1.5, Color32::from_black_alpha(60));
                painter.circle_filled(p, r, Color32::WHITE);
                painter.circle_stroke(p, r, Stroke::new(1.5, crate::ui::theme::ACCENT));
            } else {
                painter.circle_filled(p, r + 1.5, Color32::from_black_alpha(80));
                painter.circle_filled(p, r, PRIM_HANDLE);
                painter.circle_stroke(p, r, Stroke::new(1.5, Color32::WHITE));
            }
        }
        // The radius while dragging (or hovering) a corner.
        if let (Some(radii), Some(i)) = (rect, dragged.or(hot)) {
            let text = format!("Radius {}", crate::io::num(radii[i]));
            let font = egui::FontId::proportional(11.0);
            let galley = painter.layout_no_wrap(text, font, Color32::WHITE);
            let at = pts[i] + egui::vec2(10.0, 10.0);
            let bg = egui::Rect::from_min_size(at, galley.size()).expand2(egui::vec2(5.0, 2.0));
            painter.rect_filled(bg, 3.0, crate::ui::theme::ACCENT);
            painter.galley(at, galley, Color32::WHITE);
        }
    }
}
