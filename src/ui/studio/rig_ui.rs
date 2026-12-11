//! Design tab sections for skeletons: the Bone tool's options, a selected
//! bone (length, angle, pin), bound art (bones, smoothness, unbind) and the
//! weights of selected nodes of a skinned path.

use egui::{RichText, Ui, vec2};
use egui_phosphor::regular as icon;

use super::super::theme::{self, TEXT_DIM, TEXT_FAINT};
use super::super::widgets::{self, Num};
use crate::app::{App, Tool};
use crate::commands::Cmd;
use crate::document::ShapeKind;
use crate::rig;

fn hint(ui: &mut Ui, text: &str) {
    ui.add(egui::Label::new(RichText::new(text).size(theme::FONT_SM).color(TEXT_FAINT)).wrap());
}

fn toggle_row(ui: &mut Ui, on: &mut bool, glyph: &str, label: &str, tip: &str) -> bool {
    let mut changed = false;
    ui.horizontal(|ui| {
        changed =
            widgets::tip_long(widgets::icon_toggle(ui, on, glyph), label, None, tip).changed();
        ui.label(RichText::new(label).size(theme::FONT_MD).color(TEXT_DIM));
    });
    changed
}

/// Bone tool options.
pub fn tool_ui(app: &mut App, ui: &mut Ui) {
    widgets::section_icon(
        ui,
        "tool_bone",
        icon::BONE,
        "Bones",
        |_| {},
        |ui| {
            toggle_row(
                ui,
                &mut app.rig.show,
                icon::EYE,
                "Show bones",
                "Draw the skeleton over the artwork (other tools too)",
            );
            toggle_row(
                ui,
                &mut app.rig.edit,
                icon::WRENCH,
                "Edit bind pose",
                "Move and turn bones without moving the art bound to them: set the skeleton up over the drawing. Turn off to pose",
            );
            ui.add_space(2.0);
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = vec2(4.0, 4.0);
                for c in [Cmd::AutoBind, Cmd::BindBones, Cmd::BindRigid, Cmd::Unbind] {
                    super::super::toolbar::cmd_button(ui, app, c);
                }
            });
            hint(
                ui,
                "Drag to draw a bone, from a bone's tail to chain the next. Then select the rig and the artwork and Auto Bind (right-click): each layer follows the bones lying over it, bending where there are several.",
            );
        },
    );
}

/// Sections for the selection: a bone, bound art, node weights.
pub fn sections(app: &mut App, ui: &mut Ui) {
    let one = (app.selection.len() == 1).then(|| app.selection[0]);
    if let Some(id) = one
        && app.doc.get(id).is_some_and(|s| s.bone.is_some())
    {
        bone_section(app, ui, id);
    }
    if let Some(id) = app
        .selection
        .iter()
        .copied()
        .find(|id| app.doc.get(*id).is_some_and(|s| s.bind.is_some()))
    {
        bind_section(app, ui, id);
    }
}

fn bone_section(app: &mut App, ui: &mut Ui, id: u64) {
    let Some(b) = app.doc.get(id).and_then(|s| s.bone) else {
        return;
    };
    widgets::section_icon(
        ui,
        "bone",
        icon::BONE,
        "Bone",
        |_| {},
        |ui| {
            let w = (ui.available_width() - 4.0) / 2.0;
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                let mut len = b.length();
                if widgets::tip(
                    widgets::num_field(
                        ui,
                        "L",
                        &mut len,
                        Num::px().range(0.5, 100000.0).speed(0.5),
                        w,
                    ),
                    "Length: the children move with the tail",
                    None,
                )
                .changed()
                {
                    app.checkpoint("bone-length");
                    set_length(app, id, len);
                }
                let mut deg = b.angle().to_degrees();
                if widgets::tip(
                    widgets::num_field(
                        ui,
                        icon::ARROW_CLOCKWISE,
                        &mut deg,
                        Num::default().suffix("°").speed(0.5).decimals(1),
                        w,
                    ),
                    "Angle: turns the bone (and its children) about its head",
                    None,
                )
                .changed()
                {
                    app.checkpoint("bone-angle");
                    rig::rotate(&mut app.doc, id, deg.to_radians() - b.angle());
                }
            });
            let mut pin = b.pin;
            if toggle_row(
                ui,
                &mut pin,
                icon::PUSH_PIN,
                "Pin (IK)",
                "Dragging a bone further down the chain by its tail doesn't move this one: keeps a foot or a shoulder in place",
            ) {
                app.checkpoint("");
                if let Some(b) = app.doc.get_mut(id).and_then(|s| s.bone.as_mut()) {
                    b.pin = pin;
                }
            }
            let bound = rig::bound_to(&app.doc, id);
            ui.horizontal(|ui| {
                let text = match bound.len() {
                    0 => "No art follows this bone".to_string(),
                    1 => "1 layer follows this bone".to_string(),
                    n => format!("{n} layers follow this bone"),
                };
                ui.label(RichText::new(text).size(theme::FONT_SM).color(TEXT_FAINT));
                if !bound.is_empty() && ui.small_button("Select").clicked() {
                    app.selection = bound.clone();
                }
            });
        },
    );
}

