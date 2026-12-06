//! Preferences: a window with a category sidebar and, on the right, the
//! category's settings in titled cards (a title and a description on the
//! left of each row, its control on the right).

use egui::{Color32, RichText, Ui};
use egui_phosphor::regular as icon;

use super::theme::{self, ACCENT, TEXT, TEXT_DIM};
use super::widgets;
use crate::app::App;

const W: f32 = 780.0;
const H: f32 = 540.0;
const NAV_W: f32 = 196.0;
/// Space for a row's title and description; the control gets the rest.
const TEXT_SHARE: f32 = 0.56;

#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub enum Page {
    #[default]
    General,
    Interface,
    Editing,
    Text,
    Agents,
    Plugins,
}

impl Page {
    const ALL: [Page; 6] = [Page::General, Page::Interface, Page::Editing, Page::Text, Page::Agents, Page::Plugins];

    fn label(self) -> &'static str {
        match self {
            Page::General => "General",
            Page::Interface => "Interface",
            Page::Editing => "Editing",
            Page::Text => "Text",
            Page::Agents => "AI Agents",
            Page::Plugins => "Plugins",
        }
    }

    fn icon(self) -> &'static str {
        match self {
            Page::General => icon::SLIDERS_HORIZONTAL,
            Page::Interface => icon::LAYOUT,
            Page::Editing => icon::CURSOR,
            Page::Text => icon::TEXT_AA,
            Page::Agents => icon::ROBOT,
            Page::Plugins => icon::PUZZLE_PIECE,
        }
    }

    fn blurb(self) -> &'static str {
        match self {
            Page::General => "New documents, saving and updates.",
            Page::Interface => "How the workspace looks.",
            Page::Editing => "Moving shapes and drawing.",
            Page::Text => "Spelling and language.",
            Page::Agents => "AI assistants that can work on your documents.",
            Page::Plugins => "Extra features built into mtzdVector.",
        }
    }
}

/// What a click in the window asks for once it's drawn.
#[derive(Default)]
struct Actions {
    close: bool,
    reset_layout: bool,
    agents: bool,
}

pub fn show(app: &mut App, ctx: &egui::Context) {
    if !app.ui.prefs.open {
        return;
    }
    let mut act = Actions::default();
    let frame = egui::Frame::new()
        .fill(theme::BG_PANEL)
        .stroke(egui::Stroke::new(1.0, theme::BORDER))
        .corner_radius(10)
        .shadow(egui::Shadow { offset: [0, 10], blur: 32, spread: 0, color: Color32::from_black_alpha(130) });
    let r = egui::Modal::new(egui::Id::new("prefs_dialog")).frame(frame).show(ctx, |ui| {
        let h = H.min(ctx.content_rect().height() - 80.0).max(320.0);
        ui.set_width(W);
        ui.set_height(h);
        ui.spacing_mut().item_spacing = egui::vec2(0.0, 0.0);
        ui.horizontal_top(|ui| {
            sidebar(app, ui, h);
            ui.vertical(|ui| {
                ui.set_width(W - NAV_W);
                ui.set_height(h);
                content(app, ui, h - 64.0, &mut act);
                bottom_bar(ui, &mut act);
            });
        });
    });
    if r.should_close() {
        act.close = true;
    }
    if act.reset_layout {
        reset_layout(app, ctx);
    }
    if act.close || act.agents {
        app.ui.prefs.open = false;
    }
    if act.agents {
        app.ui.agents.open();
    }
}

fn sidebar(app: &mut App, ui: &mut Ui, h: f32) {
    let rect = egui::Rect::from_min_size(ui.cursor().min, egui::vec2(NAV_W, h));
    ui.painter().rect_filled(rect, egui::CornerRadius { nw: 10, sw: 10, ne: 0, se: 0 }, theme::BG_HEADER);
    ui.painter().vline(rect.right(), rect.y_range(), egui::Stroke::new(1.0, theme::SEPARATOR));
    ui.vertical(|ui| {
        ui.set_width(NAV_W);
        ui.set_height(h);
        ui.add_space(20.0);
        ui.horizontal(|ui| {
            ui.add_space(18.0);
            ui.label(RichText::new(icon::GEAR_SIX).size(18.0).color(ACCENT));
            ui.add_space(8.0);
            ui.label(RichText::new("Preferences").size(15.0).strong().color(TEXT));
        });
        ui.add_space(16.0);
        for page in Page::ALL {
            if nav_item(ui, page, app.ui.prefs.page == page).clicked() {
                app.ui.prefs.page = page;
            }
            ui.add_space(2.0);
        }
        ui.with_layout(egui::Layout::bottom_up(egui::Align::Min), |ui| {
            ui.add_space(14.0);
            ui.horizontal(|ui| {
                ui.add_space(18.0);
                ui.label(RichText::new(format!("mtzdVector {}", env!("CARGO_PKG_VERSION"))).size(theme::FONT_SM).color(theme::TEXT_FAINT));
            });
        });
    });
}

