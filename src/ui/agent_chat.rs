//! Help › Agent: chat with Claude (or another ACP agent) in a window. The
//! agent edits the open document through the app's MCP tools; each change
//! is one undo step. Optional: only offered when switched on in
//! Preferences, and the agent only starts when the window opens.

use egui::{Color32, CornerRadius, Key, Modifiers, RichText, Stroke, Ui, vec2};
use egui_phosphor::regular as icon;
use serde_json::{Value, json};

use super::theme::{self, ACCENT, BG_INPUT, BORDER, DANGER, SUCCESS, TEXT, TEXT_DIM, TEXT_FAINT};
use std::collections::{HashMap, HashSet};

use super::agent_link::{self, Candidate, Mention};
use crate::acp::process::{Chat, in_flatpak};
use crate::acp::{Client, Entry, State, ToolStatus};
use crate::app::App;

/// The Agent window's OS window.
pub fn viewport_id() -> egui::ViewportId {
    egui::ViewportId::from_hash_of("agent_chat")
}

#[derive(Default)]
pub struct ChatUi {
    pub open: bool,
    input: String,
    show_log: bool,
    /// Why the agent couldn't be started.
    error: Option<String>,
    /// Don't respawn on every frame after a failed start.
    tried: bool,
    /// `open` has been read from the settings (it reopens after a restart).
    restored: bool,
    /// @mentions made for the message being written.
    pub mentions: Vec<Mention>,
    /// The highlighted row of the @ picker.
    pick: usize,
    /// The input when the picker was dismissed (Esc): it stays closed.
    dismissed: Option<String>,
    /// Put the cursor in the message box next frame.
    pub focus_input: bool,
    /// Height of the message box area last frame (the list gets the rest).
    composer_h: f32,
    /// What each mtzd-vector tool call did: tool call id -> (touched, deleted).
    claimed: HashMap<String, (Vec<u64>, usize)>,
    claimed_seqs: HashSet<u64>,
    /// MCP activity from before this chat started isn't its.
    seq_floor: Option<u64>,
    /// The document when the last prompt was sent: (document, snapshot).
    turn: Option<(u64, crate::document::Document)>,
    /// The OS was asked to draw attention to an open question.
    attention: bool,
    /// Downloading (or checking for a newer) built-in Claude agent.
    setup: crate::acp::bundled::Setup,
    /// This run already looked for a newer built-in agent.
    update_checked: bool,
    /// A login running in the background (the browser does the rest).
    login: Option<crate::acp::process::Login>,
    /// The code typed for a login that asks for one.
    login_code: String,
}

enum Action {
    Send,
    Cancel,
    Answer(usize, String),
    Auth(String),
    SetOption(String, String),
    /// Start the agent again, picking the conversation up.
    Restart,
    /// Forget the conversation and start a new one.
    NewChat,
    Setup,
    /// Select these layers and show them.
    SelectLayers(Vec<u64>),
    /// A layer chip is hovered (outlined on the canvas).
    HoverLayer(u64),
    /// Put the document back as it was before the last prompt.
    UndoTurn,
    /// Run a "terminal" login method in the background.
    Login(String),
    /// Send the typed code to the running login.
    LoginCode,
    CancelLogin,
    /// Download the built-in agent (again).
    Download,
}

