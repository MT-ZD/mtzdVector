//! Skeletons: bones, art bound to them, and posing (FK and IK).
//!
//! A bone is a group with [`Bone`] set: its head and tail (document space)
//! and its child bones as its children, so the animation code moves a chain
//! like any nested groups (rotating a bone turns about its head, children
//! follow) and keys each bone in the timeline.
//!
//! Art follows bones through [`Bind`], without being inside them (it keeps
//! its place in the layer stack):
//! - rigid: the shape takes each change of its bone's frame
//!   (`F₁·F₀⁻¹`; consecutive changes telescope, so it's exact);
//! - skinned: a path's nodes blend their bones' motions since binding,
//!   from the path at bind time (linear blend skinning), so it bends at
//!   the joints and always comes back exactly.
//!
//! [`follow`] keeps bound art in step whenever bones move: on seeking (in
//! `animation::transition_doc`, so exports too) and after edits
//! (`App::anim_sync`).

use std::collections::{HashMap, HashSet};

use kurbo::{Affine, Point, Vec2};
use serde::{Deserialize, Serialize};

use crate::document::{Document, PathData, Shape, ShapeKind};

/// A bone: from its head (the joint it turns about) to its tail.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Bone {
    pub head: Point,
    pub tail: Point,
    /// IK stops here: dragging a bone further down the chain doesn't move it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub pin: bool,
}

impl Bone {
    pub fn length(&self) -> f64 {
        (self.tail - self.head).hypot()
    }

    /// Angle of the bone (radians, from +x, y down).
    pub fn angle(&self) -> f64 {
        let d = self.tail - self.head;
        d.y.atan2(d.x)
    }

    /// The frame taking (0,0) to the head and (1,0) to the tail.
    pub fn frame(&self) -> Affine {
        frame(self.head, self.tail)
    }
}

/// The similarity taking (0,0) to `head` and (1,0) to `tail`.
pub fn frame(head: Point, tail: Point) -> Affine {
    let d = tail - head;
    let d = if d.hypot() < 1e-9 {
        Vec2::new(1e-9, 0.0)
    } else {
        d
    };
    Affine::new([d.x, d.y, -d.y, d.x, head.x, head.y])
}

/// A bone a shape is bound to, and where it was when bound.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct BoneRef {
    pub id: u64,
    pub head: Point,
    pub tail: Point,
}

impl BoneRef {
    fn frame(&self) -> Affine {
        frame(self.head, self.tail)
    }
}

/// How a shape follows bones.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Bind {
    pub bones: Vec<BoneRef>,
    /// Skinned paths: per node (in order through the subpaths), a weight
    /// per bone summing to 1. Empty: rigid to `bones[0]`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub weights: Vec<Vec<f32>>,
    /// Skinned paths: the path when bound (with the bones at their `BoneRef`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rest: Option<PathData>,
    /// Automatic weights: how far a bone's influence reaches over its
    /// neighbours' (0 sharp joints … 1 soft).
    #[serde(default = "default_smooth")]
    pub smooth: f32,
    /// Weights worked out from the bones (again when the skeleton is set up
    /// differently). Off once set by hand.
    #[serde(default = "yes", skip_serializing_if = "is_yes")]
    pub auto: bool,
}

fn default_smooth() -> f32 {
    0.5
}

fn yes() -> bool {
    true
}

fn is_yes(v: &bool) -> bool {
    *v
}

impl Bind {
    pub fn rigid(bone: BoneRef) -> Self {
        Bind {
            bones: vec![bone],
            weights: Vec::new(),
            rest: None,
            smooth: default_smooth(),
            auto: true,
        }
    }

    pub fn is_skinned(&self) -> bool {
        self.rest.is_some() && !self.weights.is_empty()
    }
}

/// Every bone of `doc`: (head, tail) by id.
pub fn bones(doc: &Document) -> HashMap<u64, Bone> {
    fn walk(s: &Shape, out: &mut HashMap<u64, Bone>) {
        if let Some(b) = s.bone {
            out.insert(s.id, b);
        }
        for c in s.kind.children().into_iter().flatten() {
            walk(c, out);
        }
    }
    let mut out = HashMap::new();
    for s in doc.shapes() {
        walk(s, &mut out);
    }
    out
}

