//! ACP (Agent Client Protocol) client: chat with an agent (Claude through
//! `@agentclientprotocol/claude-agent-acp`, downloaded as a standalone
//! executable by [`bundled`], with the user's Claude login and
//! subscription) in the Agent window.
//!
//! Optional: off until switched on in Preferences (or Help › AI Agents);
//! nothing is spawned before the window is opened. The agent gets this
//! app's MCP server (`--mcp --live`), so it can see and edit the open
//! document like any MCP agent, every change undoable.
//!
//! [`Client`] is the protocol (newline-delimited JSON-RPC 2.0, ACP v1),
//! independent of the transport; [`process`] runs the agent and feeds it.

pub mod bundled;
pub mod process;

use std::collections::HashMap;

use serde_json::{Value, json};

pub const PROTOCOL_VERSION: u64 = 1;
/// No command: the built-in Claude agent ([`bundled`], downloaded on first
/// use; no Node.js or terminal needed).
pub const DEFAULT_COMMAND: &str = "";
/// Earlier defaults (through Node.js), replaced when settings load.
const OLD_DEFAULTS: [&str; 2] = ["npx -y @agentclientprotocol/claude-agent-acp", "npm exec --yes --package=@agentclientprotocol/claude-agent-acp -- claude-agent-acp"];

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct AcpSettings {
    /// The Agent window is offered at all.
    pub enabled: bool,
    /// The agent's command line (any ACP agent); empty for the built-in
    /// Claude agent.
    pub command: String,
    /// Give the agent this app's MCP tools (see and edit the open document).
    pub canvas_tools: bool,
    /// Send the selection (ids, names, bounds and a picture) with prompts.
    pub attach_selection: bool,
    /// The last conversation, picked up again on the next start.
    pub session: Option<SavedSession>,
    /// The Agent window was open (it opens again on the next start).
    pub window_open: bool,
}

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct SavedSession {
    pub id: String,
    /// The folder it ran in (loading needs the same one).
    pub cwd: std::path::PathBuf,
}

/// The first prompt of a session: where it is and what its tools do.
pub const BRIEFING: &str = "You are in mtzdVector, a vector design editor, chatting in its Agent window. \
The `mtzd-vector` MCP tools act on the document open in the user's window, live: get_state to look \
(artboards, layers, ids, bounds), add_svg / add_shape / update_shapes / run_command to draw and edit \
(each edit is one undo step for the user), render to check the result. Work in the document through \
those tools rather than by writing files, unless the user asks for files.";

/// How the selection summary sent with prompts starts.
pub const SELECTION_PREFIX: &str = "The user has ";
pub const SELECTION_MARK: &str = "selected in mtzdVector";
/// How the @mention context sent with prompts starts.
pub const MENTIONS_PREFIX: &str = "Mentioned in this message (mtzdVector ids for the mtzd-vector tools):";

impl Default for AcpSettings {
    fn default() -> Self {
        AcpSettings { enabled: false, command: DEFAULT_COMMAND.into(), canvas_tools: true, attach_selection: true, session: None, window_open: false }
    }
}

impl AcpSettings {
    /// Settings saved with an older default get the current one.
    pub fn migrate(&mut self) {
        if OLD_DEFAULTS.contains(&self.command.trim()) {
            self.command = DEFAULT_COMMAND.into();
        }
    }

    /// The built-in Claude agent rather than a command of the user's.
    pub fn builtin(&self) -> bool {
        self.command.trim().is_empty()
    }
}

/// Split a command line into words (whitespace, '…' and "…" quotes, \ escapes).
pub fn split_command(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut has = false;
    let mut quote: Option<char> = None;
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            // Windows paths are full of backslashes: there they only escape a quote.
            (Some('"') | None, '\\') if !cfg!(windows) || chars.clone().next() == Some('"') => {
                if let Some(n) = chars.next() {
                    cur.push(n);
                }
            }
            (Some(_), c) => cur.push(c),
            (None, '\'' | '"') => {
                quote = Some(c);
                has = true;
            }
            (None, c) if c.is_whitespace() => {
                if has || !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                }
                has = false;
            }
            (None, c) => cur.push(c),
        }
    }
    if has || !cur.is_empty() {
        out.push(cur);
    }
    out
}