/// What the window shows about the app, read up front.
struct Info {
    selected: usize,
    attach: bool,
    canvas_warning: bool,
    /// The @ picker's rows (empty: closed).
    candidates: Vec<Candidate>,
    /// Names and icons of layers shown as chips.
    names: HashMap<u64, (String, &'static str)>,
    claimed: HashMap<String, (Vec<u64>, usize)>,
    /// The last turn changed the document and can be undone at once.
    undo_turn: bool,
    /// The built-in Claude agent is the one used.
    builtin: bool,
}

pub fn show(app: &mut App, ctx: &egui::Context) {
    if !app.settings.acp.enabled {
        app.ui.agent_chat.open = false;
        app.acp = None;
        return;
    }
    if !app.ui.agent_chat.restored {
        app.ui.agent_chat.restored = true;
        app.ui.agent_chat.open |= app.settings.acp.window_open;
    }
    if let Some(c) = &mut app.acp {
        c.poll();
        // Remember the conversation for the next start.
        let saved = c.client.session.clone().map(|id| crate::acp::SavedSession { id, cwd: c.cwd.clone() });
        if saved.is_some() && saved != app.settings.acp.session {
            app.settings.acp.session = saved;
        }
    }
    if app.settings.acp.window_open != app.ui.agent_chat.open {
        app.settings.acp.window_open = app.ui.agent_chat.open;
    }
    if !app.ui.agent_chat.open {
        return;
    }
    setup_tick(app, ctx);
    if app.acp.is_none() && !app.ui.agent_chat.tried {
        start(app, ctx);
    }
    link_activity(app);
    // A question waits: ask the OS to show the window.
    let asking = app.acp.as_ref().is_some_and(|c| c.client.pending_permission());
    if asking && !app.ui.agent_chat.attention {
        ctx.send_viewport_cmd_to(viewport_id(), egui::ViewportCommand::RequestUserAttention(egui::UserAttentionType::Informational));
    }
    app.ui.agent_chat.attention = asking;
    let st = &app.ui.agent_chat;
    let candidates = match agent_link::typing_query(&st.input) {
        Some(q) if st.dismissed.as_deref() != Some(st.input.as_str()) => agent_link::candidates(app, q),
        _ => Vec::new(),
    };
    let mut names = HashMap::new();
    for id in app.ui.agent_chat.claimed.values().flat_map(|c| c.0.iter()) {
        if let Some(s) = app.doc.get(*id) {
            names.insert(*id, (agent_link::layer_name(s), super::studio::kind_icon(&s.kind)));
        }
    }
    let idle = app.acp.as_ref().is_some_and(|c| c.client.state == State::Ready);
    let undo_turn = idle && app.ui.agent_chat.turn.as_ref().is_some_and(|(uid, d)| *uid == app.doc_uid && d.revision() != app.doc.revision());
    let info = Info {
        selected: app.selection.len(),
        attach: app.settings.acp.attach_selection,
        canvas_warning: app.settings.acp.canvas_tools && !app.settings.agent_control,
        candidates,
        names,
        claimed: app.ui.agent_chat.claimed.clone(),
        undo_turn,
        builtin: app.settings.acp.builtin(),
    };
    let mut st = std::mem::take(&mut app.ui.agent_chat);
    let chat = app.acp.take();
    let mut actions = Vec::new();
    let mut open = true;
    // Its own OS window (move it to another screen); inside the main
    // window where there are no separate windows (headless, tests).
    let builder = egui::ViewportBuilder::default().with_title("Agent · mtzdVector").with_app_id("pro.mtzd.MtzdVector").with_inner_size([460.0, 680.0]).with_min_inner_size([320.0, 320.0]);
    ctx.show_viewport_immediate(egui::ViewportId::from_hash_of("agent_chat"), builder, |ui, class| {
        if class == egui::ViewportClass::EmbeddedWindow {
            // egui put it in a window inside the main one: it grows to fit,
            // so give it the height the OS window would have.
            ui.set_height(640.0_f32.min(ui.ctx().content_rect().height() - 60.0));
            body(ui, &mut st, chat.as_ref().map(|c| &c.client), chat.as_ref().map(|c| &c.log), &info, &mut actions);
            return;
        }
        let rect = ui.max_rect();
        ui.painter().rect_filled(rect, 0.0, theme::BG_PANEL);
        let mut inner = ui.new_child(egui::UiBuilder::new().max_rect(rect.shrink(10.0)));
        body(&mut inner, &mut st, chat.as_ref().map(|c| &c.client), chat.as_ref().map(|c| &c.log), &info, &mut actions);
        if ui.ctx().input(|i| i.viewport().close_requested()) {
            open = false;
        }
    });
    st.open = open;
    app.acp = chat;
    app.ui.agent_chat = st;
    app.mcp.chip_hover = None;
    for a in actions {
        apply(app, ctx, a);
    }
}

/// Pair the chat's mtzd-vector tool calls with the calls the app served
/// (oldest unclaimed one of the same tool), to show what each touched.
fn link_activity(app: &mut App) {
    let Some(chat) = &app.acp else { return };
    let st = &mut app.ui.agent_chat;
    let floor = *st.seq_floor.get_or_insert_with(|| app.mcp.activity.front().map_or(0, |a| a.seq + 1));
    agent_link::link(&chat.client.entries, &app.mcp.activity, floor, &mut st.claimed, &mut st.claimed_seqs);
}

/// Mention layers in the message being written and show the window.
pub fn mention_layers(app: &mut App, ids: &[u64]) {
    for id in ids.iter().take(12) {
        let Some(m) = agent_link::layer_mention(app, *id) else { continue };
        let st = &mut app.ui.agent_chat;
        if !st.input.is_empty() && !st.input.ends_with(char::is_whitespace) {
            st.input.push(' ');
        }
        st.input.push_str(&m.token);
        st.input.push(' ');
        if !st.mentions.contains(&m) {
            st.mentions.push(m);
        }
    }
    app.ui.agent_chat.open = true;
    app.ui.agent_chat.focus_input = true;
    app.egui_ctx.send_viewport_cmd_to(viewport_id(), egui::ViewportCommand::Focus);
}

/// The built-in agent: download it when missing, look for a newer one once
/// per run, start the chat when it arrives; logins finishing restart it.
fn setup_tick(app: &mut App, ctx: &egui::Context) {
    let st = &mut app.ui.agent_chat;
    if let Some(l) = &mut st.login {
        l.poll();
        if let Some(r) = l.finished.clone() {
            st.login = None;
            match r {
                Ok(()) => {
                    // Logged in: start again so the agent sees it.
                    app.acp = None;
                    st.tried = false;
                }
                Err(e) => st.error = Some(format!("The login didn't finish: {e}")),
            }
        }
    }
    if !app.settings.acp.builtin() {
        return;
    }
    let st = &mut app.ui.agent_chat;
    let was_missing = crate::acp::bundled::installed().is_none();
    match st.setup.poll() {
        Some(crate::acp::bundled::Status::Ready(v)) => {
            let running = app.acp.as_ref().and_then(|c| c.version.clone());
            if app.acp.is_none() {
                // Just downloaded: start the chat with it.
                st.tried = false;
                st.error = None;
            } else if running.is_some_and(|r| r != v) {
                app.notify(format!("Claude agent {v} downloaded: it's used from the next chat (⋯ › Restart)"));
            }
        }
        Some(crate::acp::bundled::Status::Failed(e)) if was_missing => app.ui.agent_chat.error = Some(format!("Couldn't download the Claude agent: {e}")),
        Some(crate::acp::bundled::Status::Failed(e)) => eprintln!("Claude agent update: {e}"),
        _ => {}
    }
    let st = &mut app.ui.agent_chat;
    if !st.update_checked && !was_missing && !st.setup.busy() {
        st.update_checked = true;
        let c = ctx.clone();
        st.setup.start(move || c.request_repaint());
    }
}

fn start(app: &mut App, ctx: &egui::Context) {
    app.ui.agent_chat.tried = true;
    // The built-in agent comes first (downloaded once, then started).
    if app.settings.acp.builtin() && crate::acp::bundled::installed().is_none() {
        let st = &mut app.ui.agent_chat;
        st.update_checked = true;
        if !st.setup.busy() && st.error.is_none() {
            let c = ctx.clone();
            st.setup.start(move || c.request_repaint());
        }
        return;
    }
    // Pick the last conversation up, in the folder it ran in.
    let saved = app.settings.acp.session.clone().filter(|s| s.cwd.is_dir());
    let cwd = match &saved {
        Some(s) => s.cwd.clone(),
        None => app.file_path.as_ref().and_then(|p| p.parent().map(|d| d.to_path_buf())).filter(|d| d.is_absolute()).or_else(dirs::home_dir).unwrap_or_else(std::env::temp_dir),
    };
    let c = ctx.clone();
    match Chat::spawn(&app.settings.acp, &cwd, saved.map(|s| s.id), move || c.request_repaint()) {
        Ok(chat) => {
            app.acp = Some(chat);
            app.ui.agent_chat.error = None;
        }
        Err(e) => app.ui.agent_chat.error = Some(e),
    }
}

fn apply(app: &mut App, ctx: &egui::Context, a: Action) {
    match a {
        Action::Send => send(app),
        Action::Cancel => {
            if let Some(c) = &mut app.acp {
                c.client.cancel();
            }
        }
        Action::Answer(i, o) => {
            if let Some(c) = &mut app.acp {
                c.client.answer(i, &o);
            }
        }
        Action::Auth(m) => {
            if let Some(c) = &mut app.acp {
                c.client.authenticate(&m);
            }
        }
        Action::Login(m) => {
            let Some(chat) = &app.acp else { return };
            let Some(method) = chat.client.auth_methods.iter().find(|x| x.id == m) else { return };
            let c = ctx.clone();
            match chat.login(&method.args, move || c.request_repaint()) {
                Ok(l) => {
                    app.ui.agent_chat.login = Some(l);
                    app.ui.agent_chat.login_code.clear();
                    app.ui.agent_chat.error = None;
                }
                Err(e) => app.ui.agent_chat.error = Some(e),
            }
        }
        Action::LoginCode => {
            let code = std::mem::take(&mut app.ui.agent_chat.login_code);
            if let Some(l) = &mut app.ui.agent_chat.login {
                l.send(&code);
            }
        }
        Action::CancelLogin => app.ui.agent_chat.login = None,
        Action::Download => {
            let st = &mut app.ui.agent_chat;
            st.error = None;
            let c = ctx.clone();
            st.setup.start(move || c.request_repaint());
        }
        Action::SetOption(id, v) => {
            if let Some(c) = &mut app.acp {
                c.client.set_option(&id, &v);
            }
        }
        Action::Restart => {
            app.acp = None;
            app.ui.agent_chat.tried = false;
            app.ui.agent_chat.error = None;
            start(app, ctx);
        }
        Action::NewChat => {
            app.settings.acp.session = None;
            app.acp = None;
            app.ui.agent_chat.tried = false;
            start(app, ctx);
        }
        Action::Setup => app.ui.agents.open(),
        Action::SelectLayers(ids) => {
            let ids: Vec<u64> = ids.into_iter().filter(|id| app.doc.get(*id).is_some()).collect();
            if !ids.is_empty() {
                app.selection = ids;
                app.run_cmd(crate::commands::Cmd::ZoomSelection, ctx);
                ctx.send_viewport_cmd_to(egui::ViewportId::ROOT, egui::ViewportCommand::Focus);
            }
        }
        Action::HoverLayer(id) => {
            app.mcp.chip_hover = Some(id);
            ctx.request_repaint();
        }
        Action::UndoTurn => {
            if let Some((uid, d)) = app.ui.agent_chat.turn.take()
                && uid == app.doc_uid
            {
                app.checkpoint("Undo agent turn");
                app.doc = d;
                app.anim.rebase();
                app.selection.retain(|id| app.doc.get(*id).is_some());
                app.notify("Undid the agent's last turn (Ctrl+Z brings it back)");
            }
        }
    }
}

fn send(app: &mut App) {
    let text = app.ui.agent_chat.input.trim().to_string();
    if text.is_empty() {
        return;
    }
    let Some(chat) = &app.acp else { return };
    let (first, images) = (chat.client.turns == 0, chat.client.images);
    let mut blocks: Vec<Value> = Vec::new();
    let mut attachments = Vec::new();
    if first && app.settings.acp.canvas_tools {
        blocks.push(json!({"type": "text", "text": crate::acp::BRIEFING}));
    }
    if app.settings.acp.attach_selection && !app.selection.is_empty() {
        let (summary, n) = selection_summary(app);
        blocks.push(json!({"type": "text", "text": summary}));
        attachments.push(format!("{n} selected"));
        if images && let Ok((png, ..)) = app.selection_png(2.0, 1024.0) {
            use base64::Engine;
            blocks.push(json!({"type": "image", "mimeType": "image/png", "data": base64::engine::general_purpose::STANDARD.encode(png)}));
            attachments.push("picture".into());
        }
    }
    let mentions = std::mem::take(&mut app.ui.agent_chat.mentions);
    if let Some(ctx) = agent_link::context(app, &text, &mentions) {
        blocks.push(json!({"type": "text", "text": ctx}));
        attachments.push("mentions".into());
    }
    blocks.push(json!({"type": "text", "text": text}));
    app.ui.agent_chat.input.clear();
    app.ui.agent_chat.dismissed = None;
    app.ui.agent_chat.turn = Some((app.doc_uid, app.doc.clone()));
    if let Some(chat) = &mut app.acp {
        chat.client.prompt(text, attachments, blocks);
    }
}

/// The selection as text for the agent: ids, names, kinds and bounds.
pub fn selection_summary(app: &mut App) -> (String, usize) {
    let ids = app.selection.clone();
    let mut lines = Vec::new();
    for id in &ids {
        let Some(s) = app.doc.get(*id).cloned() else { continue };
        let b = app.cache.update(&s, &mut app.fonts).bounds;
        let name = if s.name.is_empty() { s.kind.type_name().to_string() } else { s.name.clone() };
        let bounds = b.map(|b| format!(" at x {:.0}, y {:.0}, {:.0} × {:.0} px", b.x0, b.y0, b.width(), b.height())).unwrap_or_default();
        lines.push(format!("- id {id}: \"{name}\" ({}){bounds}", s.kind.type_name()));
    }
    let n = lines.len();
    (format!("The user has {n} shape(s) selected in mtzdVector (document coordinates):\n{}", lines.join("\n")), n)
}

fn body(ui: &mut Ui, st: &mut ChatUi, client: Option<&Client>, log: Option<&std::collections::VecDeque<String>>, info: &Info, actions: &mut Vec<Action>) {
    header(ui, st, client, actions);
    if info.canvas_warning {
        ui.label(RichText::new(format!("{}  The agent can't edit this window: turn on \"Let AI agents use this window\" in Preferences", icon::WARNING)).size(theme::FONT_SM).color(TEXT_DIM));
    }
    ui.separator();
    // The list takes what the message box (as tall as last frame) leaves.
    let composer_h = if st.composer_h > 0.0 {
        st.composer_h
    } else {
        90.0
    };
    let list_h = (ui.available_height() - composer_h).max(80.0);
    egui::ScrollArea::vertical().max_height(list_h).auto_shrink([false, false]).stick_to_bottom(true).show(ui, |ui| {
        ui.spacing_mut().item_spacing.y = 8.0;
        if let Some(e) = &st.error {
            failure(ui, e, info.builtin, actions);
        } else if info.builtin && client.is_none() {
            setup_card(ui, st.setup.status.as_ref());
        }
        match client {
            None => {}
            Some(c) => {
                if c.entries.is_empty() && c.state == State::Ready {
                    ui.add_space(30.0);
                    ui.vertical_centered(|ui| {
                        ui.label(RichText::new(icon::SPARKLE).size(28.0).color(TEXT_FAINT));
                        ui.label(RichText::new(format!("Ask {} to draw or change something", c.agent_name)).size(theme::FONT_LG).color(TEXT_DIM));
                        ui.label(RichText::new("It sees the open document and your selection; every change can be undone.").size(theme::FONT_SM).color(TEXT_FAINT));
                    });
                }
                for (i, e) in c.entries.iter().enumerate() {
                    entry(ui, i, e, info, actions);
                }
                if info.undo_turn {
                    let r = ui.add(egui::Button::new(RichText::new(format!("{}  Undo this turn", icon::ARROW_COUNTER_CLOCKWISE)).size(theme::FONT_MD).color(theme::AGENT)).stroke(Stroke::new(1.0, theme::AGENT.gamma_multiply(0.5))));
                    if super::widgets::tip(r, "Put the document back as it was before your last message (one undo step; edits you made meanwhile go too)", None).clicked() {
                        actions.push(Action::UndoTurn);
                    }
                }
                match &c.state {
                    State::Starting => {
                        ui.horizontal(|ui| {
                            ui.add(egui::Spinner::new().size(14.0));
                            ui.label(RichText::new("Starting the agent…").size(theme::FONT_SM).color(TEXT_DIM));
                        });
                    }
                    State::NeedsAuth => login(ui, c, st, actions),
                    State::Working if !c.pending_permission() => {
                        ui.horizontal(|ui| {
                            ui.add(egui::Spinner::new().size(14.0));
                            ui.label(RichText::new("Working…").size(theme::FONT_SM).color(TEXT_DIM));
                        });
                    }
                    State::Failed(e) => failure(ui, e, info.builtin, actions),
                    _ => {}
                }
            }
        }
        if st.show_log
            && let Some(log) = log
        {
            ui.label(RichText::new("Agent log").size(theme::FONT_SM).strong().color(TEXT_DIM));
            let text: String = log.iter().map(|l| format!("{l}\n")).collect();
            ui.add(egui::Label::new(RichText::new(if text.is_empty() { "(empty)".into() } else { text }).monospace().size(10.5).color(TEXT_DIM)).wrap());
        }
    });
    let top = ui.cursor().top();
    composer(ui, st, client, info, actions);
    let h = ui.min_rect().bottom() - top;
    if (h - st.composer_h).abs() > 0.5 {
        st.composer_h = h;
        ui.ctx().request_repaint();
    }
}

fn header(ui: &mut Ui, st: &mut ChatUi, client: Option<&Client>, actions: &mut Vec<Action>) {
    ui.horizontal(|ui| {
        let (dot, text) = match client.map(|c| &c.state) {
            None => (DANGER, "Not running".to_string()),
            Some(State::Starting) => (TEXT_FAINT, "Starting…".into()),
            Some(State::NeedsAuth) => (theme::ANIMATED, "Needs login".into()),
            Some(State::Ready) => (SUCCESS, client.map(|c| c.agent_name.clone()).unwrap_or_default()),
            Some(State::Working) => (ACCENT, format!("{} is working", client.map(|c| c.agent_name.as_str()).unwrap_or("Agent"))),
            Some(State::Failed(_)) => (DANGER, "Stopped".into()),
        };
        let (rect, _) = ui.allocate_exact_size(vec2(10.0, 10.0), egui::Sense::hover());
        ui.painter().circle_filled(rect.center(), 4.0, dot);
        ui.label(RichText::new(text).size(theme::FONT_MD).color(TEXT));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.menu_button(RichText::new(icon::DOTS_THREE).size(16.0), |ui| {
                if ui.checkbox(&mut st.show_log, "Show the agent's log").clicked() {
                    ui.close();
                }
                if ui.button(format!("{}  Agent settings…", icon::GEAR_SIX)).clicked() {
                    actions.push(Action::Setup);
                    ui.close();
                }
            });
            let r = super::widgets::tip(ui.button(RichText::new(icon::NOTE_PENCIL).size(15.0)), "New chat (forgets this conversation)", None);
            if r.clicked() {
                actions.push(Action::NewChat);
            }
            if let Some(u) = client.and_then(|c| c.usage) {
                ui.label(RichText::new(format!("{}% context", (u.0 * 100 / u.1.max(1)))).size(theme::FONT_SM).color(TEXT_FAINT));
            }
        });
    });
    // Mode, model and the agent's other choices.
    if let Some(c) = client
        && !c.config.is_empty()
    {
        // As many to a row as fit at 110 px or more, sharing it (each 200
        // px at most); the rest on the next rows.
        let gap = ui.spacing().item_spacing.x;
        let avail = ui.available_width();
        let fit = (((avail + gap) / (110.0 + gap)).floor() as usize).max(1);
        let per_row = fit.min(c.config.len());
        let per = ((avail - gap * (per_row as f32 - 1.0)) / per_row as f32).min(200.0).floor();
        for row in c.config.chunks(per_row) {
            ui.horizontal(|ui| {
                for o in row {
                    let current = o.values.iter().find(|v| v.0 == o.current).map(|v| v.1.clone()).unwrap_or_else(|| o.current.clone());
                    let glyph = match o.category.as_str() {
                        "mode" => icon::SHIELD_CHECK,
                        "model" => icon::CPU,
                        "thought_level" => icon::BRAIN,
                        _ => icon::SLIDERS_HORIZONTAL,
                    };
                    let mut r = None;
                    let scope = ui.scope(|ui| {
                        r = super::widgets::dropdown_fit(ui, ("acp_opt", &o.id), format!("{glyph}  {current}"), per, |ui| {
                            ui.set_min_width(per.max(160.0));
                            let mut pick = None;
                            for (v, name, desc) in &o.values {
                                let mut r = ui.selectable_label(*v == o.current, name);
                                if !desc.is_empty() {
                                    r = r.on_hover_text(desc);
                                }
                                if r.clicked() {
                                    pick = Some(v.clone());
                                }
                            }
                            pick
                        });
                    });
                    if !o.name.is_empty() {
                        scope.response.on_hover_text(&o.name);
                    }
                    if let Some(Some(v)) = r {
                        actions.push(Action::SetOption(o.id.clone(), v));
                    }
                }
            });
        }
    }
}

