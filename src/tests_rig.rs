//! Skeletons: bones, binding, skinning, posing (FK and IK), keys.

use kurbo::{Affine, Point};

use crate::animation::{Timeline, seek, sync_edits};
use crate::document::{Document, Node, PathData, Shape, ShapeKind, SubPath};
use crate::rig;

fn near(a: Point, b: Point, tol: f64) -> bool {
    (a - b).hypot() < tol
}

/// Two bones in a row along x: (0,0)→(100,0)→(200,0).
fn arm() -> (Document, u64, u64) {
    let mut d = Document::default();
    d.animation = Some(Timeline::default());
    let upper = rig::add_bone(&mut d, Point::new(0.0, 0.0), Point::new(100.0, 0.0), None);
    let lower = rig::add_bone(
        &mut d,
        Point::new(100.0, 0.0),
        Point::new(200.0, 0.0),
        Some(upper),
    );
    (d, upper, lower)
}

/// A band along the arm: nodes at x = 0, 100, 200, above and below.
fn band(d: &mut Document) -> u64 {
    let xs = [0.0, 100.0, 200.0];
    let mut nodes: Vec<Node> = xs
        .iter()
        .map(|x| Node::corner(Point::new(*x, -10.0)))
        .collect();
    nodes.extend(xs.iter().rev().map(|x| Node::corner(Point::new(*x, 10.0))));
    d.add_shape(Shape::new(ShapeKind::Path(PathData {
        subpaths: vec![SubPath {
            nodes,
            closed: true,
        }],
    })))
}

fn nodes(d: &Document, id: u64) -> Vec<Point> {
    match &d.get(id).unwrap().kind {
        ShapeKind::Path(pd) => pd
            .subpaths
            .iter()
            .flat_map(|s| s.nodes.iter().map(|n| n.p))
            .collect(),
        _ => unreachable!(),
    }
}

/// Edit at the playhead like the window does (keys recorded, bound art follows).
fn edit(d: &mut Document, focus: &[u64], f: impl FnOnce(&mut Document)) {
    let base = d.clone();
    f(d);
    sync_edits(&base, d, true, false, focus, false);
}

/// Index of the node resting at `p`.
fn at(rest: &[Point], p: (f64, f64)) -> usize {
    rest.iter()
        .position(|q| near(*q, Point::new(p.0, p.1), 1e-6))
        .unwrap()
}

fn bone(d: &Document, id: u64) -> rig::Bone {
    d.get(id).unwrap().bone.unwrap()
}

#[test]
fn bones_turn_about_their_heads_and_children_follow() {
    let (mut d, upper, lower) = arm();
    seek(&mut d, 1.0);
    edit(&mut d, &[upper], |d| {
        rig::rotate(d, upper, std::f64::consts::FRAC_PI_2)
    });
    // y is down: a quarter turn takes +x to +y.
    assert!(near(bone(&d, upper).tail, Point::new(0.0, 100.0), 1e-6));
    assert!(
        near(bone(&d, lower).head, Point::new(0.0, 100.0), 1e-6),
        "the child came along"
    );
    assert!(near(bone(&d, lower).tail, Point::new(0.0, 200.0), 1e-6));
    // Keyed: back at rest at 0, halfway at 0.5 (on the arc about the head).
    seek(&mut d, 0.0);
    assert!(near(bone(&d, lower).tail, Point::new(200.0, 0.0), 1e-6));
    seek(&mut d, 0.5);
    let t = bone(&d, upper).tail;
    assert!(
        (t.to_vec2().hypot() - 100.0).abs() < 1e-6 && t.x > 1.0 && t.y > 1.0,
        "turning, not sliding: {t:?}"
    );
    seek(&mut d, 1.0);
    assert!(near(bone(&d, lower).tail, Point::new(0.0, 200.0), 1e-6));
}