/// Length of bone `id`, moving what hangs off its tail along.
fn set_length(app: &mut App, id: u64, len: f64) {
    let Some(mut s) = app.doc.get(id).cloned() else {
        return;
    };
    let Some(b) = s.bone else { return };
    let d = b.tail - b.head;
    let dir = if d.hypot() > 1e-9 {
        d / d.hypot()
    } else {
        kurbo::Vec2::new(1.0, 0.0)
    };
    let tail = b.head + dir * len;
    let shift = kurbo::Affine::translate(tail - b.tail);
    if let Some(children) = s.kind.children_mut() {
        for c in children {
            c.apply_transform(shift);
        }
    }
    if let Some(bone) = &mut s.bone {
        bone.tail = tail;
    }
    app.doc.replace(s);
}

fn bind_section(app: &mut App, ui: &mut Ui, id: u64) {
    let Some(bind) = app.doc.get(id).and_then(|s| s.bind.as_deref()).cloned() else {
        return;
    };
    let name = |app: &App, b: u64| {
        app.doc
            .get(b)
            .map_or("(deleted bone)".to_string(), |s| s.name.clone())
    };
    widgets::section_icon(
        ui,
        "bind",
        icon::BONE,
        "Bound to bones",
        |_| {},
        |ui| {
            if bind.is_skinned() {
                let names: Vec<String> = bind.bones.iter().map(|r| name(app, r.id)).collect();
                hint(ui, &format!("Bends between {}", names.join(", ")));
                let mut auto = bind.auto;
                if toggle_row(
                    ui,
                    &mut auto,
                    icon::MAGIC_WAND,
                    "Automatic weights",
                    "Work out how much each node follows each bone from how near it is, again whenever the bind pose changes. Setting a weight by hand turns this off",
                ) {
                    app.set_auto_weights(auto);
                }
                // Smoothness shapes the automatic weights only.
                ui.add_enabled_ui(bind.auto, |ui| {
                    let mut pct = bind.smooth * 100.0;
                    if widgets::slider_row(ui, "Smoothness", &mut pct, 0.0..=100.0, "%") {
                        let smooth = pct / 100.0;
                        app.checkpoint("bind-smooth");
                        if let Some(b) = app.doc.get_mut(id).and_then(|s| s.bind.as_deref_mut()) {
                            b.smooth = smooth;
                        }
                        rig::reweigh(&mut app.doc, id);
                    }
                });
                weights_ui(app, ui, id, &bind);
            } else if let Some(r) = bind.bones.first() {
                hint(ui, &format!("Follows {} rigidly", name(app, r.id)));
            }
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                if widgets::flat_button(ui, Some(icon::LINK_BREAK), "Unbind", true).clicked() {
                    app.unbind_selection();
                }
                if bind.bones.len() == 1
                    && matches!(app.doc.get(id).map(|s| &s.kind), Some(ShapeKind::Path(_)))
                    && rig::bones(&app.doc).len() > 1
                {
                    let r = widgets::flat_button(ui, Some(icon::BONE), "Bend", true);
                    if widgets::tip(
                        r,
                        "Bind again to every bone, bending between those it lies along",
                        None,
                    )
                    .clicked()
                    {
                        app.anim_sync();
                        app.checkpoint("");
                        rig::bind(&mut app.doc, id, &[], false);
                        app.anim.rebase();
                    }
                }
            });
        },
    );
}

/// Node tool on a skinned path: how much the selected nodes follow each bone.
fn weights_ui(app: &mut App, ui: &mut Ui, id: u64, bind: &rig::Bind) {
    if app.tool != Tool::Node {
        hint(
            ui,
            "Node tool: select nodes to set how much they follow each bone.",
        );
        return;
    }
    let Some(ShapeKind::Path(pd)) = app.doc.get(id).map(|s| &s.kind) else {
        return;
    };
    let starts: Vec<usize> = pd
        .subpaths
        .iter()
        .scan(0, |acc, sp| {
            let s = *acc;
            *acc += sp.nodes.len();
            Some(s)
        })
        .collect();
    let nodes: Vec<usize> = app
        .node_sel
        .iter()
        .filter(|(sid, ..)| *sid == id)
        .filter_map(|(_, si, ni)| starts.get(*si).map(|s| s + ni))
        .collect();
    if nodes.is_empty() {
        hint(ui, "Select nodes to set their weights.");
        return;
    }
    ui.label(
        RichText::new(format!(
            "Weights of {} node{}",
            nodes.len(),
            if nodes.len() == 1 { "" } else { "s" }
        ))
        .size(theme::FONT_SM)
        .color(TEXT_DIM),
    );
    if bind.auto {
        hint(
            ui,
            "Setting one keeps these weights as they are (automatic weights off).",
        );
    }
    for (slot, r) in bind.bones.iter().enumerate() {
        let avg = nodes
            .iter()
            .filter_map(|k| bind.weights.get(*k)?.get(slot))
            .sum::<f32>()
            / nodes.len() as f32;
        let mut pct = avg * 100.0;
        let label = app
            .doc
            .get(r.id)
            .map_or("?".to_string(), |s| s.name.clone());
        if widgets::slider_row(ui, &label, &mut pct, 0.0..=100.0, "%") {
            app.checkpoint("bone-weight");
            rig::set_weight(&mut app.doc, id, &nodes, slot, pct / 100.0);
        }
    }
}
