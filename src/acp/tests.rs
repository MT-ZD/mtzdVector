use std::sync::{Arc, Mutex};

use serde_json::{Value, json};

use super::*;

/// A client whose messages land in `sent`.
fn client() -> (Client, Arc<Mutex<Vec<Value>>>) {
    let sent = Arc::new(Mutex::new(Vec::new()));
    let s = sent.clone();
    let sink: Sink = Box::new(move |v: &Value| {
        s.lock().unwrap().push(v.clone());
        Ok(())
    });
    let mcp = vec![json!({"name": "mtzd-vector", "command": "/bin/x", "args": ["--mcp", "--live"], "env": []})];
    (Client::new(sink, "/home/u".into(), mcp, None), sent)
}

/// A client that will try to pick up session `id`.
fn resuming(id: &str) -> (Client, Arc<Mutex<Vec<Value>>>) {
    let sent = Arc::new(Mutex::new(Vec::new()));
    let s = sent.clone();
    let sink: Sink = Box::new(move |v: &Value| {
        s.lock().unwrap().push(v.clone());
        Ok(())
    });
    (Client::new(sink, "/home/u".into(), vec![], Some(id.into())), sent)
}

fn last(sent: &Arc<Mutex<Vec<Value>>>) -> Value {
    sent.lock().unwrap().last().cloned().unwrap()
}

fn reply(c: &mut Client, sent: &Arc<Mutex<Vec<Value>>>, result: Value) {
    let id = last(sent)["id"].clone();
    c.handle(json!({"jsonrpc": "2.0", "id": id, "result": result}));
}

fn update(c: &mut Client, u: Value) {
    c.handle(json!({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": "s1", "update": u}}));
}

#[test]
fn handshake_login_and_session() {
    let (mut c, sent) = client();
    c.start();
    let init = last(&sent);
    assert_eq!(init["method"], "initialize");
    assert_eq!(init["params"]["protocolVersion"], 1);
    assert_eq!(init["params"]["clientCapabilities"]["fs"]["writeTextFile"], false);
    // Logins the agent runs itself (a browser login, in the background).
    assert_eq!(init["params"]["clientCapabilities"]["auth"]["terminal"], true);
    reply(
        &mut c,
        &sent,
        json!({"protocolVersion": 1, "agentInfo": {"name": "claude-agent-acp", "title": "Claude"}, "agentCapabilities": {"promptCapabilities": {"image": true}}, "authMethods": [
            {"id": "claude-login", "name": "Log in with Claude"},
            {"id": "claude-ai-login", "name": "Claude Subscription", "type": "terminal", "args": ["--cli", "auth", "login", "--claudeai"]},
        ]}),
    );
    assert_eq!(c.auth_methods[1].kind, "terminal");
    assert_eq!(c.auth_methods[1].args, ["--cli", "auth", "login", "--claudeai"]);
    assert_eq!(c.agent_name, "Claude");
    assert!(c.images);
    let new = last(&sent);
    assert_eq!(new["method"], "session/new");
    assert_eq!(new["params"]["cwd"], "/home/u");
    assert_eq!(new["params"]["mcpServers"][0]["args"][1], "--live");
    // Not logged in.
    let id = new["id"].clone();
    c.handle(json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32000, "message": "Authentication required"}}));
    assert_eq!(c.state, State::NeedsAuth);
    assert_eq!(c.auth_methods[0].kind, "agent");
    c.authenticate("claude-login");
    assert_eq!(last(&sent)["params"]["methodId"], "claude-login");
    reply(&mut c, &sent, json!({}));
    assert_eq!(last(&sent)["method"], "session/new");
    // Config options win over legacy modes.
    reply(
        &mut c,
        &sent,
        json!({"sessionId": "s1",
            "modes": {"currentModeId": "default", "availableModes": [{"id": "default", "name": "Default"}]},
            "configOptions": [
                {"id": "mode", "name": "Mode", "category": "mode", "type": "select", "currentValue": "default",
                 "options": [{"value": "default", "name": "Ask first"}, {"value": "acceptEdits", "name": "Accept edits"}]},
                {"id": "model", "name": "Model", "category": "model", "type": "select", "currentValue": "opus",
                 "options": [{"group": "claude", "name": "Claude", "options": [{"value": "opus", "name": "Opus"}, {"value": "sonnet", "name": "Sonnet"}]}]},
                {"id": "fast", "name": "Fast", "type": "boolean", "currentValue": false}
            ]}),
    );
    assert_eq!(c.state, State::Ready);
    assert_eq!(c.session.as_deref(), Some("s1"));
    assert_eq!(c.config.len(), 2, "booleans aren't offered (not advertised)");
    assert_eq!(c.config[1].values.len(), 2, "grouped options flatten");
    c.set_option("model", "sonnet");
    let m = last(&sent);
    assert_eq!(m["method"], "session/set_config_option");
    assert_eq!((m["params"]["configId"].as_str(), m["params"]["value"].as_str()), (Some("model"), Some("sonnet")));
    assert_eq!(c.config[1].current, "sonnet");
}