/// `ids` and every bone nested under them.
pub fn with_children(doc: &Document, ids: &[u64]) -> Vec<u64> {
    fn walk(s: &Shape, out: &mut Vec<u64>) {
        if s.bone.is_some() && !out.contains(&s.id) {
            out.push(s.id);
        }
        for c in s.kind.children().into_iter().flatten() {
            walk(c, out);
        }
    }
    let mut out = Vec::new();
    for id in ids {
        if let Some(s) = doc.get(*id) {
            walk(s, &mut out);
        }
    }
    out
}

/// Whether `doc` has bones or bound shapes (nothing to do otherwise).
pub fn has_rig(doc: &Document) -> bool {
    fn walk(s: &Shape) -> bool {
        s.bone.is_some()
            || s.bind.is_some()
            || s.kind.children().is_some_and(|c| c.iter().any(walk))
    }
    doc.shapes().iter().any(|s| walk(s))
}

fn bound_ids(doc: &Document) -> Vec<u64> {
    fn walk(s: &Shape, out: &mut Vec<u64>) {
        if s.bind.is_some() {
            out.push(s.id);
        }
        for c in s.kind.children().into_iter().flatten() {
            walk(c, out);
        }
    }
    let mut out = Vec::new();
    for s in doc.shapes() {
        walk(s, &mut out);
    }
    out
}

fn moved(a: &Bone, b: &Bone) -> bool {
    (a.head - b.head).hypot() > 1e-9 || (a.tail - b.tail).hypot() > 1e-9
}

/// Blend of affines by weight (coefficient-wise). The weights are
/// normalised here: stored as f32, they sum to 1 only to about 1e-7, which
/// would shrink the art a little.
fn blend(ms: &[Affine], w: &[f32]) -> Affine {
    let sum: f64 = w.iter().map(|w| *w as f64).sum();
    if sum <= 1e-12 {
        return Affine::IDENTITY;
    }
    let mut c = [0.0; 6];
    for (m, w) in ms.iter().zip(w) {
        for (o, v) in c.iter_mut().zip(m.as_coeffs()) {
            *o += *w as f64 / sum * v;
        }
    }
    Affine::new(c)
}

/// Each node's points (anchor and handles) mapped by `f(node index, point)`.
fn map_nodes(pd: &mut PathData, mut f: impl FnMut(usize, Point) -> Point) {
    let mut k = 0;
    for sp in &mut pd.subpaths {
        for n in &mut sp.nodes {
            n.p = f(k, n.p);
            n.hin = n.hin.map(|h| f(k, h));
            n.hout = n.hout.map(|h| f(k, h));
            k += 1;
        }
    }
}

fn node_count(pd: &PathData) -> usize {
    pd.subpaths.iter().map(|s| s.nodes.len()).sum()
}

/// The motion of each bone of `bind` since binding (identity for a bone
/// that's gone).
fn motions(bind: &Bind, now: &HashMap<u64, Bone>) -> Vec<Affine> {
    bind.bones
        .iter()
        .map(|r| {
            now.get(&r.id)
                .map_or(Affine::IDENTITY, |b| b.frame() * r.frame().inverse())
        })
        .collect()
}

/// A skinned path's nodes at the bones' current pose, from its rest.
fn pose_path(bind: &Bind, now: &HashMap<u64, Bone>) -> Option<PathData> {
    let mut pd = bind.rest.clone()?;
    let ms = motions(bind, now);
    let weights = &bind.weights;
    map_nodes(&mut pd, |k, p| {
        weights.get(k).map_or(p, |w| blend(&ms, w) * p)
    });
    Some(pd)
}

/// Rest of a skinned path from where its nodes are now (inverse blend):
/// edits made while posed are kept when the pose changes.
fn rest_from(bind: &Bind, pd: &PathData, now: &HashMap<u64, Bone>) -> PathData {
    let ms = motions(bind, now);
    let mut rest = pd.clone();
    map_nodes(&mut rest, |k, p| {
        bind.weights
            .get(k)
            .map_or(p, |w| blend(&ms, w).inverse() * p)
    });
    rest
}