#[test]
fn rigid_art_follows_its_bone_and_comes_back_exactly() {
    let (mut d, _upper, lower) = arm();
    let mut r = Shape::new(ShapeKind::Rect {
        w: 20.0,
        h: 20.0,
        radii: [0.0; 4],
    });
    r.transform = Affine::translate((170.0, -10.0));
    let hand = d.add_shape(r);
    assert!(rig::bind(&mut d, hand, &[lower], true));
    let rest = d.get(hand).unwrap().transform;
    seek(&mut d, 1.0);
    edit(&mut d, &[lower], |d| rig::rotate(d, lower, 1.0));
    let posed = d.get(hand).unwrap().transform;
    let want = Affine::rotate_about(1.0, Point::new(100.0, 0.0)) * rest;
    assert!(
        posed
            .as_coeffs()
            .iter()
            .zip(want.as_coeffs())
            .all(|(a, b)| (a - b).abs() < 1e-6),
        "follows the bone"
    );
    for _ in 0..5 {
        seek(&mut d, 0.3);
        seek(&mut d, 0.0);
        seek(&mut d, 1.0);
    }
    seek(&mut d, 0.0);
    let back = d.get(hand).unwrap().transform;
    assert!(
        back.as_coeffs()
            .iter()
            .zip(rest.as_coeffs())
            .all(|(a, b)| (a - b).abs() < 1e-9),
        "{back:?} vs {rest:?}"
    );
    // The bound shape isn't keyed itself: the bones place it.
    assert!(d.get(hand).unwrap().anim.is_none());
}

#[test]
fn skinned_band_bends_at_the_joint() {
    let (mut d, upper, lower) = arm();
    let id = band(&mut d);
    assert!(rig::bind(&mut d, id, &[], false));
    assert!(d.get(id).unwrap().bind.as_deref().unwrap().is_skinned());
    let rest = nodes(&d, id);
    seek(&mut d, 1.0);
    edit(&mut d, &[lower], |d| {
        rig::rotate(d, lower, std::f64::consts::FRAC_PI_2)
    });
    let posed = nodes(&d, id);
    let (shoulder, elbow, hand) = (
        at(&rest, (0.0, -10.0)),
        at(&rest, (100.0, -10.0)),
        at(&rest, (200.0, -10.0)),
    );
    assert!(rest.len() > 6, "nodes added along the band to bend at");
    // The far end follows the lower bone (almost) fully: about its head.
    let far =
        Affine::rotate_about(std::f64::consts::FRAC_PI_2, Point::new(100.0, 0.0)) * rest[hand];
    assert!(near(posed[hand], far, 1.0), "{:?} vs {far:?}", posed[hand]);
    // The shoulder end stays with the upper bone.
    assert!(near(posed[shoulder], rest[shoulder], 1.0));
    // The elbow node is between: moved, but less than the far end.
    let (e0, e1) = (rest[elbow], posed[elbow]);
    assert!((e1 - e0).hypot() > 0.5 && (e1 - e0).hypot() < (posed[hand] - rest[hand]).hypot());
    // Scrubbing back and forth brings back the rest exactly (no drift).
    for t in [0.2, 0.7, 0.0, 1.0, 0.4] {
        seek(&mut d, t);
    }
    seek(&mut d, 0.0);
    let dev = nodes(&d, id)
        .iter()
        .zip(&rest)
        .map(|(a, b)| (*a - *b).hypot())
        .fold(0.0, f64::max);
    assert!(
        dev < 1e-9,
        "drifted {dev}: {:?} vs {rest:?}; rest {:?}",
        nodes(&d, id),
        d.get(id).unwrap().bind.as_deref().unwrap().rest
    );
    let _ = upper;
}

#[test]
fn edits_while_posed_survive_posing() {
    let (mut d, _, lower) = arm();
    let id = band(&mut d);
    rig::bind(&mut d, id, &[], false);
    seek(&mut d, 1.0);
    edit(&mut d, &[lower], |d| rig::rotate(d, lower, 0.8));
    // Pull the far top node out by 15 px where it is now.
    let k = at(
        d.get(id)
            .unwrap()
            .bind
            .as_deref()
            .unwrap()
            .rest
            .as_ref()
            .map(|pd| pd.subpaths[0].nodes.iter().map(|n| n.p).collect::<Vec<_>>())
            .as_deref()
            .unwrap(),
        (200.0, -10.0),
    );
    let before = nodes(&d, id)[k];
    edit(&mut d, &[id], |d| {
        let mut s = d.get(id).unwrap().clone();
        if let ShapeKind::Path(pd) = &mut s.kind {
            pd.subpaths[0].nodes[k].p.x += 15.0;
        }
        d.replace(s);
    });
    seek(&mut d, 0.0);
    seek(&mut d, 1.0);
    assert!(
        near(nodes(&d, id)[k], before + kurbo::Vec2::new(15.0, 0.0), 1e-6),
        "kept at {:?}",
        nodes(&d, id)[k]
    );
}

