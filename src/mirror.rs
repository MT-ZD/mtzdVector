//! Mirror around an object: mirror the selection across an axis through the
//! centre of another object. Object › Mirror Around Object… starts it; a bar
//! over the canvas picks the axis, then a click picks the reference object
//! (or an empty spot on an artboard, for the artboard's centre).

use egui::{Align2, Color32, RichText, Stroke};
use egui_phosphor::regular as icon;
use kurbo::{Affine, Point};

use crate::app::App;
use crate::ui::{theme, widgets};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Axis {
    /// A vertical axis: left and right swap.
    #[default]
    Vertical,
    /// A horizontal axis: top and bottom swap.
    Horizontal,
    /// Both: through the centre point (a half turn).
    Both,
}

impl Axis {
    pub const ALL: [Axis; 3] = [Axis::Vertical, Axis::Horizontal, Axis::Both];

    pub fn label(self) -> &'static str {
        match self {
            Axis::Vertical => "Left ↔ right",
            Axis::Horizontal => "Top ↕ bottom",
            Axis::Both => "Both",
        }
    }

    fn icon(self) -> &'static str {
        match self {
            Axis::Vertical => icon::FLIP_HORIZONTAL,
            Axis::Horizontal => icon::FLIP_VERTICAL,
            Axis::Both => icon::ARROWS_OUT,
        }
    }

    fn tip(self) -> &'static str {
        match self {
            Axis::Vertical => "Across a vertical line through the reference's centre",
            Axis::Horizontal => "Across a horizontal line through the reference's centre",
            Axis::Both => "Across both lines: through the reference's centre point",
        }
    }

    /// The reflection through `c`.
    pub fn affine(self, c: Point) -> Affine {
        let (sx, sy) = match self {
            Axis::Vertical => (-1.0, 1.0),
            Axis::Horizontal => (1.0, -1.0),
            Axis::Both => (-1.0, -1.0),
        };
        Affine::translate(c.to_vec2()) * Affine::scale_non_uniform(sx, sy) * Affine::translate(-c.to_vec2())
    }
}

/// Options, kept between uses.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Options {
    pub axis: Axis,
    /// Mirror copies, keeping the originals.
    pub copy: bool,
}

/// Waiting for the reference object.
#[derive(Clone, Debug)]
pub struct Pick {
    /// The shapes to mirror (the selection when it started).
    pub ids: Vec<u64>,
}

impl App {
    pub fn start_mirror(&mut self) {
        if self.selection.is_empty() {
            return;
        }
        self.finish_text_edit();
        self.set_tool(crate::app::Tool::Select);
        self.mirror_pick = Some(Pick { ids: self.selection.clone() });
    }

    pub fn cancel_mirror(&mut self) {
        self.mirror_pick = None;
    }

    /// Ends the pick when what it was for is gone (another selection or tab).
    pub fn mirror_tick(&mut self) {
        if self.mirror_pick.as_ref().is_some_and(|m| m.ids != self.selection) {
            self.mirror_pick = None;
        }
    }

    /// The centre a click at `p` mirrors around: the object under it, else
    /// the artboard under it. With the object's id, if any.
    pub fn mirror_reference(&mut self, p: Point, deep: bool) -> Option<(Option<u64>, Point)> {
        if let Some(id) = self.pick(p, deep) {
            let s = self.doc.get(id)?;
            let b = self.cache.update(s, &mut self.fonts).bounds?;
            return Some((Some(id), b.center()));
        }
        let ab = self.doc.artboards.iter().rev().find(|a| a.rect().contains(p))?;
        Some((None, ab.rect().center()))
    }

    /// Mirrors the picked shapes around `c` (copies, if the option is on).
    pub fn mirror_around(&mut self, c: Point) {
        let Some(pick) = self.mirror_pick.take() else { return };
        let a = self.mirror.axis.affine(c);
        let ids: Vec<u64> = pick.ids.into_iter().filter(|id| self.doc.get(*id).is_some()).collect();
        if ids.is_empty() {
            return;
        }
        self.checkpoint("");
        // Which artboard each was on: the mirrored shapes may land on another.
        let mut before = Vec::new();
        for id in &ids {
            let Some(orig) = self.doc.get(*id).cloned() else { continue };
            let was = self.member_of(&orig);
            if self.mirror.copy {
                let mut s = orig.clone();
                s.id = 0;
                if !s.name.ends_with(" copy") {
                    s.name = format!("{} copy", s.name);
                }
                s.apply_transform(a);
                if let Some(&nid) = self.doc.replace_with(*id, vec![orig.clone(), s]).get(1) {
                    self.instance_from_copy(&orig, nid);
                    before.push((nid, was));
                }
            } else if let Some(s) = self.doc.get_mut(*id) {
                s.apply_transform(a);
                before.push((*id, was));
            }
        }
        self.selection = before.iter().map(|b| b.0).collect();
        self.rehome(&before, None);
    }