/// Keep bound art with its bones after they moved from `before` to where
/// they are in `doc`. `edited`: shapes changed directly in the same step
/// (rigid ones are left where they were put; skinned ones take it as their
/// new rest). `rig_edit`: bones are being set up, art stays and is rebound
/// where it is.
pub fn follow(
    before: &HashMap<u64, Bone>,
    doc: &mut Document,
    edited: &dyn Fn(u64) -> bool,
    rig_edit: bool,
) {
    let mut now = bones(doc);
    if now.is_empty() && before.is_empty() {
        return;
    }
    // Bones deleted: art bound to them lets go (or keeps the others).
    if before.keys().any(|k| !now.contains_key(k)) {
        prune(doc);
        now = bones(doc);
    }
    for id in bound_ids(doc) {
        let Some(mut s) = doc.get(id).cloned() else {
            continue;
        };
        let Some(mut bind) = s.bind.take().map(|b| *b) else {
            continue;
        };
        let changed = bind
            .bones
            .iter()
            .any(|r| match (before.get(&r.id), now.get(&r.id)) {
                (Some(a), Some(b)) => moved(a, b),
                (None, None) => false,
                _ => true,
            });
        let direct = edited(id);
        if !changed && !direct {
            continue;
        }
        if bind.is_skinned() {
            let ShapeKind::Path(pd) = &s.kind else {
                s.bind = Some(Box::new(bind));
                continue;
            };
            if rig_edit {
                // Rebind where everything is now.
                for r in &mut bind.bones {
                    if let Some(b) = now.get(&r.id) {
                        (r.head, r.tail) = (b.head, b.tail);
                    }
                }
                bind.rest = Some(pd.clone());
                if bind.auto && changed {
                    let bl: Vec<Bone> = bind
                        .bones
                        .iter()
                        .map(|r| Bone {
                            head: r.head,
                            tail: r.tail,
                            pin: false,
                        })
                        .collect();
                    bind.weights = auto_weights(pd, &bl, bind.smooth);
                }
            } else if direct {
                if node_count(pd) != bind.weights.len() {
                    bind.weights = auto_weights(
                        pd,
                        &bind
                            .bones
                            .iter()
                            .map(|r| {
                                now.get(&r.id).copied().unwrap_or(Bone {
                                    head: r.head,
                                    tail: r.tail,
                                    pin: false,
                                })
                            })
                            .collect::<Vec<_>>(),
                        bind.smooth,
                    );
                }
                bind.rest = Some(rest_from(&bind, pd, &now));
            } else if let Some(p) = pose_path(&bind, &now) {
                s.kind = ShapeKind::Path(p);
            }
        } else if let Some(r) = bind.bones.first_mut() {
            let (Some(a), Some(b)) = (before.get(&r.id), now.get(&r.id)) else {
                s.bind = Some(Box::new(bind));
                doc.replace(s);
                continue;
            };
            // Art inside the bone moves with it already.
            let inside = doc.is_within(id, r.id);
            if !direct && !rig_edit && !inside && moved(a, b) {
                s.apply_transform(b.frame() * a.frame().inverse());
            }
            (r.head, r.tail) = (b.head, b.tail);
        }
        s.bind = Some(Box::new(bind));
        doc.replace(s);
    }
}

// ---------------------------------------------------------------------------
// Binding
// ---------------------------------------------------------------------------

fn seg_distance(p: Point, b: &Bone) -> f64 {
    let d = b.tail - b.head;
    let l2 = d.hypot2();
    let t = if l2 < 1e-12 {
        0.0
    } else {
        ((p - b.head).dot(d) / l2).clamp(0.0, 1.0)
    };
    (p - (b.head + d * t)).hypot()
}