#[test]
fn legacy_modes_and_version_mismatch() {
    let (mut c, sent) = client();
    c.start();
    reply(&mut c, &sent, json!({"protocolVersion": 1}));
    reply(&mut c, &sent, json!({"sessionId": "s1", "modes": {"currentModeId": "default", "availableModes": [{"id": "default", "name": "Default"}, {"id": "plan", "name": "Plan"}]}}));
    assert!(c.config[0].legacy_mode);
    c.set_option("mode", "plan");
    assert_eq!(last(&sent)["method"], "session/set_mode");
    assert_eq!(last(&sent)["params"]["modeId"], "plan");
    update(&mut c, json!({"sessionUpdate": "current_mode_update", "currentModeId": "default"}));
    assert_eq!(c.config[0].current, "default");

    let (mut c, sent) = client();
    c.start();
    reply(&mut c, &sent, json!({"protocolVersion": 2}));
    assert!(matches!(c.state, State::Failed(_)));
}

fn ready() -> (Client, Arc<Mutex<Vec<Value>>>) {
    let (mut c, sent) = client();
    c.start();
    reply(&mut c, &sent, json!({"protocolVersion": 1}));
    reply(&mut c, &sent, json!({"sessionId": "s1"}));
    assert_eq!(c.state, State::Ready);
    (c, sent)
}