#[derive(Clone, Debug, PartialEq)]
pub enum State {
    /// Spawned, handshake running.
    Starting,
    /// The agent wants a login first.
    NeedsAuth,
    Ready,
    /// A prompt turn is running.
    Working,
    Failed(String),
}

#[derive(Clone, Debug, PartialEq)]
pub enum ToolStatus {
    Pending,
    Running,
    Done,
    Failed,
}

#[derive(Clone, Debug)]
pub struct ToolCall {
    pub id: String,
    pub title: String,
    pub kind: String,
    pub status: ToolStatus,
    /// Text output, diffs summarised.
    pub output: String,
    pub input: Option<String>,
}

#[derive(Clone, Debug)]
pub struct PlanItem {
    pub text: String,
    pub status: String,
}

#[derive(Clone, Debug)]
pub struct PermOption {
    pub id: String,
    pub name: String,
    pub kind: String,
}

#[derive(Clone, Debug)]
pub struct Permission {
    /// The agent's request id (answered once).
    pub req: Value,
    pub title: String,
    pub detail: Option<String>,
    pub options: Vec<PermOption>,
    /// The option chosen, or "cancelled".
    pub answer: Option<String>,
}

#[derive(Clone, Debug)]
pub enum Entry {
    User { text: String, attachments: Vec<String> },
    Agent(String),
    Thought(String),
    Tool(ToolCall),
    Plan(Vec<PlanItem>),
    Permission(Permission),
    Info(String),
    Error(String),
}

#[derive(Clone, Debug)]
pub struct AuthMethod {
    pub id: String,
    pub name: String,
    pub description: String,
    /// "agent" (call `authenticate`) or "terminal" (run the agent with args).
    pub kind: String,
    /// For "terminal": the arguments to run the agent's own command with.
    pub args: Vec<String>,
}

/// A select setting the agent offers: mode, model, effort….
#[derive(Clone, Debug)]
pub struct ConfigOption {
    pub id: String,
    /// What it sets ("Model", "Effort"…), for its tooltip.
    pub name: String,
    pub category: String,
    pub current: String,
    /// (value, name, description)
    pub values: Vec<(String, String, String)>,
    /// Set through `session/set_mode` (legacy modes), not `set_config_option`.
    pub legacy_mode: bool,
}

#[derive(Clone, Copy, Debug)]
enum Req {
    Initialize,
    NewSession,
    LoadSession,
    Authenticate,
    Prompt,
    SetConfig,
    SetMode,
}

pub type Sink = Box<dyn FnMut(&Value) -> Result<(), String> + Send>;

pub struct Client {
    out: Sink,
    next_id: u64,
    pending: HashMap<u64, Req>,
    pub state: State,
    pub session: Option<String>,
    pub entries: Vec<Entry>,
    pub agent_name: String,
    pub auth_methods: Vec<AuthMethod>,
    pub config: Vec<ConfigOption>,
    /// Slash commands the agent offers: (name, description).
    pub commands: Vec<(String, String)>,
    /// The agent accepts image blocks.
    pub images: bool,
    /// Tokens used of the context window.
    pub usage: Option<(u64, u64)>,
    cwd: String,
    mcp: Vec<Value>,
    /// Prompts sent in this session (the first one carries the briefing).
    pub turns: usize,
    /// A session to load instead of starting a new one.
    resume: Option<String>,
    /// History is being replayed (session/load).
    loading: Option<String>,
}

impl Client {
    /// `resume`: a session id to load (when the agent can) instead of a new one.
    pub fn new(out: Sink, cwd: String, mcp: Vec<Value>, resume: Option<String>) -> Self {
        Client {
            out,
            next_id: 0,
            pending: HashMap::new(),
            state: State::Starting,
            session: None,
            entries: Vec::new(),
            agent_name: String::new(),
            auth_methods: Vec::new(),
            config: Vec::new(),
            commands: Vec::new(),
            images: false,
            usage: None,
            cwd,
            mcp,
            turns: 0,
            resume,
            loading: None,
        }
    }

    fn send(&mut self, v: Value) {
        if let Err(e) = (self.out)(&v) {
            self.state = State::Failed(format!("Can't reach the agent: {e}"));
        }
    }

