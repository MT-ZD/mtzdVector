//! Bones on the canvas: picking, the Bone tool (drawing chains), posing
//! drags (turn a bone, pull a chain by its tail with IK, move) and the
//! skeleton overlay. The skeleton itself lives in `rig`.

use egui::{Color32, Pos2, Stroke};
use kurbo::{Affine, Point};

use crate::app::{App, Drag, Tool};
use crate::canvas::Input;
use crate::document::{Shape, ShapeKind};
use crate::rig;
use crate::ui::theme;

/// Where a bone was grabbed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Part {
    Head,
    Body,
    Tail,
}

const BONE: Color32 = Color32::from_rgb(0xB8, 0xC4, 0xD6);
/// Outline of a bone: dark enough on white artboards, light fill for dark ones.
const BONE_EDGE: Color32 = Color32::from_rgb(0x4A, 0x58, 0x6E);
const PIN: Color32 = Color32::from_rgb(0xF2, 0xA6, 0x3B);

impl App {
    /// Bones drawn and pickable.
    pub fn bones_visible(&self) -> bool {
        self.rig.show || self.tool == Tool::Bone
    }

    /// Visible bones, top-most first.
    fn bone_list(&self) -> Vec<(u64, rig::Bone)> {
        if !self.bones_visible() {
            return Vec::new();
        }
        let mut out: Vec<(u64, rig::Bone)> = self
            .doc
            .all_ids()
            .into_iter()
            .filter_map(|id| {
                self.doc
                    .get(id)
                    .filter(|s| s.visible && !s.locked)
                    .and_then(|s| s.bone)
                    .map(|b| (id, b))
            })
            .collect();
        out.reverse();
        out
    }

    /// The bone under screen point `sp`, and which part. Tails win at a
    /// joint (a child's head is its parent's tail): chaining and IK start there.
    pub fn bone_at(&self, sp: Pos2) -> Option<(u64, Part)> {
        let list = self.bone_list();
        let scr = |p: Point| self.view.to_screen(p);
        for (id, b) in &list {
            let (h, t) = (scr(b.head), scr(b.tail));
            if (t - h).length() > 14.0 && (sp - t).length() <= 7.0 {
                return Some((*id, Part::Tail));
            }
        }
        for (id, b) in &list {
            if (sp - scr(b.head)).length() <= 6.0 {
                return Some((*id, Part::Head));
            }
        }
        for (id, b) in &list {
            let (h, t) = (scr(b.head), scr(b.tail));
            let w = width(h, t).max(5.0);
            if seg_dist(sp, h, t) <= w {
                return Some((*id, Part::Body));
            }
        }
        None
    }

    /// A press on a bone (Move tool and Bone tool): select it and start
    /// turning it, posing its chain (by the tail) or moving it (by the head,
    /// or with Alt). False when no bone is there.
    pub(crate) fn bone_press(&mut self, p: Point, sp: Pos2, inp: &Input) -> bool {
        let Some((id, part)) = self.bone_at(sp) else {
            return false;
        };
        if inp.shift {
            if !self.selection.contains(&id) {
                self.selection.push(id);
            }
        } else {
            self.selection = vec![id];
        }
        let Some(s) = self.doc.get(id).cloned() else {
            return false;
        };
        self.drag = match part {
            _ if inp.alt => Drag::BoneMove {
                start: p,
                original: s,
            },
            Part::Head => Drag::BoneMove {
                start: p,
                original: s,
            },
            Part::Body => Drag::BoneTurn {
                start: p,
                original: s,
            },
            Part::Tail => {
                let top = *rig::chain(&self.doc, id).last().unwrap_or(&id);
                let Some(top) = self.doc.get(top).cloned() else {
                    return false;
                };
                Drag::BoneIk { id, top }
            }
        };
        true
    }

    /// Bone tool press: from a tail a new bone chained to it; on a bone,
    /// pose it; elsewhere a new bone.
    pub(crate) fn bone_tool_press(&mut self, p: Point, sp: Pos2, inp: &Input) {
        match self.bone_at(sp) {
            Some((id, Part::Tail)) if !inp.alt => {
                let head = self.doc.get(id).and_then(|s| s.bone).map_or(p, |b| b.tail);
                self.drag = Drag::BoneNew {
                    head,
                    parent: Some(id),
                    id: 0,
                };
            }
            Some(_) => {
                self.bone_press(p, sp, inp);
            }
            None => {
                let head = self.snap_pointer(p, inp, &[]);
                self.drag = Drag::BoneNew {
                    head,
                    parent: None,
                    id: 0,
                };
            }
        }
    }