fn card(ui: &mut Ui, stroke: Color32, add: impl FnOnce(&mut Ui)) {
    egui::Frame::new().fill(BG_INPUT).stroke(Stroke::new(1.0, stroke)).corner_radius(CornerRadius::same(6)).inner_margin(egui::Margin::symmetric(10, 8)).show(ui, |ui| {
        ui.set_width(ui.available_width());
        add(ui);
    });
}

/// Downloading the built-in agent.
fn setup_card(ui: &mut Ui, status: Option<&crate::acp::bundled::Status>) {
    use crate::acp::bundled::Status;
    card(ui, ACCENT, |ui| {
        ui.label(RichText::new(format!("{}  Setting up Claude", icon::CLOUD_ARROW_DOWN)).size(theme::FONT_LG).strong().color(TEXT));
        ui.label(RichText::new("The first time, mtzdVector downloads the Claude agent (about 250 MB, once; updates come by themselves).").size(theme::FONT_SM).color(TEXT_DIM));
        let mb = |b: u64| b as f64 / 1_048_576.0;
        match status {
            Some(Status::Downloading(got, total)) if *total > 0 => {
                ui.add(egui::ProgressBar::new(*got as f32 / *total as f32).text(format!("{:.0} of {:.0} MB", mb(*got), mb(*total))));
            }
            Some(Status::Downloading(got, _)) => {
                ui.add(egui::ProgressBar::new(0.0).text(format!("{:.0} MB", mb(*got))));
            }
            Some(Status::Unpacking) => {
                ui.horizontal(|ui| {
                    ui.add(egui::Spinner::new().size(14.0));
                    ui.label(RichText::new("Unpacking…").size(theme::FONT_SM).color(TEXT_DIM));
                });
            }
            _ => {
                ui.horizontal(|ui| {
                    ui.add(egui::Spinner::new().size(14.0));
                    ui.label(RichText::new("Looking for the latest version…").size(theme::FONT_SM).color(TEXT_DIM));
                });
            }
        }
    });
}