    fn request(&mut self, method: &str, params: Value, kind: Req) {
        let id = self.next_id;
        self.next_id += 1;
        self.pending.insert(id, kind);
        self.send(json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}));
    }

    fn reply(&mut self, id: Value, result: Value) {
        self.send(json!({"jsonrpc": "2.0", "id": id, "result": result}));
    }

    /// Begin the handshake.
    pub fn start(&mut self) {
        // `auth.terminal`: logins run the agent's command with the method's
        // args, which the Agent window does in the background (a browser
        // login, no terminal).
        let caps = json!({
            "fs": {"readTextFile": false, "writeTextFile": false},
            "terminal": false,
            "auth": {"terminal": true},
        });
        self.request(
            "initialize",
            json!({"protocolVersion": PROTOCOL_VERSION, "clientCapabilities": caps, "clientInfo": {"name": "mtzd-vector", "title": "mtzdVector", "version": env!("CARGO_PKG_VERSION")}}),
            Req::Initialize,
        );
    }

    fn new_session(&mut self) {
        let p = json!({"cwd": self.cwd, "mcpServers": self.mcp});
        self.request("session/new", p, Req::NewSession);
    }

    pub fn authenticate(&mut self, method: &str) {
        self.state = State::Starting;
        self.request("authenticate", json!({"methodId": method}), Req::Authenticate);
    }

    /// Send a prompt (content blocks); `text` is what the transcript shows.
    pub fn prompt(&mut self, text: String, attachments: Vec<String>, blocks: Vec<Value>) {
        let Some(sid) = self.session.clone() else { return };
        if self.state != State::Ready {
            return;
        }
        self.entries.push(Entry::User { text, attachments });
        self.state = State::Working;
        self.turns += 1;
        self.request("session/prompt", json!({"sessionId": sid, "prompt": blocks}), Req::Prompt);
    }

    /// Stop the running turn; open permission questions are answered "cancelled".
    pub fn cancel(&mut self) {
        let Some(sid) = self.session.clone() else { return };
        self.send(json!({"jsonrpc": "2.0", "method": "session/cancel", "params": {"sessionId": sid}}));
        let open: Vec<Value> = self
            .entries
            .iter_mut()
            .filter_map(|e| match e {
                Entry::Permission(p) if p.answer.is_none() => {
                    p.answer = Some("cancelled".into());
                    Some(p.req.clone())
                }
                _ => None,
            })
            .collect();
        for id in open {
            self.reply(id, json!({"outcome": {"outcome": "cancelled"}}));
        }
    }

    /// Answer the permission question at `entry` with `option`.
    pub fn answer(&mut self, entry: usize, option: &str) {
        let Some(Entry::Permission(p)) = self.entries.get_mut(entry) else { return };
        if p.answer.is_some() {
            return;
        }
        p.answer = Some(option.to_string());
        let id = p.req.clone();
        self.reply(id, json!({"outcome": {"outcome": "selected", "optionId": option}}));
    }

    pub fn pending_permission(&self) -> bool {
        self.entries.iter().any(|e| matches!(e, Entry::Permission(p) if p.answer.is_none()))
    }

    pub fn set_option(&mut self, id: &str, value: &str) {
        let Some(sid) = self.session.clone() else { return };
        let Some(o) = self.config.iter_mut().find(|o| o.id == id) else { return };
        o.current = value.to_string();
        if o.legacy_mode {
            self.request("session/set_mode", json!({"sessionId": sid, "modeId": value}), Req::SetMode);
        } else {
            self.request("session/set_config_option", json!({"sessionId": sid, "configId": id, "value": value}), Req::SetConfig);
        }
    }

    /// One message from the agent.
    pub fn handle(&mut self, msg: Value) {
        let method = msg.get("method").and_then(Value::as_str).map(str::to_string);
        match (method, msg.get("id").cloned()) {
            (Some(m), Some(id)) => self.on_request(&m, id, msg.get("params").cloned().unwrap_or(Value::Null)),
            (Some(m), None) => self.on_notification(&m, msg.get("params").cloned().unwrap_or(Value::Null)),
            (None, Some(id)) => {
                let Some(kind) = id.as_u64().and_then(|i| self.pending.remove(&i)) else { return };
                match msg.get("error") {
                    Some(e) => self.on_error(kind, e),
                    None => self.on_result(kind, msg.get("result").cloned().unwrap_or(Value::Null)),
                }
            }
            (None, None) => {}
        }
    }

    fn on_result(&mut self, kind: Req, r: Value) {
        match kind {
            Req::Initialize => {
                let v = r.get("protocolVersion").and_then(Value::as_u64).unwrap_or(0);
                if v != PROTOCOL_VERSION {
                    self.state = State::Failed(format!("The agent speaks ACP version {v}; mtzdVector speaks version {PROTOCOL_VERSION}"));
                    return;
                }
                let info = &r["agentInfo"];
                self.agent_name = info.get("title").or(info.get("name")).and_then(Value::as_str).unwrap_or("Agent").to_string();
                self.images = r["agentCapabilities"]["promptCapabilities"]["image"].as_bool().unwrap_or(false);
                self.auth_methods = r["authMethods"]
                    .as_array()
                    .map(|a| {
                        a.iter()
                            .map(|m| AuthMethod {
                                id: str_of(&m["id"]),
                                name: str_of(&m["name"]),
                                description: str_of(&m["description"]),
                                kind: m["type"].as_str().unwrap_or("agent").to_string(),
                                args: m["args"].as_array().map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect()).unwrap_or_default(),
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                let can_load = r["agentCapabilities"]["loadSession"].as_bool().unwrap_or(false);
                match self.resume.take().filter(|_| can_load) {
                    Some(id) => {
                        self.loading = Some(id.clone());
                        self.request("session/load", json!({"sessionId": id, "cwd": self.cwd, "mcpServers": self.mcp}), Req::LoadSession);
                    }
                    None => self.new_session(),
                }
            }
            Req::LoadSession => {
                self.session = self.loading.take();
                self.read_config(&r);
                // The briefing is in the history already.
                self.turns = self.entries.iter().filter(|e| matches!(e, Entry::User { .. })).count().max(1);
                self.state = State::Ready;
            }
            Req::Authenticate => self.new_session(),
            Req::NewSession => {
                self.session = r["sessionId"].as_str().map(str::to_string);
                if self.session.is_none() {
                    self.state = State::Failed("The agent started no session".into());
                    return;
                }
                self.read_config(&r);
                self.state = State::Ready;
            }
            Req::Prompt => {
                self.state = State::Ready;
                for e in &mut self.entries {
                    if let Entry::Tool(t) = e
                        && matches!(t.status, ToolStatus::Pending | ToolStatus::Running)
                    {
                        t.status = ToolStatus::Failed;
                    }
                }
                let why = match r["stopReason"].as_str().unwrap_or("end_turn") {
                    "end_turn" => None,
                    "cancelled" => Some("Stopped"),
                    "max_tokens" => Some("Stopped: the answer reached its length limit"),
                    "max_turn_requests" => Some("Stopped: too many steps in one turn"),
                    "refusal" => Some("The agent declined to continue"),
                    _ => None,
                };
                if let Some(w) = why {
                    self.entries.push(Entry::Info(w.into()));
                }
            }
            Req::SetConfig => {
                if r.get("configOptions").is_some() {
                    self.read_config(&r);
                }
            }
            Req::SetMode => {}
        }
    }

    fn on_error(&mut self, kind: Req, e: &Value) {
        let code = e["code"].as_i64().unwrap_or(0);
        let message = e["message"].as_str().unwrap_or("error").to_string();
        match kind {
            Req::NewSession if code == -32000 => self.state = State::NeedsAuth,
            Req::LoadSession => {
                self.loading = None;
                self.entries.clear();
                self.entries.push(Entry::Info(format!("Couldn't pick up the last conversation ({message}): this is a new one.")));
                self.new_session();
            }
            Req::Authenticate => {
                self.state = State::NeedsAuth;
                self.entries.push(Entry::Error(format!("Login failed: {message}")));
            }
            Req::Initialize | Req::NewSession => self.state = State::Failed(message),
            Req::Prompt => {
                self.state = State::Ready;
                if code == -32000 {
                    self.state = State::NeedsAuth;
                }
                self.entries.push(Entry::Error(message));
            }
            Req::SetConfig | Req::SetMode => self.entries.push(Entry::Error(message)),
        }
    }

    /// Modes, models and other options from a session or config response.
    fn read_config(&mut self, r: &Value) {
        if let Some(opts) = r["configOptions"].as_array() {
            self.config = opts.iter().filter_map(parse_option).collect();
        } else if r["modes"].is_object() {
            self.config.retain(|o| !o.legacy_mode);
            if let Some(m) = parse_modes(&r["modes"]) {
                self.config.insert(0, m);
            }
        }
        // Older agents: `models` beside `modes` is not part of v1; ignored.
    }

    fn on_request(&mut self, method: &str, id: Value, p: Value) {
        match method {
            "session/request_permission" => {
                let tc = &p["toolCall"];
                let title = tc["title"].as_str().map(str::to_string).or_else(|| self.tool(&str_of(&tc["toolCallId"])).map(|t| t.title.clone())).unwrap_or_else(|| "Use a tool".into());
                let detail = tc.get("rawInput").filter(|v| !v.is_null()).map(pretty_input);
                let options = p["options"]
                    .as_array()
                    .map(|a| a.iter().map(|o| PermOption { id: str_of(&o["optionId"]), name: str_of(&o["name"]), kind: str_of(&o["kind"]) }).collect())
                    .unwrap_or_default();
                self.entries.push(Entry::Permission(Permission { req: id, title, detail, options, answer: None }));
            }
            _ => self.send(json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32601, "message": format!("mtzdVector doesn't support {method}")}})),
        }
    }

    fn tool(&self, id: &str) -> Option<&ToolCall> {
        self.entries.iter().rev().find_map(|e| match e {
            Entry::Tool(t) if t.id == id => Some(t),
            _ => None,
        })
    }

    fn on_notification(&mut self, method: &str, p: Value) {
        if method != "session/update" {
            return;
        }
        let u = &p["update"];
        match u["sessionUpdate"].as_str().unwrap_or("") {
            "agent_message_chunk" => self.append(false, &block_text(&u["content"])),
            "agent_thought_chunk" => self.append(true, &block_text(&u["content"])),
            // History replay (session/load); live prompts are shown already.
            "user_message_chunk" if self.loading.is_some() => self.append_user(&u["content"]),
            "user_message_chunk" => {}
            "tool_call" => {
                let mut t = ToolCall { id: str_of(&u["toolCallId"]), title: String::new(), kind: "other".into(), status: ToolStatus::Pending, output: String::new(), input: None };
                apply_tool(&mut t, u);
                if let Some(i) = self.entries.iter().rposition(|e| matches!(e, Entry::Tool(x) if x.id == t.id)) {
                    self.entries[i] = Entry::Tool(t);
                } else {
                    self.entries.push(Entry::Tool(t));
                }
            }
            "tool_call_update" => {
                let id = str_of(&u["toolCallId"]);
                if let Some(Entry::Tool(t)) = self.entries.iter_mut().rev().find(|e| matches!(e, Entry::Tool(x) if x.id == id)) {
                    apply_tool(t, u);
                }
            }
            "plan" => {
                let items: Vec<PlanItem> = u["entries"].as_array().map(|a| a.iter().map(|e| PlanItem { text: str_of(&e["content"]), status: str_of(&e["status"]) }).collect()).unwrap_or_default();
                // One checklist per turn, replaced each time.
                let since = self.entries.iter().rposition(|e| matches!(e, Entry::User { .. })).unwrap_or(0);
                if let Some(i) = self.entries[since..].iter().rposition(|e| matches!(e, Entry::Plan(_))) {
                    self.entries[since + i] = Entry::Plan(items);
                } else {
                    self.entries.push(Entry::Plan(items));
                }
            }
            "available_commands_update" => {
                self.commands = u["availableCommands"].as_array().map(|a| a.iter().map(|c| (str_of(&c["name"]), str_of(&c["description"]))).collect()).unwrap_or_default();
            }
            "current_mode_update" => {
                let m = str_of(&u["currentModeId"]);
                if let Some(o) = self.config.iter_mut().find(|o| o.legacy_mode) {
                    o.current = m;
                }
            }
            "config_option_update" => {
                if let Some(opts) = u["configOptions"].as_array() {
                    self.config = opts.iter().filter_map(parse_option).collect();
                }
            }
            "usage_update" => {
                if let (Some(a), Some(b)) = (u["used"].as_u64(), u["size"].as_u64()) {
                    self.usage = Some((a, b));
                }
            }
            _ => {}
        }
    }

    /// A replayed prompt block: the user's words, with the context the app
    /// added (briefing, selection, picture) as attachments.
    fn append_user(&mut self, block: &Value) {
        let text = block_text(block);
        let note = if text.starts_with(&BRIEFING[..40]) {
            Some(None)
        } else if text.starts_with(SELECTION_PREFIX) && text.lines().next().is_some_and(|l| l.contains(SELECTION_MARK)) {
            Some(Some("selection"))
        } else if text.starts_with(MENTIONS_PREFIX) {
            Some(Some("mentions"))
        } else if block["type"] == "image" {
            Some(Some("picture"))
        } else {
            None
        };
        let fresh = !matches!(self.entries.last(), Some(Entry::User { .. }));
        if fresh {
            self.entries.push(Entry::User { text: String::new(), attachments: Vec::new() });
        }
        let Some(Entry::User { text: t, attachments }) = self.entries.last_mut() else { return };
        match note {
            Some(Some(a)) => attachments.push(a.into()),
            Some(None) => {}
            None => t.push_str(&text),
        }
    }

    /// Stream text into the last agent message (or thought).
    fn append(&mut self, thought: bool, text: &str) {
        match self.entries.last_mut() {
            Some(Entry::Agent(s)) if !thought => s.push_str(text),
            Some(Entry::Thought(s)) if thought => s.push_str(text),
            _ => self.entries.push(if thought { Entry::Thought(text.into()) } else { Entry::Agent(text.into()) }),
        }
    }
}