#[test]
fn a_turn_streams_text_tools_plan_and_permissions() {
    let (mut c, sent) = ready();
    c.prompt("Draw a star".into(), vec![], vec![json!({"type": "text", "text": "Draw a star"})]);
    let p = last(&sent);
    let prompt_id = p["id"].clone();
    assert_eq!(p["method"], "session/prompt");
    assert_eq!(p["params"]["sessionId"], "s1");
    assert_eq!(c.state, State::Working);
    // Can't send another prompt mid-turn.
    c.prompt("again".into(), vec![], vec![]);
    assert_eq!(sent.lock().unwrap().len(), 3);

    update(&mut c, json!({"sessionUpdate": "agent_thought_chunk", "content": {"type": "text", "text": "Hmm, "}}));
    update(&mut c, json!({"sessionUpdate": "agent_thought_chunk", "content": {"type": "text", "text": "a star."}}));
    update(&mut c, json!({"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "Drawing "}}));
    update(&mut c, json!({"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "it now."}}));
    update(&mut c, json!({"sessionUpdate": "plan", "entries": [{"content": "Draw", "priority": "high", "status": "pending"}]}));
    update(&mut c, json!({"sessionUpdate": "plan", "entries": [{"content": "Draw", "priority": "high", "status": "completed"}, {"content": "Check", "priority": "low", "status": "pending"}]}));
    update(&mut c, json!({"sessionUpdate": "tool_call", "toolCallId": "t1", "title": "add_svg", "kind": "edit", "status": "pending", "rawInput": {"svg": "<svg/>"}}));
    update(&mut c, json!({"sessionUpdate": "tool_call_update", "toolCallId": "t1", "status": "completed", "content": [{"type": "content", "content": {"type": "text", "text": "created 1 shape"}}]}));
    // Unknown updates are ignored.
    update(&mut c, json!({"sessionUpdate": "something_new", "x": 1}));
    update(&mut c, json!({"sessionUpdate": "usage_update", "used": 5000, "size": 200000}));

    let kinds: Vec<&str> = c
        .entries
        .iter()
        .map(|e| match e {
            Entry::User { .. } => "user",
            Entry::Thought(_) => "thought",
            Entry::Agent(_) => "agent",
            Entry::Plan(_) => "plan",
            Entry::Tool(_) => "tool",
            _ => "other",
        })
        .collect();
    assert_eq!(kinds, ["user", "thought", "agent", "plan", "tool"]);
    assert!(matches!(&c.entries[1], Entry::Thought(t) if t == "Hmm, a star."));
    assert!(matches!(&c.entries[2], Entry::Agent(t) if t == "Drawing it now."));
    assert!(matches!(&c.entries[3], Entry::Plan(p) if p.len() == 2 && p[0].status == "completed"));
    let Entry::Tool(t) = &c.entries[4] else { panic!() };
    assert_eq!((t.status.clone(), t.output.as_str()), (ToolStatus::Done, "created 1 shape"));
    assert!(t.input.as_deref().unwrap().contains("<svg/>"));
    assert_eq!(c.usage, Some((5000, 200000)));

    // Permission: answered once.
    c.handle(json!({"jsonrpc": "2.0", "id": "perm-1", "method": "session/request_permission", "params": {"sessionId": "s1",
        "toolCall": {"toolCallId": "t2", "title": "Write star.svg", "rawInput": {"path": "/home/u/star.svg"}},
        "options": [{"optionId": "allow", "name": "Allow", "kind": "allow_once"}, {"optionId": "always", "name": "Always", "kind": "allow_always"}, {"optionId": "no", "name": "Reject", "kind": "reject_once"}]}}));
    assert!(c.pending_permission());
    let i = c.entries.len() - 1;
    c.answer(i, "allow");
    let a = last(&sent);
    assert_eq!(a["id"], "perm-1");
    assert_eq!(a["result"]["outcome"], json!({"outcome": "selected", "optionId": "allow"}));
    let n = sent.lock().unwrap().len();
    c.answer(i, "no");
    assert_eq!(sent.lock().unwrap().len(), n, "a question is answered once");

    // A second question, then Stop: it is answered "cancelled".
    c.handle(json!({"jsonrpc": "2.0", "id": 77, "method": "session/request_permission", "params": {"sessionId": "s1", "toolCall": {"toolCallId": "t1"}, "options": [{"optionId": "allow", "name": "Allow", "kind": "allow_once"}]}}));
    assert!(matches!(c.entries.last(), Some(Entry::Permission(p)) if p.title == "add_svg"), "the title comes from the known tool call");
    update(&mut c, json!({"sessionUpdate": "tool_call", "toolCallId": "t3", "title": "render", "status": "in_progress"}));
    c.cancel();
    let msgs = sent.lock().unwrap().clone();
    assert!(msgs.iter().any(|m| m["method"] == "session/cancel" && m.get("id").is_none()));
    assert_eq!(msgs.last().unwrap()["id"], 77);
    assert_eq!(msgs.last().unwrap()["result"]["outcome"]["outcome"], "cancelled");
    c.handle(json!({"jsonrpc": "2.0", "id": prompt_id, "result": {"stopReason": "cancelled"}}));
    assert_eq!(c.state, State::Ready);
    assert!(matches!(c.entries.last(), Some(Entry::Info(t)) if t == "Stopped"));
    assert!(c.entries.iter().any(|e| matches!(e, Entry::Tool(t) if t.id == "t3" && t.status == ToolStatus::Failed)), "unfinished tools end");
}

#[test]
fn unsupported_requests_get_errors() {
    let (mut c, sent) = ready();
    c.handle(json!({"jsonrpc": "2.0", "id": 9, "method": "fs/read_text_file", "params": {"sessionId": "s1", "path": "/etc/passwd"}}));
    let r = last(&sent);
    assert_eq!(r["id"], 9);
    assert_eq!(r["error"]["code"], -32601);
    // A failed prompt shows the error and frees the composer.
    c.prompt("hi".into(), vec![], vec![json!({"type": "text", "text": "hi"})]);
    let id = last(&sent)["id"].clone();
    c.handle(json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32603, "message": "Internal error: overloaded"}}));
    assert_eq!(c.state, State::Ready);
    assert!(matches!(c.entries.last(), Some(Entry::Error(e)) if e.contains("overloaded")));
}

#[test]
fn command_lines_split_like_a_shell() {
    // The default is the built-in agent; settings saved with the earlier
    // (Node.js) defaults move to it; custom ones stay.
    assert!(AcpSettings::default().builtin());
    for old in OLD_DEFAULTS {
        let mut s = AcpSettings { command: old.into(), ..Default::default() };
        s.migrate();
        assert!(s.builtin(), "{old}");
    }
    let mut s = AcpSettings { command: "npx -y something-else".into(), ..Default::default() };
    s.migrate();
    assert_eq!(s.command, "npx -y something-else");
    assert_eq!(split_command(r#"  "/opt/my agent/bin" --flag 'a b' c\ d "" "#), ["/opt/my agent/bin", "--flag", "a b", "c d", ""]);
    assert!(split_command("   ").is_empty());
}

/// The process plumbing against a stand-in agent (Python), no network.
#[cfg(unix)]
#[test]
fn process_runs_an_agent_over_stdio() {
    if std::process::Command::new("python3").arg("-c").arg("pass").status().map(|s| !s.success()).unwrap_or(true) {
        eprintln!("python3 missing: skipped");
        return;
    }
    let dir = std::env::temp_dir().join(format!("mtzd-acp-test-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let script = dir.join("agent.py");
    std::fs::write(
        &script,
        r#"
import sys, json
def out(m): sys.stdout.write(json.dumps(m) + "\n"); sys.stdout.flush()
for line in sys.stdin:
    m = json.loads(line)
    meth = m.get("method")
    if meth == "initialize":
        sys.stderr.write("fake agent up\n"); sys.stderr.flush()
        out({"jsonrpc": "2.0", "id": m["id"], "result": {"protocolVersion": 1, "agentInfo": {"name": "fake"}}})
    elif meth == "session/new":
        assert m["params"]["mcpServers"] == []
        out({"jsonrpc": "2.0", "id": m["id"], "result": {"sessionId": "s"}})
    elif meth == "session/prompt":
        text = m["params"]["prompt"][-1]["text"]
        out({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": "s", "update": {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "echo: " + text}}}})
        out({"jsonrpc": "2.0", "id": m["id"], "result": {"stopReason": "end_turn"}})
    elif meth == "quit":
        sys.exit(3)
"#,
    )
    .unwrap();
    let s = AcpSettings { enabled: true, command: format!("python3 -u '{}'", script.display()), canvas_tools: false, ..Default::default() };
    let mut chat = process::Chat::spawn(&s, &dir, None, || {}).unwrap();
    let wait = |chat: &mut process::Chat, f: &dyn Fn(&Client) -> bool| {
        for _ in 0..200 {
            chat.poll();
            if f(&chat.client) {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        panic!("timed out: {:?} {:?}", chat.client.state, chat.log);
    };
    wait(&mut chat, &|c| c.state == State::Ready);
    assert_eq!(chat.client.agent_name, "fake");
    chat.client.prompt("hello".into(), vec![], vec![json!({"type": "text", "text": "hello"})]);
    wait(&mut chat, &|c| c.state == State::Ready && matches!(c.entries.last(), Some(Entry::Agent(t)) if t == "echo: hello"));
    assert!(chat.log.iter().any(|l| l == "fake agent up"));
    // The agent quitting shows up as a failure with its exit status.
    (chat.client.out)(&json!({"jsonrpc": "2.0", "method": "quit"})).unwrap();
    wait(&mut chat, &|c| matches!(&c.state, State::Failed(e) if e.contains("stopped") && e.contains("python3")));
    drop(chat);
    // A missing program is a readable error.
    let bad = AcpSettings { command: "mtzd-no-such-agent --x".into(), ..s };
    let e = process::Chat::spawn(&bad, &dir, None, || {}).err().unwrap();
    assert!(e.contains("mtzd-no-such-agent"), "{e}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn picks_the_last_conversation_up() {
    let (mut c, sent) = resuming("old-1");
    c.start();
    reply(&mut c, &sent, json!({"protocolVersion": 1, "agentCapabilities": {"loadSession": true}}));
    let load = last(&sent);
    assert_eq!(load["method"], "session/load");
    assert_eq!(load["params"]["sessionId"], "old-1");
    assert_eq!(load["params"]["cwd"], "/home/u");
    let load_id = load["id"].clone();
    // The history replays: the app's context folds into attachments.
    let user = |c: &mut Client, b: Value| update(c, json!({"sessionUpdate": "user_message_chunk", "content": b}));
    user(&mut c, json!({"type": "text", "text": BRIEFING}));
    user(&mut c, json!({"type": "text", "text": "The user has 1 shape(s) selected in mtzdVector (document coordinates):\n- id 4: \"Star\""}));
    user(&mut c, json!({"type": "image", "mimeType": "image/png", "data": "AAAA"}));
    user(&mut c, json!({"type": "text", "text": "Make it red"}));
    update(&mut c, json!({"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "Done."}}));
    user(&mut c, json!({"type": "text", "text": "Thanks"}));
    assert_eq!(c.state, State::Starting);
    c.handle(json!({"jsonrpc": "2.0", "id": load_id, "result": {"modes": {"currentModeId": "default", "availableModes": [{"id": "default", "name": "Default"}]}}}));
    assert_eq!(c.state, State::Ready);
    assert_eq!(c.session.as_deref(), Some("old-1"));
    assert!(matches!(&c.entries[0], Entry::User { text, attachments } if text == "Make it red" && attachments == &["selection", "picture"]));
    assert!(matches!(&c.entries[1], Entry::Agent(t) if t == "Done."));
    assert!(matches!(&c.entries[2], Entry::User { text, .. } if text == "Thanks"));
    assert_eq!(c.entries.len(), 3);
    assert!(c.turns >= 1, "the briefing isn't sent again");
    assert_eq!(c.config.len(), 1);
    // New prompts after loading aren't doubled by live user chunks.
    c.prompt("More".into(), vec![], vec![json!({"type": "text", "text": "More"})]);
    update(&mut c, json!({"sessionUpdate": "user_message_chunk", "content": {"type": "text", "text": "More"}}));
    assert_eq!(c.entries.iter().filter(|e| matches!(e, Entry::User { .. })).count(), 3);
}

#[test]
fn a_lost_conversation_starts_a_new_one() {
    // Loading fails: a new session, and a note why.
    let (mut c, sent) = resuming("gone");
    c.start();
    reply(&mut c, &sent, json!({"protocolVersion": 1, "agentCapabilities": {"loadSession": true}}));
    let id = last(&sent)["id"].clone();
    update(&mut c, json!({"sessionUpdate": "user_message_chunk", "content": {"type": "text", "text": "half"}}));
    c.handle(json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32002, "message": "Session not found"}}));
    assert_eq!(last(&sent)["method"], "session/new");
    assert!(matches!(&c.entries[..], [Entry::Info(t)] if t.contains("Session not found")));
    reply(&mut c, &sent, json!({"sessionId": "new-2"}));
    assert_eq!((c.state.clone(), c.session.as_deref()), (State::Ready, Some("new-2")));
    assert_eq!(c.turns, 0, "the new session gets the briefing");

    // The agent can't load sessions: straight to a new one.
    let (mut c, sent) = resuming("old");
    c.start();
    reply(&mut c, &sent, json!({"protocolVersion": 1}));
    assert_eq!(last(&sent)["method"], "session/new");
}

/// A login run in the background: its link is found, a pasted code reaches
/// it, and its end is noticed.
#[cfg(unix)]
#[test]
fn background_login_shows_its_link_and_takes_a_code() {
    use crate::acp::process::Login;
    let script = "echo 'Opening browser... If it did not open, visit: https://claude.ai/oauth/authorize?code=true&x=1'; read code; echo \"got $code\"; [ \"$code\" = abc123 ]";
    let words: Vec<String> = ["sh", "-c", script].iter().map(|s| s.to_string()).collect();
    let mut l = Login::spawn(&words, &std::env::temp_dir(), || {}).unwrap();
    let wait = |l: &mut Login, done: &dyn Fn(&Login) -> bool| {
        for _ in 0..200 {
            l.poll();
            if done(l) {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        panic!("timed out: {:?}", l.output);
    };
    wait(&mut l, &|l| l.url().is_some());
    assert_eq!(l.url().as_deref(), Some("https://claude.ai/oauth/authorize?code=true&x=1"));
    assert!(l.finished.is_none());
    l.send("  abc123 ");
    wait(&mut l, &|l| l.finished.is_some());
    assert_eq!(l.finished, Some(Ok(())));
    assert!(l.output.iter().any(|o| o == "got abc123"));
    // A failed one says why.
    let words: Vec<String> = ["sh", "-c", "echo 'Login failed: denied' >&2; exit 3"].iter().map(|s| s.to_string()).collect();
    let mut l = Login::spawn(&words, &std::env::temp_dir(), || {}).unwrap();
    wait(&mut l, &|l| l.finished.is_some());
    assert!(matches!(&l.finished, Some(Err(e)) if e.contains("denied")), "{:?}", l.finished);
}