#[test]
fn static_posing_moves_bound_art_without_keys() {
    let (mut d, upper, _) = arm();
    d.animation = None;
    let id = band(&mut d);
    rig::bind(&mut d, id, &[], false);
    let rest = nodes(&d, id);
    edit(&mut d, &[upper], |d| rig::rotate(d, upper, 0.5));
    assert!(
        !near(nodes(&d, id)[2], rest[2], 1.0),
        "posing a still picture bends it too"
    );
    assert!(d.get(upper).unwrap().anim.is_none());
}

#[test]
fn edit_bind_pose_leaves_art_in_place() {
    let (mut d, upper, _) = arm();
    d.animation = None;
    let id = band(&mut d);
    rig::bind(&mut d, id, &[], false);
    let rest = nodes(&d, id);
    let base = d.clone();
    rig::rotate(&mut d, upper, 0.5);
    sync_edits(&base, &mut d, false, false, &[upper], true);
    assert_eq!(nodes(&d, id), rest, "setting up bones doesn't bend the art");
    // From the new bind pose, turning back bends it the other way.
    edit(&mut d, &[upper], |d| rig::rotate(d, upper, -0.5));
    assert!(!near(nodes(&d, id)[2], rest[2], 1.0));
}

#[test]
fn ik_reaches_and_pins_hold() {
    let (mut d, upper, lower) = arm();
    let target = Point::new(120.0, 90.0);
    rig::reach(&mut d, lower, target);
    assert!(
        near(bone(&d, lower).tail, target, 0.5),
        "{:?}",
        bone(&d, lower).tail
    );
    assert!(
        near(bone(&d, upper).head, Point::new(0.0, 0.0), 1e-9),
        "the root's head stays"
    );
    assert!(
        (bone(&d, upper).length() - 100.0).abs() < 1e-6
            && (bone(&d, lower).length() - 100.0).abs() < 1e-6,
        "lengths kept"
    );
    // Pinned upper bone: only the lower one turns.
    let (mut d, upper, lower) = arm();
    d.get_mut(upper).unwrap().bone.as_mut().unwrap().pin = true;
    rig::reach(&mut d, lower, Point::new(150.0, 80.0));
    assert!(
        near(bone(&d, upper).tail, Point::new(100.0, 0.0), 1e-9),
        "the pinned bone stays"
    );
    let t = bone(&d, lower).tail;
    assert!(
        ((t - Point::new(100.0, 0.0)).atan2()
            - (Point::new(150.0, 80.0) - Point::new(100.0, 0.0)).atan2())
        .abs()
            < 1e-6,
        "the lower bone points at the target"
    );
}

#[test]
fn bones_survive_losing_children_and_deleting_unbinds() {
    let (mut d, upper, lower) = arm();
    let id = band(&mut d);
    rig::bind(&mut d, id, &[], false);
    let base = d.clone();
    d.remove(lower);
    assert!(d.get(upper).is_some(), "an empty bone stays");
    sync_edits(&base, &mut d, false, false, &[], false);
    let b = d.get(id).unwrap().bind.as_deref().cloned();
    assert!(
        b.as_ref()
            .is_some_and(|b| b.bones.len() == 1 && !b.is_skinned()),
        "left with one bone: rigid to it"
    );
    let base = d.clone();
    d.remove(upper);
    sync_edits(&base, &mut d, false, false, &[], false);
    assert!(d.get(id).unwrap().bind.is_none());
}