fn str_of(v: &Value) -> String {
    v.as_str().unwrap_or("").to_string()
}

fn pretty_input(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        v => serde_json::to_string_pretty(v).unwrap_or_default(),
    }
}

/// Plain text of a content block.
pub fn block_text(b: &Value) -> String {
    match b["type"].as_str().unwrap_or("") {
        "text" => str_of(&b["text"]),
        "image" => "[image]".into(),
        "audio" => "[audio]".into(),
        "resource_link" => format!("[{}]", b["name"].as_str().or(b["uri"].as_str()).unwrap_or("link")),
        "resource" => b["resource"]["text"].as_str().map(str::to_string).unwrap_or_else(|| format!("[{}]", str_of(&b["resource"]["uri"]))),
        _ => String::new(),
    }
}

fn apply_tool(t: &mut ToolCall, u: &Value) {
    if let Some(s) = u["title"].as_str() {
        t.title = s.to_string();
    }
    if let Some(s) = u["kind"].as_str() {
        t.kind = s.to_string();
    }
    if let Some(s) = u["status"].as_str() {
        t.status = match s {
            "in_progress" => ToolStatus::Running,
            "completed" => ToolStatus::Done,
            "failed" => ToolStatus::Failed,
            _ => ToolStatus::Pending,
        };
    }
    if let Some(v) = u.get("rawInput").filter(|v| !v.is_null()) {
        t.input = Some(pretty_input(v));
    }
    if let Some(items) = u["content"].as_array() {
        t.output = items
            .iter()
            .map(|c| match c["type"].as_str().unwrap_or("") {
                "content" => block_text(&c["content"]),
                "diff" => format!("Edited {}", str_of(&c["path"])),
                "terminal" => "[terminal]".into(),
                _ => String::new(),
            })
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join("\n");
    }
}

