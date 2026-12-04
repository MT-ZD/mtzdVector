//! Runs the ACP agent as a child process (stdio) and feeds its messages to
//! a [`Client`]. Inside Flatpak the built-in agent runs in the sandbox; a
//! custom command runs on the host through `flatpak-spawn --host`, which
//! needs `flatpak override --user --talk-name=org.freedesktop.Flatpak pro.mtzd.MtzdVector`.

use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};

use super::{AcpSettings, Client, State, split_command};

pub enum Event {
    Msg(Value),
    /// A stderr line (or stdout that isn't JSON).
    Log(String),
    /// stdout closed.
    Closed,
}

/// A running agent and its conversation.
pub struct Chat {
    pub client: Client,
    rx: Receiver<Event>,
    child: Option<Child>,
    /// The agent's stderr, last lines.
    pub log: VecDeque<String>,
    /// The command line it was started with.
    command: String,
    /// The program and arguments it was started with (logins rerun them).
    pub words: Vec<String>,
    /// The built-in agent's version, when that is what runs.
    pub version: Option<String>,
    /// The folder it runs in.
    pub cwd: std::path::PathBuf,
}

const LOG_LINES: usize = 300;

pub fn in_flatpak() -> bool {
    std::env::var_os("FLATPAK_ID").is_some()
}

/// This app's MCP server for the agent, driving the open window (`--live`).
/// `sandboxed`: the agent runs inside this app's Flatpak, so it starts this
/// very executable rather than `flatpak run` on the host.
pub fn mcp_servers(s: &AcpSettings, sandboxed: bool) -> Vec<Value> {
    if !s.canvas_tools {
        return Vec::new();
    }
    let mut l = crate::mcp::install::launch();
    if sandboxed && let Ok(exe) = std::env::current_exe() {
        l = crate::mcp::install::Launch { command: exe.to_string_lossy().into_owned(), args: vec!["--mcp".into()] };
    }
    // ACP wants an absolute command; the Flatpak one runs on the host.
    let command = if l.command == "flatpak" { "/usr/bin/flatpak".to_string() } else { l.command };
    let mut args = l.args;
    args.push("--live".into());
    vec![json!({"name": crate::mcp::install::NAME, "command": command, "args": args, "env": []})]
}