fn nav_item(ui: &mut Ui, page: Page, on: bool) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(NAV_W, 32.0), egui::Sense::click());
    let r = rect.shrink2(egui::vec2(10.0, 1.0));
    let fill = if on {
        theme::BG_ACTIVE
    } else if resp.hovered() {
        theme::BG_HOVER
    } else {
        Color32::TRANSPARENT
    };
    let p = ui.painter();
    p.rect_filled(r, 6, fill);
    if on {
        p.rect_filled(egui::Rect::from_min_size(r.min + egui::vec2(0.0, 8.0), egui::vec2(3.0, r.height() - 16.0)), 2, ACCENT);
    }
    let y = r.center().y;
    p.text(egui::pos2(r.left() + 14.0, y), egui::Align2::LEFT_CENTER, page.icon(), egui::FontId::proportional(16.0), if on { ACCENT } else { TEXT_DIM });
    p.text(egui::pos2(r.left() + 40.0, y), egui::Align2::LEFT_CENTER, page.label(), egui::FontId::proportional(theme::FONT_LG), if on { TEXT } else { theme::TEXT.gamma_multiply(0.85) });
    let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
    widgets::describe(&resp, egui::accesskit::Role::Tab, page.label(), None);
    resp
}

fn content(app: &mut App, ui: &mut Ui, h: f32, act: &mut Actions) {
    let page = app.ui.prefs.page;
    egui::ScrollArea::vertical().id_salt(("prefs_page", page as u8)).max_height(h).auto_shrink([false, false]).show(ui, |ui| {
        egui::Frame::new().inner_margin(egui::Margin { left: 28, right: 28, top: 24, bottom: 16 }).show(ui, |ui| {
            ui.spacing_mut().item_spacing = egui::vec2(8.0, 0.0);
            ui.label(RichText::new(page.label()).size(19.0).strong().color(TEXT));
            ui.add_space(4.0);
            ui.label(RichText::new(page.blurb()).size(theme::FONT_MD).color(TEXT_DIM));
            ui.add_space(14.0);
            match page {
                Page::General => general(app, ui),
                Page::Interface => interface(app, ui, act),
                Page::Editing => editing(app, ui),
                Page::Text => text(app, ui),
                Page::Agents => agents(app, ui, act),
                Page::Plugins => plugins(app, ui),
            }
        });
    });
}

fn bottom_bar(ui: &mut Ui, act: &mut Actions) {
    let top = ui.cursor().min.y;
    ui.painter().hline(ui.max_rect().x_range(), top, egui::Stroke::new(1.0, theme::SEPARATOR));
    ui.add_space(16.0);
    ui.horizontal(|ui| {
        ui.add_space(28.0);
        ui.label(RichText::new(format!("{}  Changes apply right away", icon::CHECK_CIRCLE)).size(theme::FONT_SM).color(theme::TEXT_FAINT));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.add_space(20.0);
            let b = egui::Button::new(RichText::new("Done").size(theme::FONT_MD).color(Color32::WHITE)).fill(ACCENT).stroke(egui::Stroke::NONE).corner_radius(6).min_size(egui::vec2(84.0, 30.0));
            if ui.add(b).clicked() {
                act.close = true;
            }
        });
    });
}

// ---------------------------------------------------------------------------
// Pages
// ---------------------------------------------------------------------------

fn general(app: &mut App, ui: &mut Ui) {
    let s = &mut app.settings;
    group(ui, "Documents", |ui| {
        row(ui, "Units", "Rulers and measurements of new documents. Each document keeps its own.", |ui| {
            let unit = s.default_unit;
            widgets::dropdown(ui, "pref_unit", format!("{}  {}", icon::RULER, unit.label()), 150.0, |ui| {
                for u in crate::units::Unit::ALL {
                    if ui.selectable_label(u == unit, format!("{} ({})", u.label(), u.suffix())).clicked() {
                        s.default_unit = u;
                    }
                }
            });
        });
    });
    group(ui, "Saving", |ui| {
        row(ui, "Autosave", "Save open documents with a file in the background. Untitled ones are kept for crash recovery.", |ui| {
            widgets::segmented(ui, &mut s.autosave_secs, &[(0.0, "Off"), (30.0, "30 s"), (60.0, "1 min"), (300.0, "5 min")]);
        });
        row(ui, "Keep a backup", "Saving keeps the file it replaces as NAME.mvec~ next to it.", |ui| {
            switch(ui, &mut s.keep_backup, "Keep the previous version");
        });
    });
    if crate::update::supported() {
        group(ui, "Updates", |ui| {
            row(ui, "Update automatically", "On start, download a newer release from GitHub and install it for the next start.", |ui| {
                switch(ui, &mut s.check_updates, "Update automatically");
            });
        });
    }
}