fn failure(ui: &mut Ui, e: &str, builtin: bool, actions: &mut Vec<Action>) {
    card(ui, DANGER, |ui| {
        ui.label(RichText::new(format!("{}  {e}", icon::WARNING_CIRCLE)).color(DANGER));
        if in_flatpak() && !builtin {
            ui.label(RichText::new("In the Flatpak the agent runs on your system, which needs one-time permission:").size(theme::FONT_SM).color(TEXT_DIM));
            ui.label(RichText::new("flatpak override --user --talk-name=org.freedesktop.Flatpak pro.mtzd.MtzdVector").monospace().size(theme::FONT_SM).color(TEXT));
        }
        ui.horizontal(|ui| {
            if ui.button(format!("{}  Try again", icon::ARROW_CLOCKWISE)).clicked() {
                actions.push(if builtin && crate::acp::bundled::installed().is_none() { Action::Download } else { Action::Restart });
            }
            if ui.button(format!("{}  Agent settings…", icon::GEAR_SIX)).clicked() {
                actions.push(Action::Setup);
            }
        });
    });
}

fn login(ui: &mut Ui, c: &Client, st: &mut ChatUi, actions: &mut Vec<Action>) {
    card(ui, ACCENT, |ui| {
        ui.label(RichText::new(format!("{}  Log in to {}", icon::KEY, c.agent_name)).size(theme::FONT_LG).strong().color(TEXT));
        if let Some(l) = &st.login {
            // Running: the browser has the login page.
            ui.horizontal(|ui| {
                ui.add(egui::Spinner::new().size(14.0));
                ui.label(RichText::new("Finish logging in in your browser…").size(theme::FONT_SM).color(TEXT));
            });
            if let Some(url) = l.url() {
                ui.hyperlink_to(RichText::new(format!("{}  Open the login page", icon::ARROW_SQUARE_OUT)).size(theme::FONT_SM), url);
            }
            ui.label(RichText::new("If the page shows a code, paste it here:").size(theme::FONT_SM).color(TEXT_DIM));
            ui.horizontal(|ui| {
                let r = ui.add(egui::TextEdit::singleline(&mut st.login_code).desired_width(220.0).hint_text("Code"));
                let enter = r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
                if (ui.add_enabled(!st.login_code.trim().is_empty(), egui::Button::new("Send")).clicked() || enter) && !st.login_code.trim().is_empty() {
                    actions.push(Action::LoginCode);
                }
                if ui.button("Cancel").clicked() {
                    actions.push(Action::CancelLogin);
                }
            });
            return;
        }
        ui.label(RichText::new("Log in with your Claude account: the button opens the login page in your browser.").size(theme::FONT_SM).color(TEXT_DIM));
        ui.horizontal_wrapped(|ui| {
            for m in &c.auth_methods {
                let mut r = ui.button(&m.name);
                if !m.description.is_empty() {
                    r = r.on_hover_text(&m.description);
                }
                if r.clicked() {
                    actions.push(if m.kind == "terminal" { Action::Login(m.id.clone()) } else { Action::Auth(m.id.clone()) });
                }
            }
            if ui.button(format!("{}  Try again", icon::ARROW_CLOCKWISE)).clicked() {
                actions.push(Action::Restart);
            }
        });
    });
}