    /// A bone drag begins: one undo step (and the new bone).
    pub(crate) fn bone_drag_start(&mut self) -> bool {
        match self.drag {
            Drag::BoneNew {
                head,
                parent,
                id: 0,
            } => {
                self.checkpoint("");
                let id = rig::add_bone(
                    &mut self.doc,
                    head,
                    head + kurbo::Vec2::new(1e-3, 0.0),
                    parent,
                );
                self.selection = vec![id];
                self.drag = Drag::BoneNew { head, parent, id };
                true
            }
            Drag::BoneTurn { .. } | Drag::BoneIk { .. } | Drag::BoneMove { .. } => {
                self.checkpoint("");
                true
            }
            _ => false,
        }
    }

    pub(crate) fn bone_drag(&mut self, drag: &Drag, p: Point, inp: &Input) {
        let step = std::f64::consts::PI / 12.0;
        match drag {
            Drag::BoneNew { head, id, .. } if *id != 0 => {
                let mut d = p - *head;
                if inp.shift {
                    let a = (d.y.atan2(d.x) / step).round() * step;
                    d = kurbo::Vec2::new(a.cos(), a.sin()) * d.hypot();
                }
                if let Some(s) = self.doc.get_mut(*id)
                    && let Some(b) = &mut s.bone
                {
                    b.tail = *head + d;
                }
            }
            Drag::BoneTurn {
                start, original, ..
            } => {
                let Some(b) = original.bone else { return };
                let (a0, a1) = ((*start - b.head).atan2(), (p - b.head).atan2());
                let mut turn = a1 - a0;
                if inp.shift {
                    turn = ((b.angle() + turn) / step).round() * step - b.angle();
                }
                let mut s = original.clone();
                s.apply_transform(Affine::rotate_about(turn, b.head));
                self.doc.replace(s);
            }
            Drag::BoneIk { id, top } => {
                self.doc.replace(top.clone());
                rig::reach(&mut self.doc, *id, p);
            }
            Drag::BoneMove { start, original } => {
                let mut s = original.clone();
                s.apply_transform(Affine::translate(p - *start));
                self.doc.replace(s);
            }
            _ => {}
        }
    }

    /// Bone tool release: a click selects the bone there (or nothing); a
    /// bone drawn too short to see is dropped.
    pub(crate) fn bone_release(&mut self, drag: Drag, p: Point) {
        let Drag::BoneNew { id, parent, .. } = drag else {
            return;
        };
        if !self.dragging || id == 0 {
            self.selection = match parent {
                Some(b) => vec![b],
                None => self
                    .bone_at(self.view.to_screen(p))
                    .map(|(b, _)| vec![b])
                    .unwrap_or_default(),
            };
            return;
        }
        let short = self
            .doc
            .get(id)
            .and_then(|s| s.bone)
            .is_none_or(|b| b.length() * (self.view.zoom as f64) < 3.0);
        if short {
            self.doc.remove(id);
            self.selection = parent.into_iter().collect();
        }
    }

    /// Skeleton overlay: every bone, the selected ones in the accent colour,
    /// pinned heads marked; a selected bone shows how strongly the nodes of
    /// its skinned art follow it.
    pub fn paint_bones(&mut self, painter: &egui::Painter) {
        if !self.bones_visible() || !rig::has_rig(&self.doc) {
            return;
        }
        let hover = self
            .cursor_doc
            .and_then(|c| self.bone_at(self.view.to_screen(c)))
            .map(|(id, _)| id);
        let scr = |p: Point| self.view.to_screen(p);
        // Weights of the one selected bone.
        if let [one] = self.selection[..]
            && self.doc.get(one).is_some_and(|s| s.bone.is_some())
        {
            for sid in rig::bound_to(&self.doc, one) {
                let Some(s) = self.doc.get(sid) else { continue };
                let Some(bind) = s.bind.as_deref() else {
                    continue;
                };
                let Some(slot) = bind.bones.iter().position(|r| r.id == one) else {
                    continue;
                };
                if let (ShapeKind::Path(pd), true) = (&s.kind, bind.is_skinned()) {
                    let mut k = 0;
                    for sp in &pd.subpaths {
                        for n in &sp.nodes {
                            let w = bind
                                .weights
                                .get(k)
                                .and_then(|w| w.get(slot))
                                .copied()
                                .unwrap_or(0.0);
                            painter.circle(
                                scr(n.p),
                                4.0,
                                weight_color(w),
                                Stroke::new(1.0, Color32::from_black_alpha(160)),
                            );
                            k += 1;
                        }
                    }
                } else {
                    let path = self.cache.update(s, &mut self.fonts).doc_path.clone();
                    crate::render::outline(
                        painter,
                        &path,
                        &self.view,
                        Stroke::new(1.0, theme::ACCENT.gamma_multiply(0.6)),
                    );
                }
            }
        }
        for (id, b) in self.bone_list().into_iter().rev() {
            let (h, t) = (scr(b.head), scr(b.tail));
            // Detached from its parent's tail: a dashed link.
            if let Some(pb) = self
                .doc
                .parent_of(id)
                .and_then(|p| self.doc.get(p))
                .and_then(|s| s.bone)
            {
                let pt = scr(pb.tail);
                if (pt - h).length() > 1.0 {
                    painter.extend(egui::Shape::dashed_line(
                        &[pt, h],
                        Stroke::new(1.0, BONE.gamma_multiply(0.6)),
                        4.0,
                        3.0,
                    ));
                }
            }
            let sel = self.selection.contains(&id);
            let (col, edge) = if sel {
                (theme::ACCENT, theme::ACCENT)
            } else if hover == Some(id) {
                (Color32::WHITE, theme::ACCENT)
            } else {
                (BONE, BONE_EDGE)
            };
            let d = t - h;
            let len = d.length();
            if len < 1.0 {
                continue;
            }
            let w = width(h, t);
            let u = d / len;
            let n = egui::vec2(-u.y, u.x) * w;
            let mid = h + d * 0.18;
            let pts = vec![h, mid + n, t, mid - n];
            painter.add(egui::Shape::convex_polygon(
                pts,
                col.gamma_multiply(if sel { 0.5 } else { 0.7 }),
                Stroke::new(1.2, edge),
            ));
            painter.circle(h, (w * 0.55).max(3.0), col, Stroke::new(1.2, edge));
            if b.pin {
                painter.circle_filled(h, (w * 0.4).max(2.5), PIN);
            }
            painter.circle_filled(t, 2.0, edge);
        }
    }