fn parse_option(o: &Value) -> Option<ConfigOption> {
    if o["type"].as_str().unwrap_or("select") != "select" {
        return None;
    }
    let mut values = Vec::new();
    for v in o["options"].as_array()? {
        // Grouped: {group, name, options: [...]}.
        if let Some(inner) = v["options"].as_array() {
            for v in inner {
                values.push((str_of(&v["value"]), str_of(&v["name"]), str_of(&v["description"])));
            }
        } else {
            values.push((str_of(&v["value"]), str_of(&v["name"]), str_of(&v["description"])));
        }
    }
    Some(ConfigOption { id: str_of(&o["id"]), name: str_of(&o["name"]), category: str_of(&o["category"]), current: o["currentValue"].as_str().map(str::to_string).unwrap_or_else(|| o["currentValue"].to_string()), values, legacy_mode: false })
}

fn parse_modes(m: &Value) -> Option<ConfigOption> {
    let values: Vec<(String, String, String)> = m["availableModes"].as_array()?.iter().map(|v| (str_of(&v["id"]), str_of(&v["name"]), str_of(&v["description"]))).collect();
    if values.is_empty() {
        return None;
    }
    Some(ConfigOption { id: "mode".into(), name: "Mode".into(), category: "mode".into(), current: str_of(&m["currentModeId"]), values, legacy_mode: true })
}

#[cfg(test)]
mod tests;