fn entry(ui: &mut Ui, i: usize, e: &Entry, info: &Info, actions: &mut Vec<Action>) {
    match e {
        Entry::User { text, attachments } => {
            egui::Frame::new().fill(theme::BG_ACTIVE).corner_radius(CornerRadius::same(8)).inner_margin(egui::Margin::symmetric(10, 7)).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.add(egui::Label::new(with_mentions(text)).wrap());
                if !attachments.is_empty() {
                    ui.label(RichText::new(format!("{}  {}", icon::PAPERCLIP, attachments.join(" · "))).size(theme::FONT_SM).color(TEXT_DIM));
                }
            });
        }
        Entry::Agent(t) => markdown(ui, t),
        Entry::Thought(t) => {
            egui::CollapsingHeader::new(RichText::new(format!("{}  Thinking", icon::BRAIN)).size(theme::FONT_SM).color(TEXT_FAINT)).id_salt(("acp_thought", i)).show(ui, |ui| {
                ui.add(egui::Label::new(RichText::new(t).size(theme::FONT_SM).italics().color(TEXT_DIM)).wrap());
            });
        }
        Entry::Tool(t) => {
            let (g, c) = match t.status {
                ToolStatus::Pending => (icon::CIRCLE_DASHED, TEXT_FAINT),
                ToolStatus::Running => (icon::CIRCLE_NOTCH, ACCENT),
                ToolStatus::Done => (icon::CHECK_CIRCLE, SUCCESS),
                ToolStatus::Failed => (icon::X_CIRCLE, DANGER),
            };
            let raw: Option<Value> = t.input.as_deref().and_then(|s| serde_json::from_str(s).ok());
            let tool = agent_link::mtzd_tool(&t.title);
            let title = match tool {
                Some(name) => agent_link::friendly(name, raw.as_ref()),
                None if t.title.is_empty() => "Tool".to_string(),
                None => t.title.clone(),
            };
            // Headers don't wrap: one line that fits, the whole title inside.
            let fits = fit_line(ui, &title, 40.0);
            let tint = if t.status == ToolStatus::Failed {
                DANGER
            } else if tool.is_some() {
                theme::AGENT
            } else {
                TEXT_DIM
            };
            let head = RichText::new(format!("{g}  {fits}")).size(theme::FONT_SM).color(tint);
            if t.input.is_none() && t.output.is_empty() {
                ui.label(head.color(c));
            } else {
                egui::CollapsingHeader::new(head).id_salt(("acp_tool", i)).show(ui, |ui| {
                    let full = if fits != title || tool.is_some() { t.title.clone() } else { String::new() };
                    for s in [&full, &t.input.clone().unwrap_or_default(), &t.output] {
                        if !s.is_empty() {
                            ui.add(egui::Label::new(RichText::new(clip(s, 3000)).monospace().size(10.5).color(TEXT_DIM)).wrap());
                        }
                    }
                });
            }
            if let Some((touched, deleted)) = info.claimed.get(&t.id) {
                chips(ui, touched, *deleted, info, actions);
            }
        }
        Entry::Plan(items) => {
            card(ui, BORDER, |ui| {
                ui.label(RichText::new(format!("{}  Plan", icon::LIST_CHECKS)).size(theme::FONT_SM).strong().color(TEXT_DIM));
                for p in items {
                    let (g, c) = match p.status.as_str() {
                        "completed" => (icon::CHECK_SQUARE, SUCCESS),
                        "in_progress" => (icon::CARET_CIRCLE_RIGHT, ACCENT),
                        _ => (icon::SQUARE, TEXT_FAINT),
                    };
                    ui.label(RichText::new(format!("{g}  {}", p.text)).size(theme::FONT_SM).color(if c == TEXT_FAINT { TEXT } else { c }));
                }
            });
        }
        Entry::Permission(p) => {
            card(ui, if p.answer.is_none() { theme::ANIMATED } else { BORDER }, |ui| {
                ui.add(egui::Label::new(RichText::new(format!("{}  {}", icon::SHIELD_WARNING, p.title)).size(theme::FONT_MD).color(TEXT)).wrap());
                if let Some(d) = &p.detail {
                    egui::CollapsingHeader::new(RichText::new("Details").size(theme::FONT_SM).color(TEXT_DIM)).id_salt(("acp_perm", i)).show(ui, |ui| {
                        ui.add(egui::Label::new(RichText::new(clip(d, 3000)).monospace().size(10.5).color(TEXT_DIM)).wrap());
                    });
                }
                match &p.answer {
                    None => {
                        ui.horizontal_wrapped(|ui| {
                            for o in &p.options {
                                let allow = o.kind.starts_with("allow");
                                let text = RichText::new(&o.name).size(theme::FONT_MD);
                                let b = if allow && o.kind == "allow_once" { egui::Button::new(text.color(Color32::WHITE)).fill(ACCENT) } else { egui::Button::new(text) };
                                if ui.add(b).clicked() {
                                    actions.push(Action::Answer(i, o.id.clone()));
                                }
                            }
                        });
                    }
                    Some(a) => {
                        let name = p.options.iter().find(|o| &o.id == a).map(|o| o.name.clone()).unwrap_or_else(|| "Cancelled".into());
                        ui.label(RichText::new(name).size(theme::FONT_SM).color(TEXT_FAINT));
                    }
                }
            });
        }
        Entry::Info(t) => {
            ui.label(RichText::new(t).size(theme::FONT_SM).color(TEXT_FAINT));
        }
        Entry::Error(t) => {
            ui.label(RichText::new(format!("{}  {t}", icon::WARNING_CIRCLE)).size(theme::FONT_SM).color(DANGER));
        }
    }
}