/// Weights of each node of `pd` for `bones`: by distance to each bone,
/// sharper with a lower `smooth`, the nearest few bones only.
pub fn auto_weights(pd: &PathData, bones: &[Bone], smooth: f32) -> Vec<Vec<f32>> {
    let scale = bones.iter().map(Bone::length).fold(0.0, f64::max).max(1.0);
    // Sharpness: a high power makes the nearest bone win outright.
    let power = 2.0 + (1.0 - smooth.clamp(0.0, 1.0) as f64) * 10.0;
    let mut out = Vec::new();
    for sp in &pd.subpaths {
        for n in &sp.nodes {
            let ds: Vec<f64> = bones
                .iter()
                .map(|b| seg_distance(n.p, b) / scale + 1e-3)
                .collect();
            let mut raw: Vec<f64> = ds.iter().map(|d| d.powf(-power)).collect();
            // Keep the strongest four.
            if raw.len() > 4 {
                let mut sorted = raw.clone();
                sorted.sort_by(|a, b| b.total_cmp(a));
                let cut = sorted[3];
                raw.iter_mut().filter(|w| **w < cut).for_each(|w| *w = 0.0);
            }
            let sum: f64 = raw.iter().sum::<f64>().max(1e-300);
            out.push(raw.iter().map(|w| (w / sum) as f32).collect());
        }
    }
    out
}

/// The bone of `bones` nearest to the shape's centre.
fn nearest(bones: &[(u64, Bone)], at: Point) -> Option<(u64, Bone)> {
    bones
        .iter()
        .copied()
        .min_by(|a, b| seg_distance(at, &a.1).total_cmp(&seg_distance(at, &b.1)))
}

fn centre(s: &Shape) -> Point {
    let mut pts = Vec::new();
    crate::animation::points(s, &mut pts);
    if pts.is_empty() {
        return Point::ZERO;
    }
    (pts.iter().fold(Vec2::ZERO, |a, p| a + p.to_vec2()) / pts.len() as f64).to_point()
}

/// Bind shape `id` to `bones` (all of the document's when empty): a path
/// is skinned to them (unless `rigid`), anything else follows the nearest.
pub fn bind(doc: &mut Document, id: u64, bones_of: &[u64], rigid: bool) -> bool {
    let all = bones(doc);
    let mut list: Vec<(u64, Bone)> = if bones_of.is_empty() {
        all.iter().map(|(k, b)| (*k, *b)).collect()
    } else {
        bones_of
            .iter()
            .filter_map(|k| all.get(k).map(|b| (*k, *b)))
            .collect()
    };
    list.sort_by_key(|(k, _)| *k);
    let Some(mut s) = doc.get(id).cloned() else {
        return false;
    };
    if list.is_empty() || s.bone.is_some() {
        return false;
    }
    // Its own motion keys would fight the bones: the bones move it now.
    if let Some(a) = s.anim.as_deref_mut() {
        a.tracks.retain(|t| {
            !matches!(
                t.prop,
                crate::animation::Prop::Transform | crate::animation::Prop::Shape
            )
        });
    }
    if s.anim
        .as_deref()
        .is_some_and(crate::animation::Anim::is_empty)
    {
        s.anim = None;
    }
    let refs = |l: &[(u64, Bone)]| {
        l.iter()
            .map(|(k, b)| BoneRef {
                id: *k,
                head: b.head,
                tail: b.tail,
            })
            .collect::<Vec<_>>()
    };
    // Bending: a path (shapes become one), with nodes close enough along
    // its length to follow the joints.
    let path = match &s.kind {
        _ if rigid || list.len() < 2 => None,
        ShapeKind::Path(pd) => Some(pd.clone()),
        kind => crate::geom::kind_nodes(kind).map(|mut pd| {
            pd.transform(s.transform);
            pd
        }),
    };
    let smooth = s.bind.as_ref().map_or(default_smooth(), |b| b.smooth);
    // Binding again works the weights out again.
    let skin = path.and_then(|mut pd| {
        let bl: Vec<Bone> = list.iter().map(|(_, b)| *b).collect();
        // Only the bones it leans on.
        let weights = auto_weights(&pd, &bl, smooth);
        let used: Vec<(u64, Bone)> = (0..list.len())
            .filter(|i| weights.iter().any(|w| w[*i] > 0.01))
            .map(|i| list[i])
            .collect();
        if used.len() < 2 {
            return None;
        }
        let step = used
            .iter()
            .map(|(_, b)| b.length())
            .fold(f64::INFINITY, f64::min)
            / 6.0;
        densify(&mut pd, step.max(1.0));
        let bl: Vec<Bone> = used.iter().map(|(_, b)| *b).collect();
        let weights = auto_weights(&pd, &bl, smooth);
        Some((pd, used, weights))
    });
    match skin {
        Some((pd, used, weights)) => {
            if !matches!(s.kind, ShapeKind::Path(_)) {
                s.transform = Affine::IDENTITY;
            }
            s.kind = ShapeKind::Path(pd.clone());
            s.bind = Some(Box::new(Bind {
                bones: refs(&used),
                weights,
                rest: Some(pd),
                smooth,
                auto: true,
            }));
        }
        None => {
            let Some(b) = nearest(&list, centre(&s)) else {
                return false;
            };
            s.bind = Some(Box::new(Bind::rigid(refs(&[b])[0])));
        }
    }
    doc.replace(s);
    true
}

