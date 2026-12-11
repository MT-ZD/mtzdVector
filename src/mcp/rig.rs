//! The `rig` tool: skeletons for agents (make bones, bind art, pose).

use serde_json::{Value as Json, json};

use super::tools::{num_arg, point_arg};
use crate::app::App;
use crate::rig;

fn bone_json(app: &App, id: u64) -> Json {
    let Some(s) = app.doc.get(id) else {
        return json!(null);
    };
    let Some(b) = s.bone else { return json!(null) };
    let r = |v: f64| (v * 100.0).round() / 100.0;
    json!({
        "id": id,
        "name": s.name,
        "head": [r(b.head.x), r(b.head.y)],
        "tail": [r(b.tail.x), r(b.tail.y)],
        "angle": r(b.angle().to_degrees()),
        "length": r(b.length()),
        "parent": app.doc.parent_of(id).filter(|p| app.doc.get(*p).is_some_and(|s| s.bone.is_some())),
        "pin": b.pin,
        "bound": rig::bound_to(&app.doc, id),
    })
}

fn bone_id(app: &App, v: Option<&Json>, what: &str) -> Result<u64, String> {
    let id = v
        .and_then(|v| v.as_u64())
        .ok_or(format!("{what}: a bone id"))?;
    app.doc
        .get(id)
        .filter(|s| s.bone.is_some())
        .ok_or(format!("{id} is not a bone"))?;
    Ok(id)
}