/// The first line of `s`, cut with an ellipsis to fit the width left
/// (less `reserve`) at the small font.
fn fit_line(ui: &Ui, s: &str, reserve: f32) -> String {
    let line = s.lines().next().unwrap_or("").trim();
    let chars = ((ui.available_width() - reserve) / (theme::FONT_SM * 0.55)).max(8.0) as usize;
    let more = s.lines().nth(1).is_some();
    if line.chars().count() <= chars && !more { line.to_string() } else { format!("{}…", line.chars().take(chars.saturating_sub(1)).collect::<String>().trim_end()) }
}

/// The layers a tool call touched: click to select and show, hover to
/// outline on the canvas.
fn chips(ui: &mut Ui, ids: &[u64], deleted: usize, info: &Info, actions: &mut Vec<Action>) {
    let live: Vec<u64> = ids.iter().copied().filter(|id| info.names.contains_key(id)).collect();
    if live.is_empty() && deleted == 0 {
        return;
    }
    ui.horizontal_wrapped(|ui| {
        ui.add_space(18.0);
        ui.spacing_mut().item_spacing = vec2(4.0, 4.0);
        const SHOWN: usize = 6;
        for id in live.iter().take(SHOWN) {
            let (name, glyph) = &info.names[id];
            let r = ui.add(egui::Button::new(RichText::new(format!("{glyph} {}", clip(name, 24))).size(theme::FONT_SM).color(theme::AGENT)).fill(theme::AGENT.gamma_multiply(0.12)).stroke(Stroke::NONE).corner_radius(CornerRadius::same(9)));
            if r.hovered() {
                actions.push(Action::HoverLayer(*id));
            }
            if super::widgets::tip(r, "Select it and show it on the canvas", None).clicked() {
                actions.push(Action::SelectLayers(vec![*id]));
            }
        }
        if live.len() > SHOWN {
            let r = ui.add(egui::Button::new(RichText::new(format!("+{} more", live.len() - SHOWN)).size(theme::FONT_SM).color(theme::AGENT)).fill(Color32::TRANSPARENT).stroke(Stroke::NONE));
            if super::widgets::tip(r, "Select them all", None).clicked() {
                actions.push(Action::SelectLayers(live.clone()));
            }
        }
        if deleted > 0 {
            ui.label(RichText::new(format!("{} {deleted} deleted", icon::TRASH)).size(theme::FONT_SM).color(TEXT_FAINT));
        }
    });
}