/// Split segments longer than `max` (by their chord) into equal steps: the
/// outline doesn't change, it just gets nodes to bend at.
fn densify(pd: &mut PathData, max: f64) {
    for sp in &mut pd.subpaths {
        let mut i = 0;
        while i < sp.nodes.len() {
            let n = sp.nodes.len();
            if !sp.closed && i + 1 >= n {
                break;
            }
            let (a, b) = (sp.nodes[i].p, sp.nodes[(i + 1) % n].p);
            let k = ((b - a).hypot() / max).ceil() as usize;
            // Each split leaves the rest of the segment after the new node.
            for j in (2..=k.min(64)).rev() {
                crate::geom::insert_node(sp, i, 1.0 / j as f64);
                i += 1;
            }
            i += 1;
        }
    }
}

/// Recompute a skinned shape's weights (after changing its smoothness, or
/// back to automatic after setting them by hand).
pub fn reweigh(doc: &mut Document, id: u64) {
    let all = bones(doc);
    let Some(mut s) = doc.get(id).cloned() else {
        return;
    };
    let (Some(bind), ShapeKind::Path(pd)) = (s.bind.as_deref_mut(), &s.kind) else {
        return;
    };
    bind.auto = true;
    let Some(rest) = &bind.rest else { return };
    // Weights belong to the rest pose: measured against the bones as bound.
    let bl: Vec<Bone> = bind
        .bones
        .iter()
        .map(|r| Bone {
            head: r.head,
            tail: r.tail,
            pin: false,
        })
        .collect();
    bind.weights = auto_weights(rest, &bl, bind.smooth);
    if let Some(p) = pose_path(bind, &all) {
        let _ = pd;
        s.kind = ShapeKind::Path(p);
    }
    doc.replace(s);
}

/// Set node `k`'s weight for bone slot `slot` of skinned shape `id`; the
/// others share the rest in proportion. The path keeps its rest shape.
pub fn set_weight(doc: &mut Document, id: u64, nodes: &[usize], slot: usize, w: f32) {
    let all = bones(doc);
    let Some(mut s) = doc.get(id).cloned() else {
        return;
    };
    let Some(bind) = s.bind.as_deref_mut() else {
        return;
    };
    bind.auto = false;
    let w = w.clamp(0.0, 1.0);
    for &k in nodes {
        let Some(ws) = bind.weights.get_mut(k) else {
            continue;
        };
        if slot >= ws.len() {
            continue;
        }
        let others: f32 = ws
            .iter()
            .enumerate()
            .filter(|(i, _)| *i != slot)
            .map(|(_, v)| *v)
            .sum();
        let n = ws.len();
        for (i, v) in ws.iter_mut().enumerate() {
            *v = if i == slot {
                w
            } else if others > 1e-6 {
                *v / others * (1.0 - w)
            } else {
                (1.0 - w) / (n - 1).max(1) as f32
            };
        }
    }
    if let Some(p) = pose_path(bind, &all) {
        s.kind = ShapeKind::Path(p);
    }
    doc.replace(s);
}

/// How much of bone `b` lies over a shape: the share of points along it
/// inside `area` (the shape's outline, document coordinates; a closed fill)
/// or, for open or stroke-only shapes, inside its bounds grown by `pad`.
fn coverage(b: &Bone, area: &kurbo::BezPath, filled: bool, pad: f64) -> f64 {
    use kurbo::Shape as _;
    let r = area.bounding_box().inflate(pad, pad);
    const N: usize = 32;
    let inside = (0..=N).filter(|k| {
        let p = b.head.lerp(b.tail, *k as f64 / N as f64);
        r.contains(p) && (!filled || area.contains(p))
    });
    inside.count() as f64 / (N + 1) as f64
}

