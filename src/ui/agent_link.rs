//! How the Agent window ties into the app: @mentions of layers, their
//! properties, artboards and colour keys (sent with ids and current
//! values), plain names for the agent's tool calls, and which layers each
//! call touched (from the MCP activity log).

use egui_phosphor::regular as icon;
use serde_json::Value;

use crate::app::App;
use crate::document::Shape;

#[derive(Clone, Debug, PartialEq)]
pub enum Target {
    /// The selection when the mention was made.
    Selection(Vec<u64>),
    Layer(u64),
    /// A property of a layer: (layer, JSON key, label).
    Prop(u64, String, String),
    Artboard(u64),
    ColorKey(u64),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Mention {
    /// As typed in the message: `@Star`, `@Star.fill`, `@selection`.
    pub token: String,
    pub target: Target,
}

/// A picker row.
#[derive(Clone, Debug)]
pub struct Candidate {
    pub glyph: &'static str,
    pub label: String,
    pub detail: String,
    pub mention: Mention,
}

/// Layer properties that can be mentioned: (JSON key, label).
pub const PROPS: [(&str, &str); 13] = [
    ("fill", "Fill"),
    ("stroke", "Stroke"),
    ("opacity", "Opacity"),
    ("blend", "Blend mode"),
    ("outlines", "Outlines"),
    ("extrude", "3D extrusion"),
    ("shadow", "Drop shadow"),
    ("inner_shadow", "Inner shadow"),
    ("blur", "Blur"),
    ("blur_keep_edges", "Blur keeps edges"),
    ("kind", "Geometry"),
    ("transform", "Transform"),
    ("anim", "Animation"),
];

pub fn layer_name(s: &Shape) -> String {
    if s.name.is_empty() { s.kind.type_name().to_string() } else { s.name.clone() }
}

/// `@Name` (spaces become `_`), with `#id` when another layer has that name.
fn layer_token(app: &App, s: &Shape) -> String {
    let name = layer_name(s);
    let base: String = name.chars().map(|c| if c.is_whitespace() { '_' } else { c }).collect();
    let twins = app.doc.all_ids().into_iter().filter_map(|id| app.doc.get(id)).filter(|o| layer_name(o) == name).count();
    if twins > 1 { format!("@{base}#{}", s.id) } else { format!("@{base}") }
}

fn plain(name: &str) -> String {
    name.chars().map(|c| if c.is_whitespace() { '_' } else { c }).collect()
}

/// A property's current value as JSON (None: unset, empty, default).
fn prop_value(s: &Shape, key: &str) -> Option<Value> {
    let v = serde_json::to_value(s).ok()?;
    let p = v.get(key)?.clone();
    match &p {
        Value::Null => None,
        Value::Array(a) if a.is_empty() => None,
        Value::Number(n) if key == "blur" && n.as_f64() == Some(0.0) => None,
        Value::String(b) if key == "blend" && b == "Normal" => None,
        _ => Some(p),
    }
}

/// The mention for layer `id`.
pub fn layer_mention(app: &App, id: u64) -> Option<Mention> {
    let s = app.doc.get(id)?;
    Some(Mention { token: layer_token(app, s), target: Target::Layer(id) })
}

/// What `@query` can complete to, best first.
pub fn candidates(app: &App, query: &str) -> Vec<Candidate> {
    let q = query.to_lowercase();
    let fits = |c: &Candidate| q.is_empty() || c.label.to_lowercase().contains(&q) || c.mention.token.to_lowercase().contains(&q);
    let mut out = Vec::new();
    let sel: Vec<u64> = app.selection.iter().copied().filter(|id| app.doc.get(*id).is_some()).collect();
    if !sel.is_empty() {
        out.push(Candidate { glyph: icon::SELECTION, label: "Selection".into(), detail: format!("{} layer{}", sel.len(), if sel.len() == 1 { "" } else { "s" }), mention: Mention { token: "@selection".into(), target: Target::Selection(sel.clone()) } });
    }
    // Properties of the selected layer.
    if let [id] = sel[..]
        && let Some(s) = app.doc.get(id)
    {
        let tok = layer_token(app, s);
        for (key, label) in PROPS {
            if prop_value(s, key).is_some() {
                out.push(Candidate { glyph: icon::SLIDERS_HORIZONTAL, label: format!("{} › {label}", layer_name(s)), detail: "property".into(), mention: Mention { token: format!("{tok}.{key}"), target: Target::Prop(id, key.into(), label.into()) } });
            }
        }
    }
    // Layers: selected first, then the rest top-down.
    let mut ids = sel.clone();
    for id in app.doc.all_ids() {
        if !ids.contains(&id) {
            ids.push(id);
        }
    }
    for id in ids {
        let Some(s) = app.doc.get(id) else { continue };
        out.push(Candidate { glyph: crate::ui::studio::kind_icon(&s.kind), label: layer_name(s), detail: s.kind.type_name().to_lowercase(), mention: Mention { token: layer_token(app, s), target: Target::Layer(id) } });
    }
    for a in &app.doc.artboards {
        out.push(Candidate { glyph: icon::FRAME_CORNERS, label: a.name.clone(), detail: format!("artboard {:.0} × {:.0}", a.w, a.h), mention: Mention { token: format!("@{}", plain(&a.name)), target: Target::Artboard(a.id) } });
    }
    for k in &app.doc.colors {
        out.push(Candidate { glyph: icon::SWATCHES, label: k.name.clone(), detail: format!("colour key {}", k.color.to_hex()), mention: Mention { token: format!("@{}", plain(&k.name)), target: Target::ColorKey(k.id) } });
    }
    out.retain(fits);
    out
}

/// The mentions still in `text`, as context for the agent (None if none).
pub fn context(app: &mut App, text: &str, mentions: &[Mention]) -> Option<String> {
    let mut lines = Vec::new();
    let mut seen = Vec::new();
    for m in mentions {
        if !contains_token(text, &m.token) || seen.contains(&m.token) {
            continue;
        }
        seen.push(m.token.clone());
        let line = match &m.target {
            Target::Selection(ids) => {
                let layers: Vec<String> = ids.iter().filter_map(|id| describe_layer(app, *id)).collect();
                format!("{}: the selection when mentioned, {} layer(s):\n  {}", m.token, layers.len(), layers.join("\n  "))
            }
            Target::Layer(id) => match describe_layer(app, *id) {
                Some(d) => format!("{}: {d}", m.token),
                None => format!("{}: a layer that no longer exists (id {id})", m.token),
            },
            Target::Prop(id, key, label) => match app.doc.get(*id) {
                Some(s) => {
                    let v = match (key.as_str(), &s.fill, &s.stroke) {
                        ("fill", Some(crate::document::Paint::Solid(c)), _) => solid(*c),
                        ("stroke", _, Some(st)) => format!("{}, {:.2} px wide; {}", solid(st.color), st.width, clip(&serde_json::to_string(st).unwrap_or_default(), 1200)),
                        _ => prop_value(s, key).map(|v| clip(&v.to_string(), 1500)).unwrap_or_else(|| "not set".into()),
                    };
                    format!("{}: the {} ({key}) of layer id {id} \"{}\" = {v}", m.token, label.to_lowercase(), layer_name(s))
                }
                None => format!("{}: a property of a layer that no longer exists (id {id})", m.token),
            },
            Target::Artboard(id) => match app.doc.artboard(*id) {
                Some(a) => format!("{}: artboard id {id} \"{}\" at x {:.0}, y {:.0}, {:.0} × {:.0} px, background {}", m.token, a.name, a.x, a.y, a.w, a.h, a.background.to_hex()),
                None => format!("{}: an artboard that no longer exists", m.token),
            },
            Target::ColorKey(id) => match app.doc.color_key(*id) {
                Some(k) => format!("{}: colour key id {id} \"{}\" = {} (layers linked to it change with it)", m.token, k.name, k.color.to_hex()),
                None => format!("{}: a colour key that no longer exists", m.token),
            },
        };
        lines.push(format!("- {line}"));
    }
    (!lines.is_empty()).then(|| format!("{}\n{}", crate::acp::MENTIONS_PREFIX, lines.join("\n")))
}

/// `#RRGGBB`, with the opacity when not opaque.
fn solid(c: crate::document::Rgba) -> String {
    if c.a < 1.0 { format!("{} at {:.0}% opacity", c.with_alpha(1.0).to_hex(), c.a * 100.0) } else { c.to_hex() }
}

fn describe_layer(app: &mut App, id: u64) -> Option<String> {
    let s = app.doc.get(id)?.clone();
    let b = app.cache.update(&s, &mut app.fonts).bounds;
    let bounds = b.map(|b| format!(" at x {:.0}, y {:.0}, {:.0} × {:.0} px", b.x0, b.y0, b.width(), b.height())).unwrap_or_default();
    let parent = app.doc.parent_of(id).and_then(|p| app.doc.get(p)).map(|p| format!(", inside \"{}\" (id {})", layer_name(p), p.id)).unwrap_or_default();
    Some(format!("layer id {id} \"{}\" ({}){bounds}{parent}", layer_name(&s), s.kind.type_name()))
}

fn clip(s: &str, n: usize) -> String {
    if s.len() <= n { s.to_string() } else { format!("{}…", &s[..s.floor_char_boundary(n)]) }
}

/// `token` appears in `text` as a whole word.
pub fn contains_token(text: &str, token: &str) -> bool {
    let mut from = 0;
    while let Some(i) = text[from..].find(token) {
        let end = from + i + token.len();
        let mut rest = text[end..].chars();
        let longer = match rest.next() {
            None => false,
            Some(c) if c.is_alphanumeric() || c == '_' || c == '#' => true,
            // `@Star.fill` is another token; `@Star.` ends a sentence.
            Some('.') => rest.next().is_some_and(|c| c.is_alphanumeric()),
            Some(_) => false,
        };
        if !longer {
            return true;
        }
        from = end;
    }
    false
}

/// The `@query` being typed at the end of `text`, if any.
pub fn typing_query(text: &str) -> Option<&str> {
    let last = text.rsplit(char::is_whitespace).next()?;
    let q = last.strip_prefix('@')?;
    (!q.contains('@')).then_some(q)
}

/// Pair the chat's mtzd-vector tool calls with the calls the app served
/// (`activity`, newest first): each takes the oldest unclaimed call of the
/// same tool from `floor` on. Fills `claimed` (tool call id -> touched
/// layers, deleted count).
pub fn link(
    entries: &[crate::acp::Entry],
    activity: &std::collections::VecDeque<crate::mcp::live::Activity>,
    floor: u64,
    claimed: &mut std::collections::HashMap<String, (Vec<u64>, usize)>,
    claimed_seqs: &mut std::collections::HashSet<u64>,
) {
    use crate::acp::{Entry, ToolStatus};
    for e in entries {
        let Entry::Tool(t) = e else { continue };
        if claimed.contains_key(&t.id) || matches!(t.status, ToolStatus::Pending) {
            continue;
        }
        let Some(tool) = mtzd_tool(&t.title) else { continue };
        if let Some(a) = activity.iter().rev().find(|a| a.seq >= floor && a.tool == tool && !claimed_seqs.contains(&a.seq)) {
            claimed_seqs.insert(a.seq);
            claimed.insert(t.id.clone(), (a.touched.clone(), a.deleted));
        }
    }
}

/// The mtzd-vector tool behind an ACP tool call title (`mtzd-vector: add_svg`,
/// `mcp__mtzd-vector__add_svg`).
pub fn mtzd_tool(title: &str) -> Option<&str> {
    let after = title.split_once("mtzd-vector").or_else(|| title.split_once("mtzd_vector"))?.1;
    let name = after.trim_start_matches(['_', ':', ' ', '.']).split_whitespace().next()?;
    let name = name.trim_end_matches([')', ',', ':']);
    (!name.is_empty()).then_some(name)
}

/// A plain description of a tool call.
pub fn friendly(tool: &str, input: Option<&Value>) -> String {
    let arg = |k: &str| input.and_then(|v| v.get(k)).and_then(Value::as_str).map(str::to_string);
    match tool {
        "get_state" | "get_document" => "Looked at the document".into(),
        "get_shapes" => "Read layer details".into(),
        "add_svg" => "Drew shapes".into(),
        "add_shape" => "Added a shape".into(),
        "add_icon" => format!("Added an icon{}", arg("icon").map(|i| format!(" ({i})")).unwrap_or_default()),
        "update_shapes" | "patch_document" => "Edited layers".into(),
        "delete_shapes" => "Deleted layers".into(),
        "arrange" => "Arranged layers".into(),
        "auto_layout" => "Made an auto layout".into(),
        "render" => "Rendered a preview".into(),
        "screenshot" => "Looked at the window".into(),
        "run_command" => format!("Ran {}", arg("command").unwrap_or_else(|| "a command".into())),
        "select" => "Selected layers".into(),
        "set_tool" => "Switched tools".into(),
        "set_view" => "Moved the view".into(),
        "animate" => "Animated layers".into(),
        "clear_animation" => "Removed keys".into(),
        "set_timeline" => "Set up the timeline".into(),
        "seek" => "Moved the playhead".into(),
        "playback" => "Played the animation".into(),
        "export" => format!("Exported{}", arg("path").map(|p| format!(" {}", p.rsplit('/').next().unwrap_or(&p))).unwrap_or_default()),
        "create_component" => "Made a component".into(),
        "instantiate" => "Placed component instances".into(),
        "new_document" => "Started a new document".into(),
        "open_file" | "place_file" => "Opened a file".into(),
        "save" => "Saved".into(),
        "set_artboard" => "Changed the artboard".into(),
        "ui_click" | "ui_type" | "input" => "Used the interface".into(),
        "ui_tree" => "Read the interface".into(),
        "help" => "Read the tool guide".into(),
        "list_fonts" => "Listed fonts".into(),
        "list_commands" => "Listed commands".into(),
        t => t.replace('_', " "),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::document::{Paint, Rgba, ShapeKind};

    fn app() -> (App, u64, u64, u64) {
        let mut app = App::new(egui::Context::default(), None);
        let mut star = Shape::new(ShapeKind::Star { w: 100.0, h: 100.0, points: 5, inner: 0.5, corner: 0.0 });
        star.name = "Gold star".into();
        star.fill = Some(Paint::Solid(Rgba::rgb(1.0, 0.8, 0.0)));
        star.transform = kurbo::Affine::translate((10.0, 20.0));
        let a = app.doc.add_shape(star);
        // Two layers called "Box": tokens tell them apart.
        let b = app.doc.add_shape(Shape::new(ShapeKind::Rect { w: 10.0, h: 10.0, radii: [0.0; 4] }));
        let c = app.doc.add_shape(Shape::new(ShapeKind::Rect { w: 20.0, h: 20.0, radii: [0.0; 4] }));
        for id in [b, c] {
            let mut s = app.doc.get(id).unwrap().clone();
            s.name = "Box".into();
            app.doc.replace(s);
        }
        app.doc.add_color_key("Brand red", Rgba::rgb(1.0, 0.0, 0.0));
        (app, a, b, c)
    }

    #[test]
    fn picker_offers_selection_properties_layers_and_keys() {
        let (mut app, star, b, _) = app();
        app.selection = vec![star];
        let all = candidates(&app, "");
        assert_eq!(all[0].mention.token, "@selection");
        assert!(all.iter().any(|c| c.mention.token == "@Gold_star.fill" && matches!(&c.mention.target, Target::Prop(id, k, _) if *id == star && k == "fill")));
        assert!(!all.iter().any(|c| c.mention.token == "@Gold_star.extrude"), "unset properties aren't offered");
        // The selected layer comes before the others.
        let layers: Vec<&str> = all.iter().filter(|c| matches!(c.mention.target, Target::Layer(_))).map(|c| c.mention.token.as_str()).collect();
        assert_eq!(layers[0], "@Gold_star");
        assert!(layers.contains(&format!("@Box#{b}").as_str()), "{layers:?}");
        assert!(all.iter().any(|c| c.mention.token == "@Artboard_1"));
        assert!(all.iter().any(|c| c.mention.token == "@Brand_red"));
        // Filtering.
        let reds = candidates(&app, "brand");
        assert_eq!(reds.len(), 1);
        assert!(matches!(reds[0].mention.target, Target::ColorKey(_)));
    }

    #[test]
    fn mentions_go_out_with_ids_and_values() {
        let (mut app, star, ..) = app();
        app.selection = vec![star];
        let m: Vec<Mention> = ["@Gold_star", "@Gold_star.fill", "@Brand_red", "@selection", "@Artboard_1"]
            .iter()
            .map(|t| candidates(&app, "").into_iter().find(|c| c.mention.token == *t).unwrap().mention)
            .collect();
        let text = "Make @Gold_star.fill match @Brand_red, and move @Gold_star.";
        let ctx = context(&mut app, text, &m).unwrap();
        assert!(ctx.starts_with(crate::acp::MENTIONS_PREFIX));
        assert!(ctx.contains(&format!("@Gold_star: layer id {star} \"Gold star\" (Star) at x ")), "{ctx}");
        assert!(ctx.contains(&format!("@Gold_star.fill: the fill (fill) of layer id {star} \"Gold star\" = #FFCC00")), "{ctx}");
        assert!(ctx.contains("\"Brand red\" = #FF0000"), "{ctx}");
        assert!(!ctx.contains("@selection") && !ctx.contains("@Artboard_1"), "only mentions still in the text: {ctx}");
        assert!(context(&mut app, "nothing here", &m).is_none());
    }

    #[test]
    fn tokens_queries_and_tool_names() {
        assert!(contains_token("move @Star.", "@Star"));
        assert!(contains_token("@Star, then", "@Star"));
        assert!(!contains_token("@Star.fill only", "@Star"));
        assert!(!contains_token("@Starfish", "@Star"));
        assert!(contains_token("@Star.fill", "@Star.fill"));
        assert_eq!(typing_query("make @Go"), Some("Go"));
        assert_eq!(typing_query("make @"), Some(""));
        assert_eq!(typing_query("make @Gold_star now"), None);
        assert_eq!(typing_query("mail a@b"), None);
        assert_eq!(mtzd_tool("mtzd-vector: add_svg"), Some("add_svg"));
        assert_eq!(mtzd_tool("mcp__mtzd-vector__update_shapes"), Some("update_shapes"));
        assert_eq!(mtzd_tool("Read /tmp/x"), None);
        assert_eq!(friendly("run_command", Some(&serde_json::json!({"command": "Union"}))), "Ran Union");
        assert_eq!(friendly("add_svg", None), "Drew shapes");
    }

    #[test]
    fn tool_calls_pair_with_what_they_did() {
        use crate::acp::{Entry, ToolCall, ToolStatus};
        use crate::mcp::live::Activity;
        let tool = |id: &str, title: &str, status| Entry::Tool(ToolCall { id: id.into(), title: title.into(), kind: "other".into(), status, output: String::new(), input: None });
        let act = |seq, tool: &str, touched: Vec<u64>| Activity { seq, at: std::time::Instant::now(), client: "c".into(), tool: tool.into(), error: None, touched, deleted: 0 };
        // Newest first, like the log; seq 1 is from before the chat.
        let log: std::collections::VecDeque<Activity> = vec![act(5, "add_svg", vec![9]), act(4, "update_shapes", vec![3]), act(3, "add_svg", vec![7, 8]), act(1, "add_svg", vec![1])].into();
        let entries = vec![
            tool("a", "mtzd-vector: add_svg", ToolStatus::Done),
            tool("b", "Read file", ToolStatus::Done),
            tool("c", "mtzd-vector: update_shapes", ToolStatus::Done),
            tool("d", "mtzd-vector: add_svg", ToolStatus::Done),
            tool("e", "mtzd-vector: add_svg", ToolStatus::Pending),
        ];
        let (mut claimed, mut seqs) = (Default::default(), Default::default());
        link(&entries, &log, 2, &mut claimed, &mut seqs);
        let c: &std::collections::HashMap<String, (Vec<u64>, usize)> = &claimed;
        assert_eq!(c["a"].0, vec![7, 8]);
        assert_eq!(c["c"].0, vec![3]);
        assert_eq!(c["d"].0, vec![9]);
        assert!(!c.contains_key("b") && !c.contains_key("e"));
    }
}