    /// Bind the selected art to the selected bones (all bones when none
    /// are selected): paths bend between them, other shapes follow the
    /// nearest. `rigid`: every shape follows one bone.
    pub fn bind_selection(&mut self, rigid: bool) {
        let picked: Vec<u64> = self
            .selection
            .iter()
            .copied()
            .filter(|id| self.doc.get(*id).is_some_and(|s| s.bone.is_some()))
            .collect();
        let art: Vec<u64> = self
            .selection
            .iter()
            .copied()
            .filter(|id| !picked.contains(id))
            .collect();
        // A selected bone brings its whole chain: selecting the root of an
        // arm means the arm.
        let bones = rig::with_children(&self.doc, &picked);
        if art.is_empty() {
            self.notify("Select the artwork to bind (and the bones it should follow)");
            return;
        }
        if rig::bones(&self.doc).is_empty() {
            self.notify("Draw bones first (Bone tool, J)");
            return;
        }
        self.anim_sync();
        self.checkpoint("");
        let n = art
            .iter()
            .filter(|id| rig::bind(&mut self.doc, **id, &bones, rigid))
            .count();
        self.anim.rebase();
        let skinned = art
            .iter()
            .filter(|id| {
                self.doc
                    .get(**id)
                    .and_then(|s| s.bind.as_deref())
                    .is_some_and(rig::Bind::is_skinned)
            })
            .count();
        self.notify(match (n, skinned) {
            (0, _) => "Nothing to bind".to_string(),
            (n, 0) => format!("Bound {n} layer{} to bones", if n == 1 { "" } else { "s" }),
            (n, k) => format!(
                "Bound {n} layer{} to bones ({k} bending)",
                if n == 1 { "" } else { "s" }
            ),
        });
    }

    /// Auto Bind: the selected art to the selected bones (their chains; all
    /// bones when none are selected), each layer to the bones lying over it
    /// (see [`rig::auto_bind`]).
    pub fn auto_bind_selection(&mut self) {
        let picked: Vec<u64> = self
            .selection
            .iter()
            .copied()
            .filter(|id| self.doc.get(*id).is_some_and(|s| s.bone.is_some()))
            .collect();
        let art: Vec<u64> = self
            .selection
            .iter()
            .copied()
            .filter(|id| !picked.contains(id))
            .collect();
        let bones = if picked.is_empty() {
            rig::bones(&self.doc).into_keys().collect()
        } else {
            rig::with_children(&self.doc, &picked)
        };
        if bones.is_empty() {
            self.notify("Draw bones first (Bone tool, J)");
            return;
        }
        let leaves = rig::bind_leaves(&self.doc, &art);
        if leaves.is_empty() {
            self.notify("Select the artwork to bind, and the rig");
            return;
        }
        let mut outlines = std::collections::HashMap::new();
        for id in &leaves {
            let Some(s) = self.doc.get(*id) else { continue };
            let filled = s.fill.is_some();
            let pad = s.stroke.as_ref().map_or(0.0, |st| st.width / 2.0) + 1.0;
            let path = self
                .cache
                .update(s, &mut self.fonts)
                .doc_path
                .as_ref()
                .clone();
            let closed = path
                .elements()
                .iter()
                .any(|e| matches!(e, kurbo::PathEl::ClosePath));
            outlines.insert(
                *id,
                rig::Outline {
                    path,
                    filled: filled && closed,
                    pad,
                },
            );
        }
        self.anim_sync();
        self.checkpoint("");
        let bound = rig::auto_bind(&mut self.doc, &art, &bones, &outlines);
        self.anim.rebase();
        let skinned = bound
            .iter()
            .filter(|id| {
                self.doc
                    .get(**id)
                    .and_then(|s| s.bind.as_deref())
                    .is_some_and(rig::Bind::is_skinned)
            })
            .count();
        self.notify(match (bound.len(), skinned) {
            (0, _) => "Nothing to bind".to_string(),
            (n, 0) => format!(
                "Bound {n} layer{} to the bones over them",
                if n == 1 { "" } else { "s" }
            ),
            (n, k) => format!(
                "Bound {n} layer{} to the bones over them ({k} bending)",
                if n == 1 { "" } else { "s" }
            ),
        });
    }