/// A message with its @mentions picked out.
fn with_mentions(text: &str) -> egui::text::LayoutJob {
    let mut job = egui::text::LayoutJob::default();
    let font = egui::FontId::proportional(theme::FONT_LG);
    let mut rest = text;
    while !rest.is_empty() {
        let at = rest.find('@').unwrap_or(rest.len());
        job.append(&rest[..at], 0.0, egui::TextFormat::simple(font.clone(), TEXT));
        rest = &rest[at..];
        if rest.is_empty() {
            break;
        }
        let end = rest[1..].find(|c: char| c.is_whitespace() || matches!(c, ',' | ';' | '!' | '?' | ')' | '(')).map_or(rest.len(), |e| e + 1);
        let tok = rest[..end].trim_end_matches('.');
        job.append(tok, 0.0, egui::TextFormat { background: theme::AGENT.gamma_multiply(0.15), ..egui::TextFormat::simple(font.clone(), theme::AGENT) });
        rest = &rest[tok.len()..];
    }
    job
}

fn clip(s: &str, n: usize) -> String {
    if s.chars().count() <= n { s.to_string() } else { format!("{}…", s.chars().take(n).collect::<String>()) }
}

/// Just enough Markdown: code fences, headings, bullets, **bold**.
fn markdown(ui: &mut Ui, text: &str) {
    let mut code: Option<String> = None;
    let mut para = String::new();
    let flush = |ui: &mut Ui, para: &mut String| {
        if !para.trim().is_empty() {
            ui.add(egui::Label::new(inline(para.trim_end())).wrap());
        }
        para.clear();
    };
    for line in text.lines() {
        if line.trim_start().starts_with("```") {
            match code.take() {
                Some(c) => {
                    egui::Frame::new().fill(BG_INPUT).corner_radius(CornerRadius::same(4)).inner_margin(egui::Margin::same(6)).show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.add(egui::Label::new(RichText::new(c.trim_end()).monospace().size(11.0).color(TEXT)).wrap());
                    });
                }
                None => {
                    flush(ui, &mut para);
                    code = Some(String::new());
                }
            }
            continue;
        }
        if let Some(c) = &mut code {
            c.push_str(line);
            c.push('\n');
            continue;
        }
        let t = line.trim_start();
        if let Some(h) = t.strip_prefix("### ").or(t.strip_prefix("## ")).or(t.strip_prefix("# ")) {
            flush(ui, &mut para);
            ui.label(RichText::new(h).size(theme::FONT_LG + 1.0).strong().color(TEXT));
        } else if let Some(b) = t.strip_prefix("- ").or(t.strip_prefix("* ")) {
            flush(ui, &mut para);
            ui.horizontal_top(|ui| {
                ui.label(RichText::new("•").color(TEXT_DIM));
                ui.add(egui::Label::new(inline(b)).wrap());
            });
        } else if t.is_empty() {
            flush(ui, &mut para);
        } else {
            para.push_str(line);
            para.push('\n');
        }
    }
    if let Some(c) = code {
        ui.add(egui::Label::new(RichText::new(c).monospace().size(11.0)).wrap());
    }
    flush(ui, &mut para);
}

/// **bold** and `code` spans.
fn inline(s: &str) -> egui::text::LayoutJob {
    let mut job = egui::text::LayoutJob::default();
    let base = egui::TextFormat { font_id: egui::FontId::proportional(theme::FONT_LG), color: TEXT, ..Default::default() };
    let mut bold = false;
    let mut code = false;
    let mut cur = String::new();
    let push = |job: &mut egui::text::LayoutJob, cur: &mut String, bold: bool, code: bool| {
        if cur.is_empty() {
            return;
        }
        let mut f = base.clone();
        if code {
            f.font_id = egui::FontId::monospace(theme::FONT_MD);
            f.background = BG_INPUT;
        }
        if bold {
            f.color = Color32::WHITE;
        }
        job.append(cur, 0.0, f);
        cur.clear();
    };
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '`' {
            push(&mut job, &mut cur, bold, code);
            code = !code;
        } else if c == '*' && !code && chars.peek() == Some(&'*') {
            chars.next();
            push(&mut job, &mut cur, bold, code);
            bold = !bold;
        } else {
            cur.push(c);
        }
    }
    push(&mut job, &mut cur, bold, code);
    job
}

const PICKER_ROWS: usize = 7;

/// Replace the `@query` being typed with `m`'s token.
fn pick(st: &mut ChatUi, ui: &Ui, id: egui::Id, m: &Mention) {
    if let Some(q) = agent_link::typing_query(&st.input) {
        let cut = st.input.len() - q.len() - 1;
        st.input.truncate(cut);
    }
    st.input.push_str(&m.token);
    st.input.push(' ');
    if !st.mentions.contains(m) {
        st.mentions.push(m.clone());
    }
    st.pick = 0;
    // Cursor to the end.
    if let Some(mut state) = egui::text_edit::TextEditState::load(ui.ctx(), id) {
        let end = egui::text::CCursor::new(st.input.chars().count());
        state.cursor.set_char_range(Some(egui::text::CCursorRange::one(end)));
        state.store(ui.ctx(), id);
    }
}