pub fn rig(app: &mut App, args: &Json) -> Result<Json, String> {
    let action = args
        .get("action")
        .and_then(|v| v.as_str())
        .unwrap_or("list");
    match action {
        "list" => {
            let mut ids: Vec<u64> = rig::bones(&app.doc).into_keys().collect();
            ids.sort_by_key(|id| app.doc.order_key(*id));
            Ok(json!({"bones": ids.iter().map(|id| bone_json(app, *id)).collect::<Vec<_>>()}))
        }
        "add_bone" | "add_bones" => {
            // One bone, or a chain: points [[x, y], …] make bones end to end.
            let chain: Vec<kurbo::Point> = match args.get("points").and_then(|v| v.as_array()) {
                Some(a) => a
                    .iter()
                    .filter_map(|p| {
                        Some(kurbo::Point::new(p.get(0)?.as_f64()?, p.get(1)?.as_f64()?))
                    })
                    .collect(),
                None => vec![
                    point_arg(args, "head").ok_or("head [x, y] (or points)")?,
                    point_arg(args, "tail").ok_or("tail [x, y]")?,
                ],
            };
            if chain.len() < 2 {
                return Err("a bone needs two points".into());
            }
            let mut parent = match args.get("parent") {
                Some(v) => Some(bone_id(app, Some(v), "parent")?),
                None => None,
            };
            app.anim_sync();
            app.checkpoint("");
            let mut made = Vec::new();
            for w in chain.windows(2) {
                if (w[1] - w[0]).hypot() < 1e-6 {
                    return Err("a bone needs a length".into());
                }
                let id = rig::add_bone(&mut app.doc, w[0], w[1], parent);
                let name = args
                    .get("names")
                    .and_then(|v| v.as_array())
                    .and_then(|a| a.get(made.len()))
                    .and_then(|v| v.as_str())
                    .or(args
                        .get("name")
                        .and_then(|v| v.as_str())
                        .filter(|_| chain.len() == 2));
                if let (Some(name), Some(s)) = (name, app.doc.get_mut(id)) {
                    s.name = name.to_string();
                }
                made.push(id);
                parent = Some(id);
            }
            app.anim.rebase();
            Ok(json!({"bones": made.iter().map(|id| bone_json(app, *id)).collect::<Vec<_>>()}))
        }
        "bind" => {
            let ids = super::tools::ids_arg(args);
            if ids.is_empty() {
                return Err("ids: the artwork to bind".into());
            }
            super::tools::existing(app, &ids)?;
            let bones: Vec<u64> = args
                .get("bones")
                .and_then(|v| v.as_array())
                .map(|a| a.iter().filter_map(|v| v.as_u64()).collect())
                .unwrap_or_default();
            for b in &bones {
                bone_id(app, Some(&json!(b)), "bones")?;
            }
            let rigid = args.get("rigid").and_then(|v| v.as_bool()).unwrap_or(false);
            app.anim_sync();
            app.checkpoint("");
            let mut out = Vec::new();
            for id in ids {
                let ok = rig::bind(&mut app.doc, id, &bones, rigid);
                let b = app.doc.get(id).and_then(|s| s.bind.as_deref());
                out.push(json!({
                    "id": id,
                    "bound": ok,
                    "mode": b.map(|b| if b.is_skinned() { "bends" } else { "rigid" }),
                    "bones": b.map(|b| b.bones.iter().map(|r| r.id).collect::<Vec<_>>()),
                }));
            }
            app.anim.rebase();
            Ok(json!({"bound": out}))
        }
        "unbind" => {
            let ids = super::tools::ids_arg(args);
            super::tools::existing(app, &ids)?;
            app.anim_sync();
            app.checkpoint("");
            for id in &ids {
                rig::unbind(&mut app.doc, *id);
            }
            app.anim.rebase();
            Ok(json!({"unbound": ids}))
        }
        "pose" => {
            // Angles (absolute, degrees) and / or IK reaches, at time t
            // (keyed) or now (a still pose, keyed if already animated).
            let t = num_arg(args, "t");
            if let Some(t) = t {
                if t < 0.0 {
                    return Err("t is seconds from the start".into());
                }
                app.anim_seek(t);
                if let Some(tl) = &mut app.doc.animation
                    && tl.duration < t
                {
                    tl.duration = t;
                }
            } else {
                app.anim_sync();
            }
            let base = app.doc.clone();
            app.checkpoint("");
            let mut moved = Vec::new();
            for a in args
                .get("angles")
                .and_then(|v| v.as_array())
                .into_iter()
                .flatten()
            {
                let id = bone_id(app, a.get("id"), "angles[].id")?;
                let deg = a
                    .get("angle")
                    .and_then(|v| v.as_f64())
                    .ok_or("angles[].angle (degrees, 0 = pointing right, clockwise)")?;
                let b = app.doc.get(id).and_then(|s| s.bone).unwrap();
                rig::rotate(&mut app.doc, id, deg.to_radians() - b.angle());
                moved.push(id);
            }
            for r in args
                .get("reach")
                .and_then(|v| v.as_array())
                .into_iter()
                .flatten()
            {
                let id = bone_id(app, r.get("id"), "reach[].id")?;
                let to = r
                    .get("to")
                    .and_then(|p| Some(kurbo::Point::new(p.get(0)?.as_f64()?, p.get(1)?.as_f64()?)))
                    .ok_or("reach[].to [x, y]")?;
                rig::reach(&mut app.doc, id, to);
                moved.extend(rig::chain(&app.doc, id));
            }
            if moved.is_empty() {
                return Err("pass angles: [{id, angle}] and / or reach: [{id, to: [x, y]}]".into());
            }
            // At a time: key every bone that moved.
            let record = t.is_some();
            if record && app.doc.animation.is_none() {
                app.doc.animation = Some(Default::default());
            }
            crate::animation::sync_edits(&base, &mut app.doc, record, false, &moved, false);
            app.anim.rebase();
            moved.sort();
            moved.dedup();
            Ok(json!({"bones": moved.iter().map(|id| bone_json(app, *id)).collect::<Vec<_>>()}))
        }
        "set" => {
            let id = bone_id(app, args.get("id"), "id")?;
            app.anim_sync();
            app.checkpoint("");
            if let Some(pin) = args.get("pin").and_then(|v| v.as_bool())
                && let Some(b) = app.doc.get_mut(id).and_then(|s| s.bone.as_mut())
            {
                b.pin = pin;
            }
            if let Some(s) = args.get("smooth").and_then(|v| v.as_f64()) {
                for sid in rig::bound_to(&app.doc, id) {
                    if let Some(b) = app.doc.get_mut(sid).and_then(|s| s.bind.as_deref_mut()) {
                        b.smooth = s.clamp(0.0, 1.0) as f32;
                    }
                    rig::reweigh(&mut app.doc, sid);
                }
            }
            app.anim.rebase();
            Ok(bone_json(app, id))
        }
        other => Err(format!(
            "unknown action `{other}` (list, add_bone, bind, unbind, pose, set)"
        )),
    }
}