/// The layers of `ids` to bind one by one: groups give their layers
/// (compounds and bound groups stay whole); bones are left out.
pub fn bind_leaves(doc: &Document, ids: &[u64]) -> Vec<u64> {
    fn walk(s: &Shape, out: &mut Vec<u64>) {
        if s.bone.is_some() || !s.visible || s.locked {
            return;
        }
        match &s.kind {
            ShapeKind::Group { children } if s.bind.is_none() => {
                children.iter().for_each(|c| walk(c, out))
            }
            _ => out.push(s.id),
        }
    }
    let mut out = Vec::new();
    for id in ids {
        if let Some(s) = doc.get(*id) {
            walk(s, &mut out);
        }
    }
    out.dedup();
    out
}

/// What a layer looks like to Auto Bind: its outline in document
/// coordinates, whether it's a closed fill, and its stroke half-width.
pub struct Outline {
    pub path: kurbo::BezPath,
    pub filled: bool,
    pub pad: f64,
}

/// Auto Bind: each layer of `art` (groups layer by layer) to the bones of
/// `rig` that lie over it — one: it follows that bone; several: it bends
/// between them; none: it follows the nearest. `outlines`: the layers'
/// outlines (of [`bind_leaves`]). Returns the layers bound.
pub fn auto_bind(
    doc: &mut Document,
    art: &[u64],
    rig: &[u64],
    outlines: &HashMap<u64, Outline>,
) -> Vec<u64> {
    let all = bones(doc);
    let rig: Vec<(u64, Bone)> = rig
        .iter()
        .filter_map(|k| all.get(k).map(|b| (*k, *b)))
        .collect();
    if rig.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    for id in bind_leaves(doc, art) {
        let Some(o) = outlines.get(&id) else { continue };
        let size = {
            use kurbo::Shape as _;
            let r = o.path.bounding_box();
            r.width().hypot(r.height())
        };
        // Over it: a fair part of the bone (or a small layer on a long bone).
        let over: Vec<u64> = rig
            .iter()
            .filter(|(_, b)| {
                let c = coverage(b, &o.path, o.filled, o.pad);
                c >= 0.15 || (c > 0.0 && size < 0.5 * b.length())
            })
            .map(|(k, _)| *k)
            .collect();
        let ok = match over.len() {
            0 => nearest(&rig, centre(doc.get(id).unwrap()))
                .is_some_and(|(b, _)| bind(doc, id, &[b], true)),
            1 => bind(doc, id, &over, true),
            _ => bind(doc, id, &over, false),
        };
        if ok {
            out.push(id);
        }
    }
    out
}

/// Stop following bones (the art stays where it is).
pub fn unbind(doc: &mut Document, id: u64) {
    if let Some(mut s) = doc.get(id).cloned() {
        s.bind = None;
        doc.replace(s);
    }
}

/// Bound shapes that follow bone `bone`.
pub fn bound_to(doc: &Document, bone: u64) -> Vec<u64> {
    bound_ids(doc)
        .into_iter()
        .filter(|id| {
            doc.get(*id)
                .and_then(|s| s.bind.as_deref())
                .is_some_and(|b| b.bones.iter().any(|r| r.id == bone))
        })
        .collect()
}

/// Drop references to bones that are gone; shapes left with none unbind.
pub fn prune(doc: &mut Document) {
    let all = bones(doc);
    for id in bound_ids(doc) {
        let Some(s) = doc.get(id) else { continue };
        let Some(b) = s.bind.as_deref() else { continue };
        if b.bones.iter().all(|r| all.contains_key(&r.id)) {
            continue;
        }
        let mut s = s.clone();
        let b = s.bind.as_deref_mut().unwrap();
        let keep: Vec<usize> = (0..b.bones.len())
            .filter(|i| all.contains_key(&b.bones[*i].id))
            .collect();
        if keep.is_empty() {
            s.bind = None;
        } else {
            b.bones = keep.iter().map(|i| b.bones[*i]).collect();
            for w in &mut b.weights {
                let mut n: Vec<f32> = keep.iter().map(|i| w[*i]).collect();
                let sum: f32 = n.iter().sum::<f32>().max(1e-6);
                n.iter_mut().for_each(|v| *v /= sum);
                *w = n;
            }
            if b.bones.len() == 1 {
                b.weights.clear();
                b.rest = None;
            }
        }
        doc.replace(s);
    }
}