    /// Preview while picking: the reference outlined, its axis, and where
    /// the shapes would land.
    pub fn paint_mirror(&mut self, painter: &egui::Painter) {
        let Some(pick) = self.mirror_pick.clone() else { return };
        let Some(p) = self.cursor_doc else { return };
        let Some((rid, c)) = self.mirror_reference(p, false) else { return };
        let col = theme::ACCENT;
        let ref_path = match rid {
            Some(id) => self.doc.get(id).cloned().map(|s| (*self.cache.update(&s, &mut self.fonts).doc_path).clone()),
            None => self.doc.artboards.iter().rev().find(|a| a.rect().contains(p)).map(|a| kurbo::BezPath::from_vec(kurbo::Shape::path_elements(&a.rect(), 0.1).collect())),
        };
        if let Some(path) = ref_path {
            crate::render::outline(painter, &path, &self.view, Stroke::new(2.0, col));
        }
        let sc = self.view.to_screen(c);
        let area = self.canvas_rect;
        let dash = |a: egui::Pos2, b: egui::Pos2| painter.extend(egui::Shape::dashed_line(&[a, b], Stroke::new(1.0, col), 6.0, 4.0));
        if self.mirror.axis != Axis::Horizontal {
            dash(egui::pos2(sc.x, area.top()), egui::pos2(sc.x, area.bottom()));
        }
        if self.mirror.axis != Axis::Vertical {
            dash(egui::pos2(area.left(), sc.y), egui::pos2(area.right(), sc.y));
        }
        painter.circle_filled(sc, 3.5, col);
        let a = self.mirror.axis.affine(c);
        let ghost = Stroke::new(1.0, col.gamma_multiply(0.8));
        for id in &pick.ids {
            let Some(s) = self.doc.get(*id).cloned() else { continue };
            let path = a * (*self.cache.update(&s, &mut self.fonts).doc_path).clone();
            crate::render::outline(painter, &path, &self.view, ghost);
        }
    }
}

/// The bar over the canvas while picking: axis, copy, cancel.
pub fn bar(app: &mut App, ctx: &egui::Context) {
    if app.mirror_pick.is_none() {
        return;
    }
    let at = egui::pos2(app.canvas_rect.center().x, app.canvas_rect.top() + 12.0);
    egui::Area::new(egui::Id::new("mirror_bar")).order(egui::Order::Foreground).pivot(Align2::CENTER_TOP).fixed_pos(at).show(ctx, |ui| {
        egui::Frame::new().fill(theme::BG_PANEL).stroke(Stroke::new(1.0, theme::SEPARATOR)).corner_radius(6).inner_margin(egui::Margin::symmetric(10, 6)).show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                ui.label(RichText::new("Mirror").strong().color(theme::TEXT));
                for axis in Axis::ALL {
                    let on = app.mirror.axis == axis;
                    let text = RichText::new(format!("{}  {}", axis.icon(), axis.label())).color(if on { Color32::WHITE } else { theme::TEXT });
                    let b = egui::Button::new(text).selected(on);
                    if widgets::tip(ui.add(b), axis.tip(), None).clicked() {
                        app.mirror.axis = axis;
                    }
                }
                ui.separator();
                widgets::tip(ui.checkbox(&mut app.mirror.copy, "Keep original"), "Mirror copies; the originals stay where they are", None);
                ui.separator();
                ui.label(RichText::new("Click the object to mirror around").size(theme::FONT_SM).color(theme::TEXT_DIM));
                if widgets::tip(widgets::mini_icon(ui, icon::X, theme::TEXT_DIM), "Cancel", Some("Esc")).clicked() {
                    app.cancel_mirror();
                }
            });
        });
    });
}