fn interface(app: &mut App, ui: &mut Ui, act: &mut Actions) {
    let s = &mut app.settings;
    group(ui, "Appearance", |ui| {
        row(ui, "Interface size", "Scale of text, icons and panels.", |ui| {
            widgets::segmented(ui, &mut s.ui_scale, &[(0.9, "90%"), (1.0, "100%"), (1.15, "115%"), (1.3, "130%"), (1.5, "150%")]);
        });
        block_row(ui, "Colour picker", "The field of every colour picker.", |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 10.0;
                picker_styles(ui);
            });
        });
    });
    group(ui, "Workspace", |ui| {
        row(ui, "Layers panel", "Where Layers, Components, Icons and History go. On its own, the Design tab gets the full height.", |ui| {
            use crate::settings::LayersPanel;
            widgets::segmented(ui, &mut s.layers_panel, &[(LayersPanel::Left, "Left"), (LayersPanel::Stacked, "Under Design"), (LayersPanel::Right, "Right")]);
        });
        row(ui, "Timeline", "A timeline under the canvas for keyframe animation, exported as WebM video, animated SVG or Lottie.", |ui| {
            switch(ui, &mut s.show_timeline, "Show the timeline");
        });
        row(ui, "Panel layout", "Panel sizes, tabs and view toggles are remembered between sessions.", |ui| {
            if ui.add(egui::Button::new(RichText::new(format!("{}  Reset", icon::ARROW_COUNTER_CLOCKWISE)).size(theme::FONT_MD)).min_size(egui::vec2(0.0, 26.0))).clicked() {
                act.reset_layout = true;
            }
        });
    });
}

fn editing(app: &mut App, ui: &mut Ui) {
    let s = &mut app.settings;
    group(ui, "Arrow keys", |ui| {
        row(ui, "Nudge", "How far an arrow key moves the selection.", |ui| {
            widgets::num_field(ui, "", &mut s.nudge, widgets::Num::px().range(0.01, 1000.0).speed(0.1), 100.0);
        });
        row(ui, "Big nudge", "The same with Shift held.", |ui| {
            widgets::num_field(ui, "", &mut s.nudge_big, widgets::Num::px().range(0.01, 1000.0).speed(0.1), 100.0);
        });
    });
    group(ui, "Drawing tablet", |ui| {
        row(ui, "Pen pressure", "Read drawing tablets directly for pen pressure (Wayland). Turn off if your pen misbehaves; it then works as a mouse. Applies after a restart.", |ui| {
            switch(ui, &mut s.tablet, "Pen pressure");
        });
    });
}

fn text(app: &mut App, ui: &mut Ui) {
    let s = &mut app.settings;
    group(ui, "Proofing", |ui| {
        row(ui, "Check spelling", "Underline misspelled words while editing text.", |ui| {
            switch(ui, &mut s.spell_check, "Check spelling");
        });
        row(ui, "Language", "Dictionaries come from the system, or are downloaded once (wooorm/dictionaries).", |ui| {
            let code = s.language.clone();
            widgets::dropdown(ui, "pref_lang", crate::ui::studio::typography::language_name(&code), 150.0, |ui| {
                for (c, name) in crate::ui::studio::typography::LANGUAGES {
                    if ui.selectable_label(*c == code, *name).clicked() {
                        s.language = c.to_string();
                    }
                }
            });
        });
    });
}

fn agents(app: &mut App, ui: &mut Ui, act: &mut Actions) {
    let s = &mut app.settings;
    group(ui, "MCP", |ui| {
        row(ui, "Let agents use this window", "Agents connected through MCP (mtzd-vector --mcp) edit the open document live: you see every change and can undo it. When off, they get a hidden instance.", |ui| {
            switch(ui, &mut s.agent_control, "Let AI agents use this window");
        });
        row(ui, "Connect agents", "Add mtzdVector to Claude, Cursor, VS Code and other agents.", |ui| {
            if ui.add(egui::Button::new(RichText::new(format!("{}  Set up…", icon::PLUGS_CONNECTED)).size(theme::FONT_MD)).min_size(egui::vec2(0.0, 26.0))).clicked() {
                act.agents = true;
            }
        });
    });
    group(ui, "Agent window", |ui| {
        row(ui, "Agent window", "Chat with Claude (through Claude Code's login) or another ACP agent in a window here; it can see and edit the open document. Help › Agent opens it. The first time, it downloads Claude (about 250 MB).", |ui| {
            switch(ui, &mut s.acp.enabled, "Agent window");
        });
    });
}