#[test]
fn rig_round_trips_through_the_file() {
    let (mut d, upper, lower) = arm();
    let id = band(&mut d);
    rig::bind(&mut d, id, &[], false);
    d.get_mut(upper).unwrap().bone.as_mut().unwrap().pin = true;
    let bytes = crate::io::native::encode(
        &d,
        None,
        crate::io::native::SaveOptions {
            backup: false,
            preview: false,
        },
    )
    .unwrap();
    let back = crate::io::native::decode(&bytes).unwrap();
    assert_eq!(back.get(upper).unwrap().bone, d.get(upper).unwrap().bone);
    assert_eq!(back.parent_of(lower), Some(upper));
    let (a, b) = (
        back.get(id).unwrap().bind.as_deref().unwrap(),
        d.get(id).unwrap().bind.as_deref().unwrap(),
    );
    assert_eq!((&a.bones, &a.weights), (&b.bones, &b.weights));
    let pts = |b: &rig::Bind| {
        b.rest.as_ref().unwrap().subpaths[0]
            .nodes
            .iter()
            .map(|n| n.p)
            .collect::<Vec<_>>()
    };
    assert!(pts(a).iter().zip(pts(b)).all(|(p, q)| near(*p, q, 1e-9)));
}

#[test]
fn export_frames_pose_the_art() {
    let (mut d, _, lower) = arm();
    let id = band(&mut d);
    rig::bind(&mut d, id, &[], false);
    seek(&mut d, 1.0);
    edit(&mut d, &[lower], |d| rig::rotate(d, lower, 1.2));
    let shown = nodes(&d, id);
    seek(&mut d, 0.0);
    let f = crate::animation::frame(&d, 1.0);
    assert!(
        nodes(&f, id)
            .iter()
            .zip(&shown)
            .all(|(a, b)| near(*a, *b, 1e-9)),
        "an exported frame is what the canvas showed"
    );
}

/// A small rigged arm for screenshots: /tmp/mtzd-rig.mvec (a skinned band
/// over two bones, a rigid hand, the elbow keyed to bend over 1 s).
#[test]
#[ignore]
fn write_rig_demo() {
    let (mut d, upper, lower) = arm();
    let place = Affine::translate((400.0, 450.0)) * Affine::scale(3.0);
    let mut s = d.get(upper).unwrap().clone();
    s.apply_transform(place);
    d.replace(s);
    let id = band(&mut d);
    let mut s = d.get(id).unwrap().clone();
    s.apply_transform(place);
    s.fill = Some(crate::document::Paint::Solid(
        crate::document::Rgba::from_hex("#E8A87C").unwrap(),
    ));
    s.name = "Arm".into();
    d.replace(s);
    let mut h = Shape::new(ShapeKind::Ellipse { w: 40.0, h: 40.0 });
    h.transform = place * Affine::translate((185.0, -20.0));
    h.fill = Some(crate::document::Paint::Solid(
        crate::document::Rgba::from_hex("#C38D6A").unwrap(),
    ));
    h.name = "Hand".into();
    let hand = d.add_shape(h);
    rig::bind(&mut d, id, &[], false);
    rig::bind(&mut d, hand, &[lower], true);
    seek(&mut d, 1.0);
    edit(&mut d, &[lower], |d| rig::rotate(d, lower, -1.1));
    seek(&mut d, 0.0);
    crate::io::native::save(
        &d,
        std::path::Path::new("/tmp/mtzd-rig.mvec"),
        None,
        crate::io::native::SaveOptions {
            backup: false,
            preview: false,
        },
    )
    .unwrap();
}

#[test]
fn undo_after_posing_puts_bones_and_art_back_together() {
    let mut app = crate::app::App::new(egui::Context::default(), None);
    let upper = rig::add_bone(
        &mut app.doc,
        Point::new(0.0, 0.0),
        Point::new(100.0, 0.0),
        None,
    );
    let lower = rig::add_bone(
        &mut app.doc,
        Point::new(100.0, 0.0),
        Point::new(200.0, 0.0),
        Some(upper),
    );
    let id = band(&mut app.doc);
    rig::bind(&mut app.doc, id, &[], false);
    app.anim_sync();
    let rest = nodes(&app.doc, id);
    app.checkpoint("");
    rig::rotate(&mut app.doc, lower, 1.0);
    app.anim_sync();
    assert_ne!(nodes(&app.doc, id), rest, "the art bent");
    app.undo();
    app.anim_sync();
    app.anim_sync();
    assert!(
        nodes(&app.doc, id)
            .iter()
            .zip(&rest)
            .all(|(a, b)| near(*a, *b, 1e-9)),
        "no second move after undo"
    );
    assert!(near(
        bone(&app.doc, lower).tail,
        Point::new(200.0, 0.0),
        1e-9
    ));
}