impl Chat {
    /// Start the agent from `s.command` in `cwd`; `wake` repaints the UI
    /// when a message arrives.
    /// `resume`: the session to pick up (see [`Client::new`]).
    pub fn spawn(s: &AcpSettings, cwd: &Path, resume: Option<String>, wake: impl Fn() + Send + Sync + 'static) -> Result<Chat, String> {
        let builtin = s.builtin().then(super::bundled::installed);
        let mut words = match &builtin {
            Some(Some(i)) => vec![i.exe.to_string_lossy().into_owned()],
            Some(None) => return Err("The Claude agent isn't downloaded yet".into()),
            None => split_command(&s.command),
        };
        if words.is_empty() {
            return Err("No agent command set (Help › AI Agents)".into());
        }
        let program = words[0].clone();
        // `npm` is `npm.cmd` on Windows, which Command won't find by itself.
        #[cfg(windows)]
        if let Some(p) = crate::mcp::install::which(&program) {
            words[0] = p.to_string_lossy().into_owned();
        }
        // The built-in agent runs in the sandbox (it lives in its data dir).
        let host = in_flatpak() && builtin.is_none();
        if host {
            let mut w = vec!["flatpak-spawn".to_string(), "--host".into(), format!("--directory={}", cwd.display())];
            w.append(&mut words);
            words = w;
        }
        let mut cmd = Command::new(&words[0]);
        cmd.args(&words[1..]).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
        if !host {
            cmd.current_dir(cwd);
        }
        // Its own process group, so stopping it stops what it started too
        // (npm → node).
        #[cfg(unix)]
        std::os::unix::process::CommandExt::process_group(&mut cmd, 0);
        crate::platform::quiet(&mut cmd);
        let mut child = cmd.spawn().map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                if program == "npm" || program == "npx" {
                    "Couldn't find npm: install Node.js 22 or newer (nodejs.org), or change the agent command in Help › AI Agents".to_string()
                } else {
                    format!("Couldn't find `{}`", words[0])
                }
            } else {
                format!("Couldn't start the agent: {e}")
            }
        })?;
        let stdin = Arc::new(Mutex::new(child.stdin.take().ok_or("no stdin")?));
        let stdout = child.stdout.take().ok_or("no stdout")?;
        let stderr = child.stderr.take().ok_or("no stderr")?;
        let (tx, rx) = channel();
        let wake = Arc::new(wake);
        {
            let (tx, wake) = (tx.clone(), wake.clone());
            std::thread::spawn(move || read_stdout(stdout, tx, &*wake));
        }
        {
            let wake = wake.clone();
            std::thread::spawn(move || {
                for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                    if tx.send(Event::Log(line)).is_err() {
                        break;
                    }
                    wake();
                }
            });
        }
        let sink: super::Sink = Box::new(move |v: &Value| {
            let mut w = stdin.lock().map_err(|e| e.to_string())?;
            let mut line = serde_json::to_vec(v).map_err(|e| e.to_string())?;
            line.push(b'\n');
            w.write_all(&line).and_then(|_| w.flush()).map_err(|e| e.to_string())
        });
        let mut client = Client::new(sink, cwd.display().to_string(), mcp_servers(s, in_flatpak() && !host), resume);
        client.start();
        let version = builtin.flatten().map(|i| i.version);
        let command = if version.is_some() { "Claude agent".to_string() } else { s.command.trim().to_string() };
        Ok(Chat { client, rx, child: Some(child), log: VecDeque::new(), command, words, version, cwd: cwd.to_path_buf() })
    }

    /// Start a login the agent offers as a "terminal" method: its own
    /// command with the method's args, in the background (it opens the
    /// browser).
    pub fn login(&self, args: &[String], wake: impl Fn() + Send + Sync + 'static) -> Result<Login, String> {
        let mut words = self.words.clone();
        words.extend(args.iter().cloned());
        Login::spawn(&words, &self.cwd, wake)
    }

    /// Hand arrived messages to the client. True when anything arrived.
    pub fn poll(&mut self) -> bool {
        let mut any = false;
        while let Ok(ev) = self.rx.try_recv() {
            any = true;
            match ev {
                Event::Msg(v) => self.client.handle(v),
                Event::Log(l) => {
                    if self.log.len() >= LOG_LINES {
                        self.log.pop_front();
                    }
                    self.log.push_back(l);
                }
                Event::Closed => {
                    let status = self.child.as_mut().and_then(|c| c.wait().ok());
                    let why = match status {
                        Some(s) if s.success() => "The agent quit".to_string(),
                        Some(s) => format!("The agent stopped ({s})"),
                        None => "The agent stopped".to_string(),
                    };
                    // The last few lines say why (the very last is often boilerplate).
                    let tail: Vec<&str> = self.log.iter().map(|l| l.trim()).filter(|l| !l.is_empty()).collect();
                    let tail = tail[tail.len().saturating_sub(3)..].join("\n");
                    self.client.state = State::Failed(if tail.is_empty() { format!("{why} ({})", self.command) } else { format!("{why} ({}):\n{tail}", self.command) });
                }
            }
        }
        any
    }
}

/// A login running in the background: its output (for the login link it
/// prints) and, when it ended, whether it worked.
pub struct Login {
    child: Option<Child>,
    stdin: Option<std::process::ChildStdin>,
    rx: Receiver<String>,
    pub output: Vec<String>,
    pub finished: Option<Result<(), String>>,
    /// When it exited (its last output may still be on the way).
    exited: Option<(std::time::Instant, std::process::ExitStatus)>,
    /// Its output pipes closed.
    drained: bool,
}

impl Login {
    pub fn spawn(words: &[String], cwd: &Path, wake: impl Fn() + Send + Sync + 'static) -> Result<Login, String> {
        let mut cmd = Command::new(&words[0]);
        cmd.args(&words[1..]).current_dir(cwd).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
        #[cfg(unix)]
        std::os::unix::process::CommandExt::process_group(&mut cmd, 0);
        crate::platform::quiet(&mut cmd);
        let mut child = cmd.spawn().map_err(|e| format!("Couldn't start the login: {e}"))?;
        let (tx, rx) = channel();
        let wake = Arc::new(wake);
        for out in [child.stdout.take().map(|o| Box::new(o) as Box<dyn std::io::Read + Send>), child.stderr.take().map(|e| Box::new(e) as Box<dyn std::io::Read + Send>)].into_iter().flatten() {
            let (tx, wake) = (tx.clone(), wake.clone());
            std::thread::spawn(move || {
                for line in BufReader::new(out).lines().map_while(Result::ok) {
                    if tx.send(line).is_err() {
                        break;
                    }
                    wake();
                }
            });
        }
        let stdin = child.stdin.take();
        Ok(Login { child: Some(child), stdin, rx, output: Vec::new(), finished: None, exited: None, drained: false })
    }