fn plugins(app: &mut App, ui: &mut Ui) {
    group(ui, "Installed", |ui| {
        if app.plugins.plugins.is_empty() {
            row(ui, "No plugins", "This build has none.", |_| {});
        }
        for i in 0..app.plugins.plugins.len() {
            let (name, desc) = {
                let p = &app.plugins.plugins[i];
                (p.name(), p.description())
            };
            let mut on = app.plugins.is_on(i);
            row(ui, name, desc, |ui| {
                switch(ui, &mut on, &format!("{name} plugin"));
            });
            if on != app.plugins.is_on(i) {
                app.with_plugins(|h, app| h.set_enabled(i, on, app));
            }
        }
    });
    ui.label(RichText::new("Switched-off plugins keep their settings.").size(theme::FONT_SM).color(theme::TEXT_FAINT));
}

// ---------------------------------------------------------------------------
// Building blocks
// ---------------------------------------------------------------------------

/// A titled card of rows, separated by hairlines.
fn group(ui: &mut Ui, title: &str, add: impl FnOnce(&mut Ui)) {
    ui.label(RichText::new(title.to_uppercase()).size(10.5).strong().color(TEXT_DIM).extra_letter_spacing(0.6));
    ui.add_space(6.0);
    egui::Frame::new()
        .fill(theme::BG_HEADER)
        .stroke(egui::Stroke::new(1.0, theme::BORDER))
        .corner_radius(8)
        .inner_margin(egui::Margin::symmetric(16, 2))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().item_spacing.y = 0.0;
            // Hairlines between rows, not above the first.
            ui.data_mut(|d| d.insert_temp(ui.id().with("first"), true));
            add(ui);
        });
    ui.add_space(20.0);
}

fn separator(ui: &mut Ui) {
    let first = ui.data_mut(|d| std::mem::replace(d.get_temp_mut_or(ui.id().with("first"), true), false));
    if !first {
        let y = ui.cursor().min.y;
        ui.painter().hline(ui.max_rect().x_range(), y, egui::Stroke::new(1.0, theme::BORDER.gamma_multiply(0.8)));
    }
}

fn title_and_description(ui: &mut Ui, title: &str, description: &str) {
    ui.label(RichText::new(title).size(theme::FONT_LG).color(TEXT));
    if !description.is_empty() {
        ui.add_space(3.0);
        ui.add(egui::Label::new(RichText::new(description).size(theme::FONT_SM).color(TEXT_DIM).line_height(Some(15.0))).wrap());
    }
}

/// A setting: title and description left, its control right.
fn row(ui: &mut Ui, title: &str, description: &str, control: impl FnOnce(&mut Ui)) {
    separator(ui);
    let w = ui.available_width();
    ui.horizontal(|ui| {
        ui.set_min_height(52.0);
        ui.vertical(|ui| {
            ui.set_width(w * TEXT_SHARE);
            ui.add_space(11.0);
            title_and_description(ui, title, description);
            ui.add_space(11.0);
        });
        // Right-aligned but laid out left to right (a right-to-left layout
        // would reverse segmented controls): pushed over by the control's
        // width from the last frame.
        let id = ui.id().with(("pref_ctl", title));
        let known: Option<f32> = ui.data(|d| d.get_temp(id));
        // Not known yet (first frame): left in its column, which never
        // overflows the window (that frame is redone, unseen).
        ui.add_space((ui.available_width() - known.unwrap_or(f32::INFINITY)).max(0.0));
        let r = ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            control(ui);
        });
        let width = r.response.rect.width();
        if known.is_none_or(|k| (k - width).abs() > 0.5) {
            ui.data_mut(|d| d.insert_temp(id, width));
            ui.ctx().request_discard("preference control width");
        }
    });
}

/// A setting whose control is too wide for a row: it goes under the text.
fn block_row(ui: &mut Ui, title: &str, description: &str, control: impl FnOnce(&mut Ui)) {
    separator(ui);
    ui.add_space(11.0);
    title_and_description(ui, title, description);
    ui.add_space(10.0);
    control(ui);
    ui.add_space(12.0);
}