fn composer(ui: &mut Ui, st: &mut ChatUi, client: Option<&Client>, info: &Info, actions: &mut Vec<Action>) {
    let state = client.map(|c| c.state.clone());
    let ready = state == Some(State::Ready);
    let working = state == Some(State::Working);
    ui.separator();
    if info.attach && info.selected > 0 {
        ui.label(RichText::new(format!("{}  Sends your selection ({} shape{})", icon::PAPERCLIP, info.selected, if info.selected == 1 { "" } else { "s" })).size(theme::FONT_SM).color(TEXT_DIM));
    }
    let id = egui::Id::new("acp_input");
    // The @ picker: ↑ ↓ choose, Enter / Tab take, Esc closes.
    let rows = &info.candidates[..info.candidates.len().min(PICKER_ROWS)];
    if !rows.is_empty() {
        st.pick = st.pick.min(rows.len() - 1);
        if ui.memory(|m| m.has_focus(id)) {
            let (down, up, take, close) = ui.input_mut(|i| {
                (
                    i.consume_key(Modifiers::NONE, Key::ArrowDown),
                    i.consume_key(Modifiers::NONE, Key::ArrowUp),
                    i.consume_key(Modifiers::NONE, Key::Enter) || i.consume_key(Modifiers::NONE, Key::Tab),
                    i.consume_key(Modifiers::NONE, Key::Escape),
                )
            });
            if down {
                st.pick = (st.pick + 1) % rows.len();
            }
            if up {
                st.pick = (st.pick + rows.len() - 1) % rows.len();
            }
            if take {
                pick(st, ui, id, &rows[st.pick].mention);
            } else if close {
                st.dismissed = Some(st.input.clone());
            }
        }
        let rows = &info.candidates[..info.candidates.len().min(PICKER_ROWS)];
        if agent_link::typing_query(&st.input).is_some() && st.dismissed.as_deref() != Some(st.input.as_str()) {
            egui::Frame::new().fill(theme::BG_INPUT).stroke(Stroke::new(1.0, BORDER)).corner_radius(CornerRadius::same(6)).inner_margin(egui::Margin::same(3)).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.spacing_mut().item_spacing.y = 0.0;
                let mut chosen = None;
                for (k, c) in rows.iter().enumerate() {
                    let on = k == st.pick;
                    let (rect, r) = ui.allocate_exact_size(vec2(ui.available_width(), 24.0), egui::Sense::click());
                    if on || r.hovered() {
                        ui.painter().rect_filled(rect, 4.0, if on { theme::AGENT.gamma_multiply(0.18) } else { theme::BG_HOVER });
                    }
                    let y = rect.center().y;
                    let p = ui.painter();
                    p.text(egui::pos2(rect.left() + 8.0, y), egui::Align2::LEFT_CENTER, c.glyph, egui::FontId::proportional(13.0), theme::AGENT);
                    p.text(egui::pos2(rect.left() + 28.0, y), egui::Align2::LEFT_CENTER, clip(&c.label, 40), egui::FontId::proportional(theme::FONT_MD), TEXT);
                    p.text(egui::pos2(rect.right() - 8.0, y), egui::Align2::RIGHT_CENTER, &c.detail, egui::FontId::proportional(theme::FONT_SM), TEXT_FAINT);
                    if r.clicked() {
                        chosen = Some(c.mention.clone());
                    }
                }
                if let Some(m) = chosen {
                    pick(st, ui, id, &m);
                    st.focus_input = true;
                }
            });
        }
    }
    // Enter sends, Shift+Enter breaks the line.
    if ui.memory(|m| m.has_focus(id)) && ready && !st.input.trim().is_empty() && ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Enter)) {
        actions.push(Action::Send);
    }
    ui.horizontal(|ui| {
        let w = ui.available_width() - 40.0;
        let hint = client.map(|c| format!("Ask {}…", if c.agent_name.is_empty() { "the agent" } else { &c.agent_name })).unwrap_or_else(|| "Ask the agent…".into());
        let hint = format!("{hint}   @ to mention");
        let r = ui.add(egui::TextEdit::multiline(&mut st.input).id(id).hint_text(hint).desired_rows(3).desired_width(w).font(egui::FontId::proportional(theme::FONT_LG)));
        if std::mem::take(&mut st.focus_input) {
            r.request_focus();
        }
        ui.vertical(|ui| {
            if working {
                let r = ui.add(egui::Button::new(RichText::new(icon::STOP).size(16.0).color(Color32::WHITE)).fill(DANGER).min_size(vec2(32.0, 32.0)));
                if super::widgets::tip(r, "Stop", None).clicked() {
                    actions.push(Action::Cancel);
                }
            } else {
                let can = ready && !st.input.trim().is_empty();
                let r = ui.add_enabled(can, egui::Button::new(RichText::new(icon::PAPER_PLANE_RIGHT).size(16.0).color(Color32::WHITE)).fill(ACCENT).min_size(vec2(32.0, 32.0)));
                if super::widgets::tip(r, "Send (Enter)", None).clicked() {
                    actions.push(Action::Send);
                }
            }
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// A ready client offering the options Claude's adapter does.
    fn client() -> Client {
        let sent = std::sync::Arc::new(std::sync::Mutex::new(Vec::<serde_json::Value>::new()));
        let s = sent.clone();
        let mut c = Client::new(
            Box::new(move |v: &serde_json::Value| {
                s.lock().unwrap().push(v.clone());
                Ok(())
            }),
            "/tmp".into(),
            vec![],
            None,
        );
        c.start();
        let reply = |c: &mut Client, r: serde_json::Value| {
            let id = sent.lock().unwrap().last().unwrap()["id"].clone();
            c.handle(json!({"jsonrpc": "2.0", "id": id, "result": r}));
        };
        reply(
            &mut c,
            json!({"protocolVersion": 1, "agentInfo": {"name": "x", "title": "Claude Agent"}}),
        );
        reply(
            &mut c,
            json!({"sessionId": "s1", "configOptions": [
            {"id": "model", "name": "Model", "category": "model", "type": "select", "currentValue": "d", "options": [{"value": "d", "name": "Default (recommended)"}]},
            {"id": "t", "name": "Thinking", "category": "thought_level", "type": "select", "currentValue": "d", "options": [{"value": "d", "name": "Default"}]},
            {"id": "e", "name": "Effort", "type": "select", "currentValue": "off", "options": [{"value": "off", "name": "Off"}]}]}),
        );
        assert_eq!(c.state, State::Ready);
        c
    }

    /// Laid out like the OS window: nothing reaches past its right edge.
    #[test]
    fn agent_window_fits_its_width() {
        let c = client();
        for w in [320.0_f32, 460.0, 600.0] {
            let ctx = egui::Context::default();
            super::super::theme::setup(&ctx);
            let mut st = ChatUi::default();
            let info = Info {
                selected: 0,
                attach: false,
                canvas_warning: false,
                candidates: Vec::new(),
                names: HashMap::new(),
                claimed: HashMap::new(),
                undo_turn: false,
                builtin: true,
            };
            let mut used = egui::Rect::NOTHING;
            let mut inner_rect = egui::Rect::NOTHING;
            for _ in 0..3 {
                let input = egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(w, 680.0),
                    )),
                    ..Default::default()
                };
                let mut out = ctx.run_ui(input, |ui| {
                    let rect = ui.max_rect();
                    inner_rect = rect.shrink(10.0);
                    let mut inner = ui.new_child(egui::UiBuilder::new().max_rect(inner_rect));
                    body(&mut inner, &mut st, Some(&c), None, &info, &mut Vec::new());
                    used = inner.min_rect();
                });
                out.textures_delta.clear();
            }
            assert!(
                used.right() <= inner_rect.right() + 0.5,
                "{w} px window: content reaches {} past {}",
                used.right(),
                inner_rect.right()
            );
        }
    }
}