// ---------------------------------------------------------------------------
// Making and posing bones
// ---------------------------------------------------------------------------

/// A new bone from `head` to `tail`, inside bone `parent` (a chain) or at
/// the top (above everything). Returns its id.
pub fn add_bone(doc: &mut Document, head: Point, tail: Point, parent: Option<u64>) -> u64 {
    let n = bones(doc).len() + 1;
    let mut s = Shape::new(ShapeKind::Group {
        children: Vec::new(),
    });
    s.name = format!("Bone {n}");
    s.fill = None;
    s.bone = Some(Bone {
        head,
        tail,
        pin: false,
    });
    let id = doc.add_shape(s);
    if let Some(p) = parent.filter(|p| doc.get(*p).is_some_and(|s| s.bone.is_some())) {
        let at = doc
            .get(p)
            .and_then(|s| s.kind.children())
            .map_or(0, |c| c.len());
        doc.move_into(id, Some(p), at);
    }
    id
}

/// Rotate bone `id` (and what's inside it: its child bones) about its head.
pub fn rotate(doc: &mut Document, id: u64, angle: f64) {
    let Some(mut s) = doc.get(id).cloned() else {
        return;
    };
    let Some(b) = s.bone else { return };
    s.apply_transform(Affine::rotate_about(angle, b.head));
    doc.replace(s);
}

/// Bones from `id` up to the root (the bone itself first), stopping after
/// a pinned one's child: a pinned bone and everything above it stays.
pub fn chain(doc: &Document, id: u64) -> Vec<u64> {
    let mut out = Vec::new();
    let mut cur = Some(id);
    while let Some(c) = cur {
        let Some(b) = doc.get(c).and_then(|s| s.bone) else {
            break;
        };
        if b.pin && c != id {
            break;
        }
        out.push(c);
        cur = doc.parent_of(c);
    }
    out
}

/// IK: turn the bones of `id`'s chain so its tail reaches `target` (as far
/// as they can), by cyclic coordinate descent. Joints turn about their
/// heads; pinned bones (and those above) stay.
pub fn reach(doc: &mut Document, id: u64, target: Point) {
    let chain = chain(doc, id);
    if chain.is_empty() {
        return;
    }
    for _ in 0..24 {
        for &j in &chain {
            let (Some(tip), Some(joint)) = (
                doc.get(id).and_then(|s| s.bone),
                doc.get(j).and_then(|s| s.bone),
            ) else {
                return;
            };
            let (a, b) = (tip.tail - joint.head, target - joint.head);
            if a.hypot() < 1e-9 || b.hypot() < 1e-9 {
                continue;
            }
            let turn = b.y.atan2(b.x) - a.y.atan2(a.x);
            let turn = (turn + std::f64::consts::PI).rem_euclid(std::f64::consts::TAU)
                - std::f64::consts::PI;
            if turn.abs() > 1e-10 {
                rotate(doc, j, turn);
            }
        }
        if doc
            .get(id)
            .and_then(|s| s.bone)
            .is_none_or(|b| (b.tail - target).hypot() < 0.05)
        {
            break;
        }
    }
}

/// Shapes changed between two documents (by id), for [`follow`].
pub fn changed_ids(before: &Document, after: &Document) -> HashSet<u64> {
    let mut out = HashSet::new();
    for id in bound_ids(after) {
        if before.get(id) != after.get(id) {
            out.insert(id);
        }
    }
    out
}

/// Skeleton settings of the window.
pub struct RigState {
    /// Bones drawn (and pickable) on the canvas.
    pub show: bool,
    /// Setting up: moving bones leaves bound art where it is (rebinding it).
    pub edit: bool,
}

impl Default for RigState {
    fn default() -> Self {
        RigState {
            show: true,
            edit: false,
        }
    }
}
