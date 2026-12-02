//! Main toolbar with frequent operations.

use egui::{Color32, RichText, Stroke, Ui, vec2};
use egui_phosphor::regular as icon;

use super::menubar::{self, ARRANGE};
use super::theme::{self, TEXT_DIM};
use super::widgets;
use crate::app::App;
use crate::commands::Cmd;

/// Icon button bound to a command (enabled state + tooltip with shortcut).
pub fn cmd_button(ui: &mut Ui, app: &mut App, cmd: Cmd) -> egui::Response {
    let enabled = cmd.enabled(app);
    let on = matches!(cmd.checked(app), Some(true)) && !matches!(cmd, Cmd::Tool(_));
    let r = widgets::icon_button_sized(ui, cmd.icon(), enabled, on, vec2(26.0, 26.0), theme::ICON);
    let r = widgets::tip(r, cmd.label(), cmd.shortcut_text().as_deref());
    if r.clicked() {
        let ctx = ui.ctx().clone();
        app.run_cmd(cmd, &ctx);
    }
    r
}

/// Toolbar dropdown: icon + caret opening a menu.
fn dropdown_button(ui: &mut Ui, glyph: &str, tooltip: &str, add: impl FnOnce(&mut Ui)) {
    let text = RichText::new(format!("{glyph} {}", icon::CARET_DOWN)).size(theme::ICON);
    let r = ui.menu_button(text, |ui| {
        ui.set_min_width(240.0);
        add(ui)
    });
    widgets::tip(r.response, tooltip, None);
}

pub fn show(app: &mut App, ui: &mut Ui) {
    let frame = egui::Frame::new().fill(theme::BG_PANEL).inner_margin(egui::Margin::symmetric(8, 0));
    egui::Panel::top("toolbar").exact_size(theme::TOOLBAR_H).frame(frame).show(ui, |ui| {
        let full = ui.max_rect();
        ui.painter().hline(full.x_range(), full.bottom() - 0.5, Stroke::new(1.0, theme::SEPARATOR));
        ui.horizontal_centered(|ui| {
            ui.spacing_mut().item_spacing.x = 2.0;
            {
                let v = &mut ui.style_mut().visuals.widgets;
                v.inactive.weak_bg_fill = Color32::TRANSPARENT;
                v.inactive.bg_stroke = Stroke::NONE;
                v.hovered.bg_stroke = Stroke::NONE;
                v.open.bg_stroke = Stroke::NONE;
            }
            cmd_button(ui, app, Cmd::Undo);
            cmd_button(ui, app, Cmd::Redo);
            widgets::vsep(ui);
            for c in menubar::BOOLEAN {
                cmd_button(ui, app, c);
            }
            widgets::vsep(ui);
            dropdown_button(ui, icon::ALIGN_LEFT, "Align & distribute", |ui| menubar::align_menu(ui, app));
            dropdown_button(ui, icon::STACK, "Arrange", |ui| menubar::cmd_items(ui, app, &ARRANGE));
            widgets::vsep(ui);
            cmd_button(ui, app, Cmd::FlipH);
            cmd_button(ui, app, Cmd::FlipV);
            widgets::vsep(ui);
            cmd_button(ui, app, Cmd::ConvertToCurves);
            cmd_button(ui, app, Cmd::ExpandStroke);
            widgets::vsep(ui);
            cmd_button(ui, app, Cmd::ToggleSnap);
            cmd_button(ui, app, Cmd::ToggleRulers);

            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                let r = widgets::primary_button(ui, &format!("{}  Export", icon::EXPORT));
                if widgets::tip(r, "Export…", Cmd::Export.shortcut_text().as_deref()).clicked() {
                    let ctx = ui.ctx().clone();
                    app.run_cmd(Cmd::Export, &ctx);
                }
                ui.add_space(6.0);
                // Quick actions launcher.
                let label = RichText::new(format!("{}  Quick actions", icon::LIGHTNING)).size(theme::FONT_SM).color(TEXT_DIM);
                let b = egui::Button::new(label)
                    .fill(theme::BG_INPUT)
                    .stroke(Stroke::new(1.0, theme::BORDER))
                    .shortcut_text(RichText::new("Ctrl+K").size(theme::FONT_SM).color(theme::TEXT_FAINT))
                    .min_size(vec2(180.0, 24.0));
                if ui.add(b).clicked() {
                    app.ui.open_palette();
                }
                ui.add_space(2.0);
                agents_button(app, ui);
                agent_chat_button(app, ui);
            });
        });
    });
}

/// The Agent window (when switched on): opens / brings it forward; a dot
/// while the agent works, amber while it waits for an answer.
fn agent_chat_button(app: &mut App, ui: &mut egui::Ui) {
    if !app.settings.acp.enabled {
        return;
    }
    use crate::acp::State;
    let open = app.ui.agent_chat.open;
    let r = widgets::icon_button_sized(ui, egui_phosphor::regular::SPARKLE, true, open, vec2(28.0, 26.0), 17.0);
    let (state, asking, name) = match &app.acp {
        Some(c) => (Some(c.client.state.clone()), c.client.pending_permission(), c.client.agent_name.clone()),
        None => (None, false, String::new()),
    };
    let name = if name.is_empty() { "Agent".to_string() } else { name };
    let c = r.rect.right_top() + vec2(-6.0, 6.0);
    if asking {
        ui.painter().circle_filled(c, 3.5, Color32::from_rgb(0xF0, 0xA8, 0x30));
    } else if state == Some(State::Working) {
        // Breathes while it works.
        let t = ui.input(|i| i.time);
        let k = 0.55 + 0.45 * (t * 4.0).sin().abs() as f32;
        ui.painter().circle_filled(c, 3.5, theme::AGENT.gamma_multiply(k));
        ui.ctx().request_repaint_after(std::time::Duration::from_millis(50));
    }
    let tip = match (asking, &state) {
        (true, _) => format!("{name} is waiting for your answer"),
        (_, Some(State::Working)) => format!("{name} is working"),
        _ => format!("{name}: chat about this document"),
    };
    if widgets::tip(r, &tip, None).clicked() {
        if open {
            ui.ctx().send_viewport_cmd_to(crate::ui::agent_chat::viewport_id(), egui::ViewportCommand::Focus);
        } else {
            app.ui.agent_chat.open = true;
        }
        app.ui.agent_chat.focus_input = true;
    }
}

/// AI agents: opens the Agents dialog; a green dot while one is connected.
fn agents_button(app: &mut App, ui: &mut egui::Ui) {
    #[cfg(unix)]
    let connected = crate::mcp::live::clients();
    #[cfg(not(unix))]
    let connected: Vec<String> = Vec::new();
    let r = widgets::icon_button_sized(ui, egui_phosphor::regular::ROBOT, true, app.ui.agents.is_open, vec2(28.0, 26.0), 17.0);
    if !connected.is_empty() {
        let c = r.rect.right_top() + vec2(-6.0, 6.0);
        ui.painter().circle_filled(c, 3.5, theme::SUCCESS);
    }
    let tip = if connected.is_empty() { "AI Agents: connect Claude Code, Cursor and others".to_string() } else { format!("AI Agents: {} connected", connected.join(", ")) };
    if widgets::tip(r, &tip, None).clicked() {
        app.ui.agents.open();
    }
}