/// An on/off switch.
fn switch(ui: &mut Ui, on: &mut bool, label: &str) -> egui::Response {
    let size = egui::vec2(34.0, 19.0);
    let (rect, mut resp) = ui.allocate_exact_size(size, egui::Sense::click());
    if resp.clicked() {
        *on = !*on;
        resp.mark_changed();
    }
    widgets::describe(&resp, egui::accesskit::Role::Switch, label, None);
    resp.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::Checkbox, true, *on, label));
    if ui.is_rect_visible(rect) {
        let t = ui.ctx().animate_bool_responsive(resp.id, *on);
        let off = if resp.hovered() { theme::BG_ACTIVE.gamma_multiply(1.3) } else { theme::BG_ACTIVE };
        let fill = lerp_color(off, ACCENT, t);
        let p = ui.painter();
        p.rect_filled(rect, rect.height() / 2.0, fill);
        let r = rect.height() / 2.0 - 2.5;
        let x = egui::lerp((rect.left() + r + 2.5)..=(rect.right() - r - 2.5), t);
        p.circle_filled(egui::pos2(x, rect.center().y), r, Color32::WHITE);
    }
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

fn lerp_color(a: Color32, b: Color32, t: f32) -> Color32 {
    let l = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    Color32::from_rgb(l(a.r(), b.r()), l(a.g(), b.g()), l(a.b(), b.b()))
}

/// The colour pickers' field, chosen from previews. Writes the shared picker
/// look (which the settings follow), like the pickers themselves do.
fn picker_styles(ui: &mut Ui) {
    use crate::color::{PickerStyle, picker_prefs, set_picker_prefs, style_preview};
    let mut prefs = picker_prefs(ui.ctx());
    let size = 76.0;
    for style in PickerStyle::ALL {
        let on = prefs.style == style;
        let r = ui
            .vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 6.0;
                egui::Frame::new()
                    .inner_margin(egui::Margin::same(6))
                    .corner_radius(8)
                    .fill(theme::BG_INPUT)
                    .stroke(egui::Stroke::new(if on { 2.0 } else { 1.0 }, if on { ACCENT } else { theme::BORDER }))
                    .show(ui, |ui| style_preview(ui, style, size));
                ui.allocate_ui_with_layout(egui::vec2(size + 12.0, 14.0), egui::Layout::top_down(egui::Align::Center), |ui| {
                    ui.label(RichText::new(style.label()).size(theme::FONT_SM).color(if on { TEXT } else { TEXT_DIM }));
                });
            })
            .response;
        // Over the preview, so the whole card is one button.
        let click = ui.interact(r.rect, ui.id().with(("picker_style", style as u8)), egui::Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand);
        widgets::describe(&click, egui::accesskit::Role::Button, &format!("{} colour picker", style.label()), None);
        if click.clicked() {
            prefs.style = style;
            set_picker_prefs(ui.ctx(), prefs);
        }
    }
}

/// Workspace back to defaults (panel sizes, tabs, view toggles); preferences stay.
fn reset_layout(app: &mut App, ctx: &egui::Context) {
    let d = crate::settings::Settings::default();
    let s = crate::settings::Settings {
        studio_width: d.studio_width,
        dock_split: d.dock_split,
        dock_tabs: d.dock_tabs,
        dock_folded: d.dock_folded,
        layers_width: d.layers_width,
        show_studio: d.show_studio,
        show_rulers: d.show_rulers,
        show_guides: d.show_guides,
        show_grid: d.show_grid,
        snap: d.snap,
        ..app.settings.clone()
    };
    app.apply_settings(s, ctx);
    // The studio dock remembers its width in egui's panel state.
    ctx.data_mut(|d| d.remove::<egui::containers::panel::PanelState>(egui::Id::new("studio")));
    app.notify("Panel layout reset");
}

#[cfg(test)]
mod tests {
    #[test]
    fn reset_layout_keeps_preferences() {
        let ctx = egui::Context::default();
        let mut app = crate::app::App::new(ctx.clone(), None);
        let d = crate::settings::Settings::default();
        app.settings.spell_check = !d.spell_check;
        app.settings.language = "de".into();
        app.settings.tablet = !d.tablet;
        app.settings.show_rulers = !d.show_rulers;
        app.settings.dock_tabs = [d.dock_tabs[0] + 1, d.dock_tabs[1]];
        super::reset_layout(&mut app, &ctx);
        let s = &app.settings;
        assert_eq!((s.spell_check, s.language.as_str(), s.tablet), (!d.spell_check, "de", !d.tablet), "preferences stay");
        assert_eq!((s.show_rulers, s.dock_tabs), (d.show_rulers, d.dock_tabs), "layout reset");
    }
}