#[test]
fn animated_exports_carry_the_bend_and_no_bones() {
    use crate::io::export::{Format, Options, export};
    let (mut d, _, lower) = arm();
    d.set_size(240.0, 120.0);
    d.animation = Some(Timeline {
        duration: 1.0,
        fps: 6.0,
        ..Default::default()
    });
    let id = band(&mut d);
    let mut s = d.get(id).unwrap().clone();
    s.apply_transform(Affine::translate((20.0, 50.0)));
    d.replace(s);
    let upper = d.parent_of(lower).unwrap();
    let mut b = d.get(upper).unwrap().clone();
    b.apply_transform(Affine::translate((20.0, 50.0)));
    d.replace(b);
    rig::bind(&mut d, id, &[], false);
    seek(&mut d, 1.0);
    edit(&mut d, &[lower], |d| rig::rotate(d, lower, 1.0));
    seek(&mut d, 0.0);
    let ab = d.primary().id;
    let mut fonts = crate::fonts::FontManager::new(egui::Context::default());
    let dir = std::env::temp_dir().join(format!("mtzd-rig-export-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let lottie = dir.join("arm.json");
    export(
        &d,
        &[],
        ab,
        &Options {
            format: Format::Lottie,
            ..Default::default()
        },
        &lottie,
        &mut fonts,
    )
    .unwrap();
    let j: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&lottie).unwrap()).unwrap();
    let text = j.to_string();
    assert!(!text.contains("Bone"), "bones aren't exported");
    // The band's outline is animated (path keys).
    assert!(
        text.contains("\"Arm\"") || text.contains("\"Path\""),
        "{}",
        &text[..text.len().min(400)]
    );
    assert!(
        text.contains("\"ks\":{\"a\":1"),
        "the bending path is keyed"
    );
    let svg = dir.join("arm.svg");
    export(
        &d,
        &[],
        ab,
        &Options {
            format: Format::Svg,
            ..Default::default()
        },
        &svg,
        &mut fonts,
    )
    .unwrap();
    let s = std::fs::read_to_string(&svg).unwrap();
    assert!(s.contains("@keyframes") && !s.contains("Bone"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn binding_to_a_root_bone_takes_its_chain() {
    let (mut d, upper, lower) = arm();
    let id = band(&mut d);
    let chain = rig::with_children(&d, &[upper]);
    assert_eq!(chain.len(), 2);
    assert!(chain.contains(&lower));
    assert!(rig::bind(&mut d, id, &chain, false));
    assert!(
        d.get(id).unwrap().bind.as_deref().unwrap().is_skinned(),
        "bends at the joint, not rigid to the root"
    );
}

fn weights(d: &Document, id: u64) -> Vec<Vec<f32>> {
    d.get(id).unwrap().bind.as_deref().unwrap().weights.clone()
}

/// Set the skeleton up differently (Edit bind pose): automatic weights are
/// worked out again, hand-set ones stay.
#[test]
fn automatic_weights_follow_the_bind_pose_and_hand_set_ones_stay() {
    let (mut d, _upper, lower) = arm();
    let id = band(&mut d);
    assert!(rig::bind(&mut d, id, &[], false));
    assert!(d.get(id).unwrap().bind.as_deref().unwrap().auto);
    let before = weights(&d, id);
    // Elbow moved left in setup: nodes near x = 60 lean on the lower bone now.
    let base = d.clone();
    d.get_mut(lower)
        .unwrap()
        .apply_transform(Affine::translate((-40.0, 0.0)));
    let up = rig::bones(&d)[&_upper];
    let mut s = d.get(_upper).unwrap().clone();
    s.bone = Some(rig::Bone {
        tail: Point::new(60.0, 0.0),
        ..up
    });
    d.replace(s);
    sync_edits(&base, &mut d, false, false, &[lower], true);
    let after = weights(&d, id);
    assert_ne!(before, after, "automatic weights follow the new bind pose");
    let all: Vec<Point> = nodes(&d, id);
    let k = all
        .iter()
        .position(|p| (p.x - 100.0).abs() < 2.0 && p.y < 0.0)
        .unwrap();
    let slot = d
        .get(id)
        .unwrap()
        .bind
        .as_deref()
        .unwrap()
        .bones
        .iter()
        .position(|r| r.id == lower)
        .unwrap();
    assert!(after[k][slot] > 0.6, "{:?}", after[k]);

    // By hand: off, and kept through the next setup change.
    rig::set_weight(&mut d, id, &[0], slot, 0.25);
    assert!(!d.get(id).unwrap().bind.as_deref().unwrap().auto);
    let manual = weights(&d, id);
    let base = d.clone();
    d.get_mut(lower)
        .unwrap()
        .apply_transform(Affine::translate((30.0, 0.0)));
    sync_edits(&base, &mut d, false, false, &[lower], true);
    assert_eq!(weights(&d, id), manual);
    // Back to automatic.
    rig::reweigh(&mut d, id);
    assert!(d.get(id).unwrap().bind.as_deref().unwrap().auto);
    assert_ne!(weights(&d, id), manual);
}

fn rect(d: &mut Document, x: f64, y: f64, w: f64, h: f64) -> u64 {
    let mut r = Shape::new(ShapeKind::Rect {
        w,
        h,
        radii: [0.0; 4],
    });
    r.transform = Affine::translate((x, y));
    d.add_shape(r)
}

/// Select the rig and the art, Auto Bind: each layer follows the bones over it.
#[test]
fn auto_bind_binds_each_layer_to_the_bones_over_it() {
    let mut app = crate::app::App::new(egui::Context::default(), None);
    let up = rig::add_bone(
        &mut app.doc,
        Point::new(0.0, 0.0),
        Point::new(100.0, 0.0),
        None,
    );
    let low = rig::add_bone(
        &mut app.doc,
        Point::new(100.0, 0.0),
        Point::new(200.0, 0.0),
        Some(up),
    );
    let arm = band(&mut app.doc);
    let sleeve = rect(&mut app.doc, 10.0, -15.0, 60.0, 30.0);
    let far = rect(&mut app.doc, 180.0, 200.0, 20.0, 20.0);
    // A group: its layers bind one by one.
    let (g1, g2) = (
        rect(&mut app.doc, 20.0, -5.0, 20.0, 10.0),
        rect(&mut app.doc, 150.0, -5.0, 20.0, 10.0),
    );
    app.selection = vec![g1, g2];
    app.group_selection();
    let group = app.selection[0];
    app.anim_sync();
    // The root bone stands for its chain.
    app.selection = vec![up, arm, sleeve, far, group];
    app.auto_bind_selection();
    let bind = |app: &crate::app::App, id: u64| {
        app.doc
            .get(id)
            .unwrap()
            .bind
            .as_deref()
            .cloned()
            .unwrap_or_else(|| panic!("{id} unbound"))
    };
    let ids = |b: &rig::Bind| b.bones.iter().map(|r| r.id).collect::<Vec<_>>();
    let a = bind(&app, arm);
    assert!(
        a.is_skinned() && ids(&a).contains(&up) && ids(&a).contains(&low),
        "the arm bends: {a:?}"
    );
    let sl = bind(&app, sleeve);
    assert!(
        !sl.is_skinned() && ids(&sl) == [up],
        "the sleeve follows the upper arm: {sl:?}"
    );
    assert_eq!(
        ids(&bind(&app, far)),
        [low],
        "nothing over it: the nearest bone"
    );
    assert_eq!(ids(&bind(&app, g1)), [up]);
    assert_eq!(ids(&bind(&app, g2)), [low]);
    assert!(app.doc.get(group).unwrap().bind.is_none());
    // One undo step.
    app.undo();
    assert!(
        [arm, sleeve, far, g1, g2]
            .iter()
            .all(|id| app.doc.get(*id).unwrap().bind.is_none())
    );
}