    /// Collect output; notice the end.
    pub fn poll(&mut self) {
        loop {
            match self.rx.try_recv() {
                Ok(l) => self.output.push(l),
                Err(std::sync::mpsc::TryRecvError::Empty) => break,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.drained = true;
                    break;
                }
            }
        }
        if let Some(c) = &mut self.child
            && let Ok(Some(status)) = c.try_wait()
        {
            self.child = None;
            self.exited = Some((std::time::Instant::now(), status));
        }
        // Done once its output is all in (or something it started, such as
        // a browser, holds the pipes: then after a moment).
        if self.finished.is_none()
            && let Some((at, status)) = self.exited
            && (self.drained || at.elapsed() > std::time::Duration::from_secs(2))
        {
            let tail: Vec<&str> = self.output.iter().map(|l| l.trim()).filter(|l| !l.is_empty()).collect();
            let tail = tail[tail.len().saturating_sub(3)..].join("\n");
            self.finished = Some(if status.success() { Ok(()) } else { Err(if tail.is_empty() { format!("The login stopped ({status})") } else { tail }) });
        }
    }

    /// The page to log in on, if it printed one (the browser may not have
    /// opened by itself).
    pub fn url(&self) -> Option<String> {
        self.output.iter().rev().find_map(|l| {
            let at = l.find("https://")?;
            let url: String = l[at..].chars().take_while(|c| !c.is_whitespace() && *c != '"' && *c != '\'' && *c != ')').collect();
            Some(url)
        })
    }

    /// Type a line into it (the code a login page shows, to paste back).
    pub fn send(&mut self, line: &str) {
        if let Some(w) = &mut self.stdin {
            let _ = writeln!(w, "{}", line.trim()).and_then(|_| w.flush());
        }
    }
}

impl Drop for Login {
    fn drop(&mut self) {
        if let Some(mut c) = self.child.take() {
            #[cfg(unix)]
            unsafe {
                libc::kill(-(c.id() as i32), libc::SIGTERM);
            }
            #[cfg(windows)]
            let _ = crate::platform::quiet(Command::new("taskkill").args(["/T", "/F", "/PID", &c.id().to_string()])).stdout(Stdio::null()).stderr(Stdio::null()).status();
            std::thread::spawn(move || {
                let _ = c.kill();
                let _ = c.wait();
            });
        }
    }
}

fn read_stdout(stdout: std::process::ChildStdout, tx: Sender<Event>, wake: &(dyn Fn() + Send + Sync)) {
    for line in BufReader::new(stdout).lines().map_while(Result::ok) {
        let t = line.trim();
        if t.is_empty() {
            continue;
        }
        let ev = match serde_json::from_str::<Value>(t) {
            Ok(v) => Event::Msg(v),
            Err(_) => Event::Log(line),
        };
        if tx.send(ev).is_err() {
            return;
        }
        wake();
    }
    let _ = tx.send(Event::Closed);
    wake();
}

impl Drop for Chat {
    fn drop(&mut self) {
        if let Some(mut c) = self.child.take() {
            #[cfg(unix)]
            unsafe {
                libc::kill(-(c.id() as i32), libc::SIGTERM);
            }
            // npm.cmd → node: stop the whole tree.
            #[cfg(windows)]
            let _ = crate::platform::quiet(Command::new("taskkill").args(["/T", "/F", "/PID", &c.id().to_string()])).stdout(Stdio::null()).stderr(Stdio::null()).status();
            #[cfg(not(any(unix, windows)))]
            let _ = c.kill();
            // Reap it off the UI thread.
            std::thread::spawn(move || {
                for _ in 0..30 {
                    if let Ok(Some(_)) = c.try_wait() {
                        return;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(100));
                }
                let _ = c.kill();
                let _ = c.wait();
            });
        }
    }
}