    fn skinned_selection(&self) -> Vec<u64> {
        self.selection
            .iter()
            .copied()
            .filter(|id| {
                self.doc
                    .get(*id)
                    .and_then(|s| s.bind.as_deref())
                    .is_some_and(rig::Bind::is_skinned)
            })
            .collect()
    }

    /// Selected art that bends with bones.
    pub fn selection_skinned(&self) -> bool {
        !self.skinned_selection().is_empty()
    }

    /// Every selected bending layer has automatic weights.
    pub fn selection_auto_weights(&self) -> bool {
        let ids = self.skinned_selection();
        !ids.is_empty()
            && ids.iter().all(|id| {
                self.doc
                    .get(*id)
                    .and_then(|s| s.bind.as_deref())
                    .is_some_and(|b| b.auto)
            })
    }

    /// Automatic weights on (worked out again now) or off (kept as they
    /// are) for the selected bending art.
    pub fn set_auto_weights(&mut self, on: bool) {
        let ids = self.skinned_selection();
        if ids.is_empty() {
            return;
        }
        self.anim_sync();
        self.checkpoint("");
        for id in ids {
            if on {
                rig::reweigh(&mut self.doc, id);
            } else if let Some(b) = self.doc.get_mut(id).and_then(|s| s.bind.as_deref_mut()) {
                b.auto = false;
            }
        }
        self.anim.rebase();
    }

    pub fn unbind_selection(&mut self) {
        self.anim_sync();
        self.checkpoint("");
        for id in self.selection.clone() {
            rig::unbind(&mut self.doc, id);
        }
        self.anim.rebase();
    }

    /// Selected shapes that follow bones.
    pub fn selection_bound(&self) -> bool {
        self.selection
            .iter()
            .any(|id| self.doc.get(*id).is_some_and(|s| s.bind.is_some()))
    }

    pub fn selection_has_bone(&self) -> bool {
        self.selection
            .iter()
            .any(|id| self.doc.get(*id).is_some_and(|s| s.bone.is_some()))
    }

    /// Selected shapes, bones only.
    pub fn selection_all_bones(&self) -> bool {
        !self.selection.is_empty()
            && self
                .selection
                .iter()
                .all(|id| self.doc.get(*id).is_some_and(|s: &Shape| s.bone.is_some()))
    }
}

/// Half-width of a bone drawn from `h` to `t` (screen px).
fn width(h: Pos2, t: Pos2) -> f32 {
    ((t - h).length() * 0.1).clamp(3.0, 9.0)
}

fn seg_dist(p: Pos2, a: Pos2, b: Pos2) -> f32 {
    let d = b - a;
    let l2 = d.length_sq();
    let t = if l2 < 1e-6 {
        0.0
    } else {
        ((p - a).dot(d) / l2).clamp(0.0, 1.0)
    };
    (p - (a + d * t)).length()
}

/// Blue (doesn't follow) to red (follows fully).
fn weight_color(w: f32) -> Color32 {
    let w = w.clamp(0.0, 1.0);
    let l = |a: f32, b: f32| (a + (b - a) * w) as u8;
    Color32::from_rgb(l(40.0, 240.0), l(90.0, 70.0), l(230.0, 50.0))
}

impl App {
    /// Pin or unpin the selected bones (IK stops at a pinned bone).
    pub fn toggle_pin(&mut self) {
        let ids: Vec<u64> = self
            .selection
            .iter()
            .copied()
            .filter(|id| self.doc.get(*id).is_some_and(|s| s.bone.is_some()))
            .collect();
        let on = !ids.iter().any(|id| {
            self.doc
                .get(*id)
                .and_then(|s| s.bone)
                .is_some_and(|b| b.pin)
        });
        self.checkpoint("");
        for id in ids {
            if let Some(b) = self.doc.get_mut(id).and_then(|s| s.bone.as_mut()) {
                b.pin = on;
            }
        }
    }
}
