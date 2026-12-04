//! Platform integration that egui/winit does not provide: multi-MIME
//! clipboard (Wayland data-control) and Wayland drag & drop.

// Most of this is fed by the Wayland worker.
#![cfg_attr(not(target_os = "linux"), allow(dead_code))]

pub mod clipboard;
#[cfg(target_os = "linux")]
pub mod desktop;
pub mod single;
#[cfg(windows)]
pub mod thumbs_win;
#[cfg(target_os = "linux")]
pub mod dnd_wayland;
#[cfg(target_os = "linux")]
pub mod print_portal;
#[cfg(target_os = "linux")]
pub mod tablet_wayland;

/// Unix-domain sockets (single instance, the live MCP link). Windows 10+
/// has them too (AF_UNIX), through `uds_windows`.
pub mod net {
    #[cfg(unix)]
    pub use std::os::unix::net::{UnixListener, UnixStream};
    #[cfg(windows)]
    pub use uds_windows::{UnixListener, UnixStream};
}

/// `path` made absolute with links resolved, in the form people know: on
/// Windows `C:\…` rather than the `\\?\C:\…` that `canonicalize` gives.
pub fn canonical(path: &std::path::Path) -> std::path::PathBuf {
    plain_path(path.canonicalize().unwrap_or_else(|_| path.to_path_buf()))
}

/// A Windows verbatim path (`\\?\C:\…`, `\\?\UNC\server\…`) without its
/// prefix, unless it needs it (too long for the plain form).
pub fn plain_path(path: std::path::PathBuf) -> std::path::PathBuf {
    if !cfg!(windows) {
        return path;
    }
    match path.to_str().and_then(strip_verbatim) {
        Some(p) => p.into(),
        None => path,
    }
}

/// The plain form of a verbatim Windows path, when it has one.
pub fn strip_verbatim(p: &str) -> Option<String> {
    // MAX_PATH: longer paths only work in the verbatim form.
    let fits = |s: &str| s.len() < 260;
    if let Some(rest) = p.strip_prefix(r"\\?\UNC\") {
        let plain = format!(r"\\{rest}");
        return fits(&plain).then_some(plain);
    }
    let rest = p.strip_prefix(r"\\?\")?;
    // Only drive paths (`C:\…`); other verbatim forms have no plain one.
    let b = rest.as_bytes();
    (b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && b[2] == b'\\' && fits(rest)).then(|| rest.to_string())
}

/// Child processes: no console window flashing up on Windows (the app is
/// a GUI program, so each console tool would get one).
pub fn quiet(cmd: &mut std::process::Command) -> &mut std::process::Command {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

/// The executable file for `bin` in `dir`: on Windows also `bin.exe`,
/// `bin.cmd`… (PATHEXT), as npm installs `.cmd` shims.
pub fn exe_in(dir: &std::path::Path, bin: &str) -> Option<PathBuf> {
    let p = dir.join(bin);
    #[cfg(windows)]
    {
        if std::path::Path::new(bin).extension().is_none() {
            let exts = std::env::var("PATHEXT").unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".into());
            return exts.split(';').filter(|e| !e.is_empty()).map(|e| dir.join(format!("{bin}{}", e.to_ascii_lowercase()))).find(|p| p.is_file());
        }
    }
    p.is_file().then_some(p)
}

/// Desktop app id (Linux desktop entry, Wayland app id, socket names).
pub const APP_ID: &str = "pro.mtzd.MtzdVector";

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Receiver;

/// Clipboard shortcut seen by the platform keyboard listener.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClipKey {
    Copy,
    Cut,
    Paste,
}

#[derive(Debug)]
pub enum PlatformEvent {
    /// Drag entered / moved over the window (surface-local logical px).
    DragHover(egui::Pos2),
    DragLeave,
    DropFiles(Vec<PathBuf>, egui::Pos2),
    DropData { mime: String, bytes: Vec<u8>, pos: egui::Pos2 },
    /// Ctrl+C/X/V (with modifiers) as seen by our own `wl_keyboard`.
    Key { key: ClipKey, mods: egui::Modifiers },
}

/// Pen input from a drawing tablet (surface-local logical px).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PenEvent {
    Motion(egui::Pos2),
    /// 0..1.
    Pressure(f32),
    Button { button: egui::PointerButton, pressed: bool },
    Leave,
}

pub struct Platform {
    rx: Option<Receiver<PlatformEvent>>,
    /// Tablet pens (Wayland tablet-v2), when enabled and available.
    pub pen_rx: Option<Receiver<PenEvent>>,
    /// Set once the Wayland worker listens to the keyboard; clipboard
    /// shortcuts then come from there instead of egui's Copy/Paste events.
    keyboard: Arc<AtomicBool>,
    pub clipboard: clipboard::SystemClipboard,
    /// Wayland DnD worker is running (else winit's X11 drop path is used).
    pub wayland_dnd: bool,
}

impl Platform {
    /// No native integration (tests, headless screenshots).
    pub fn none() -> Self {
        Platform { rx: None, pen_rx: None, keyboard: Arc::new(AtomicBool::new(false)), clipboard: clipboard::SystemClipboard::unavailable(), wayland_dnd: false }
    }

    pub fn init(cc: &eframe::CreationContext, tablet: bool) -> Self {
        let mut p = Platform::none();
        p.clipboard = clipboard::SystemClipboard::probe();
        #[cfg(not(target_os = "linux"))]
        let _ = (cc, tablet);
        #[cfg(target_os = "linux")]
        {
            use raw_window_handle::{HasDisplayHandle, HasWindowHandle, RawDisplayHandle, RawWindowHandle};
            let display = cc.display_handle().ok().map(|h| h.as_raw());
            let window = cc.window_handle().ok().map(|h| h.as_raw());
            if let (Some(RawDisplayHandle::Wayland(d)), Some(RawWindowHandle::Wayland(w))) = (display, window) {
                let flag = p.keyboard.clone();
                match dnd_wayland::start(d.display.as_ptr(), w.surface.as_ptr(), cc.egui_ctx.clone(), flag, tablet) {
                    Ok((rx, pen)) => {
                        p.rx = Some(rx);
                        p.pen_rx = pen;
                        p.wayland_dnd = true;
                    }
                    Err(e) => eprintln!("mtzd-vector: Wayland drag & drop unavailable: {e}"),
                }
            }
        }
        p
    }

    pub fn poll(&self) -> Vec<PlatformEvent> {
        self.rx.as_ref().map(|rx| rx.try_iter().collect()).unwrap_or_default()
    }

    /// Clipboard shortcuts are delivered as `PlatformEvent::Key`.
    pub fn has_keyboard(&self) -> bool {
        self.keyboard.load(Ordering::Relaxed)
    }
}

/// Parse a `text/uri-list` payload into local file paths (percent-decoded).
pub fn parse_uri_list(text: &str) -> Vec<PathBuf> {
    text.lines()
        .map(|l| l.trim())
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .filter_map(|l| {
            let rest = l.strip_prefix("file://")?;
            // Strip an optional host ("file://localhost/…" or "file:///…").
            let path = if rest.starts_with('/') { rest } else { &rest[rest.find('/')?..] };
            Some(PathBuf::from(percent_decode(path)))
        })
        .collect()
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            let hex = |c: u8| (c as char).to_digit(16);
            if let (Some(h), Some(l)) = (hex(b[i + 1]), hex(b[i + 2])) {
                out.push((h * 16 + l) as u8);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}
