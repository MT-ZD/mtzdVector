//! The built-in Claude agent: the ACP adapter's official standalone build
//! (`agentclientprotocol/claude-agent-acp` releases: a `bun build --compile`
//! executable with the Claude CLI next to it), downloaded on first use. No
//! Node.js or terminal needed.
//!
//! It goes to the local app data dir, one folder per version, the current
//! one named in `current`. The download is checked against the SHA-256 that
//! GitHub lists for the asset. A newer release is fetched in the background
//! and used from the next chat on; old versions are removed when no longer
//! in use.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, channel};

use serde_json::Value;

pub const REPO: &str = "agentclientprotocol/claude-agent-acp";
/// Largest archive accepted (they are ~250 MB).
const MAX_ARCHIVE: u64 = 1 << 30;

pub const EXE: &str = if cfg!(windows) { "claude-agent-acp.exe" } else { "claude-agent-acp" };
const CLI: &str = if cfg!(windows) { "claude.exe" } else { "claude" };

/// This platform's release archive, if the adapter is built for it.
pub fn asset_name() -> Option<&'static str> {
    Some(match (std::env::consts::OS, std::env::consts::ARCH) {
        ("linux", "x86_64") => "claude-agent-acp-linux-x64.tar.gz",
        ("linux", "aarch64") => "claude-agent-acp-linux-arm64.tar.gz",
        ("windows", "x86_64") => "claude-agent-acp-windows-x64.zip",
        ("windows", "aarch64") => "claude-agent-acp-windows-arm64.zip",
        ("macos", "x86_64") => "claude-agent-acp-darwin-x64.zip",
        ("macos", "aarch64") => "claude-agent-acp-darwin-arm64.zip",
        _ => return None,
    })
}

pub fn dir() -> Option<PathBuf> {
    Some(dirs::data_local_dir()?.join("mtzdVector").join("claude-agent"))
}

/// The installed version and its executable.
#[derive(Clone, Debug, PartialEq)]
pub struct Installed {
    pub version: String,
    pub exe: PathBuf,
}

pub fn installed() -> Option<Installed> {
    installed_in(&dir()?)
}

fn installed_in(dir: &Path) -> Option<Installed> {
    let version = std::fs::read_to_string(dir.join("current")).ok()?.trim().to_string();
    let exe = dir.join(&version).join(EXE);
    (exe.is_file() && dir.join(&version).join(CLI).is_file()).then_some(Installed { version, exe })
}

/// A release's archive for this platform.
#[derive(Clone, Debug, PartialEq)]
pub struct Release {
    pub version: String,
    pub url: String,
    pub size: u64,
    pub sha256: Option<String>,
}

/// From the GitHub API's `/releases/latest`.
pub fn parse_release(v: &Value, asset: &str) -> Option<Release> {
    let version = v["tag_name"].as_str()?.to_string();
    let a = v["assets"].as_array()?.iter().find(|a| a["name"].as_str() == Some(asset))?;
    Some(Release {
        version,
        url: a["browser_download_url"].as_str()?.to_string(),
        size: a["size"].as_u64().unwrap_or(0),
        sha256: a["digest"].as_str().and_then(|d| d.strip_prefix("sha256:")).map(|d| d.to_ascii_lowercase()),
    })
}

#[derive(Clone, Debug, PartialEq)]
pub enum Status {
    Checking,
    /// Bytes so far and in all.
    Downloading(u64, u64),
    Unpacking,
    /// This version is ready (just installed, or already was).
    Ready(String),
    Failed(String),
}

/// Fetches the agent in the background.
#[derive(Default)]
pub struct Setup {
    pub status: Option<Status>,
    rx: Option<Receiver<Status>>,
}

impl Setup {
    pub fn busy(&self) -> bool {
        self.rx.is_some()
    }

    /// Install the latest version (or check that it is the one installed).
    pub fn start(&mut self, wake: impl Fn() + Send + 'static) {
        if self.busy() {
            return;
        }
        let (tx, rx) = channel();
        self.rx = Some(rx);
        self.status = Some(Status::Checking);
        std::thread::spawn(move || {
            let send = |s: Status| {
                let _ = tx.send(s);
                wake();
            };
            match dir().ok_or_else(|| "no local app data folder".to_string()).and_then(|d| run(&d, &tx, &wake)) {
                Ok(v) => send(Status::Ready(v)),
                Err(e) => send(Status::Failed(e)),
            }
        });
    }

    /// Take what the worker reported. The last status stays in `status`.
    pub fn poll(&mut self) -> Option<Status> {
        let rx = self.rx.as_ref()?;
        let mut last = None;
        while let Ok(s) = rx.try_recv() {
            last = Some(s);
        }
        if let Some(s) = &last {
            if matches!(s, Status::Ready(_) | Status::Failed(_)) {
                self.rx = None;
            }
            self.status = Some(s.clone());
        }
        last
    }
}

fn run(dir: &Path, tx: &Sender<Status>, wake: &(impl Fn() + Send)) -> Result<String, String> {
    let asset = asset_name().ok_or("The Claude agent isn't built for this system")?;
    let latest = crate::update::get(&format!("https://api.github.com/repos/{REPO}/releases/latest"), 4 << 20)?;
    let v: Value = serde_json::from_slice(&latest).map_err(|e| e.to_string())?;
    let rel = parse_release(&v, asset).ok_or("The latest Claude agent release has no build for this system")?;
    if installed_in(dir).is_some_and(|i| i.version == rel.version) {
        cleanup(dir);
        return Ok(rel.version);
    }
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let part = dir.join(format!("{}.part", rel.version));
    let got = download(&rel, &part, |n| {
        let _ = tx.send(Status::Downloading(n, rel.size));
        wake();
    });
    let result = got.and_then(|_| {
        let _ = tx.send(Status::Unpacking);
        wake();
        install(dir, &rel.version, &part, asset.ends_with(".zip"))
    });
    let _ = std::fs::remove_file(&part);
    result.map(|_| rel.version)
}

/// Stream the archive to `to`, checking its SHA-256.
fn download(rel: &Release, to: &Path, progress: impl Fn(u64)) -> Result<(), String> {
    use sha2::Digest;
    let mut resp = ureq::get(&rel.url).header("User-Agent", "mtzd-vector").call().map_err(|e| format!("couldn't download the Claude agent: {e}"))?;
    let mut body = resp.body_mut().with_config().limit(MAX_ARCHIVE).reader();
    let mut file = std::fs::File::create(to).map_err(|e| e.to_string())?;
    let mut hash = sha2::Sha256::new();
    let mut buf = vec![0u8; 1 << 16];
    let (mut n, mut shown) = (0u64, 0u64);
    loop {
        let k = body.read(&mut buf).map_err(|e| format!("download interrupted: {e}"))?;
        if k == 0 {
            break;
        }
        hash.update(&buf[..k]);
        std::io::Write::write_all(&mut file, &buf[..k]).map_err(|e| e.to_string())?;
        n += k as u64;
        if n - shown > 1 << 20 {
            shown = n;
            progress(n);
        }
    }
    if rel.size > 0 && n != rel.size {
        return Err(format!("download incomplete ({n} of {} bytes)", rel.size));
    }
    let hex: String = hash.finalize().iter().map(|b| format!("{b:02x}")).collect();
    if let Some(want) = &rel.sha256
        && *want != hex
    {
        return Err("the download doesn't match its checksum".into());
    }
    Ok(())
}

/// Unpack `archive` into `dir/version` and make it the current version.
pub fn install(dir: &Path, version: &str, archive: &Path, zip: bool) -> Result<(), String> {
    // It names a folder: a plain tag only.
    if version.is_empty() || version.contains(['/', '\\']) || version.contains("..") {
        return Err(format!("bad version {version:?}"));
    }
    let tmp = dir.join(format!("{version}.tmp"));
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp).map_err(|e| e.to_string())?;
    let f = std::fs::File::open(archive).map_err(|e| e.to_string())?;
    let files = if zip { unzip(f, &tmp) } else { untar(flate2::read::GzDecoder::new(std::io::BufReader::new(f)), &tmp) }?;
    for want in [EXE, CLI] {
        if !files.iter().any(|f| f == want) {
            let _ = std::fs::remove_dir_all(&tmp);
            return Err(format!("the Claude agent download has no {want}"));
        }
    }
    let to = dir.join(version);
    let _ = std::fs::remove_dir_all(&to);
    std::fs::rename(&tmp, &to).map_err(|e| e.to_string())?;
    std::fs::write(dir.join("current"), version).map_err(|e| e.to_string())?;
    cleanup(dir);
    Ok(())
}

/// Remove versions other than the current one (one still running stays).
fn cleanup(dir: &Path) {
    let Some(cur) = installed_in(dir) else { return };
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        if e.path().is_dir() && name != cur.version {
            let _ = std::fs::remove_dir_all(e.path());
        }
    }
}

/// The archives hold the two executables at the top: take those (by file
/// name), nothing else.
fn wanted(name: &str) -> Option<&'static str> {
    let base = name.rsplit(['/', '\\']).next()?;
    [EXE, CLI].into_iter().find(|w| *w == base)
}

fn write_exe(dir: &Path, name: &str, mut from: impl Read) -> Result<(), String> {
    let path = dir.join(name);
    let mut f = std::fs::File::create(&path).map_err(|e| e.to_string())?;
    std::io::copy(&mut from, &mut f).map_err(|e| e.to_string())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).map_err(|e| e.to_string())?;
    }
    Ok(())
}

fn unzip(f: std::fs::File, dir: &Path) -> Result<Vec<String>, String> {
    let mut z = zip::ZipArchive::new(std::io::BufReader::new(f)).map_err(|e| format!("not a zip: {e}"))?;
    let mut out = Vec::new();
    for i in 0..z.len() {
        let e = z.by_index(i).map_err(|e| e.to_string())?;
        let Some(name) = e.name().ok().and_then(|n| wanted(&n)) else { continue };
        write_exe(dir, name, e)?;
        out.push(name.to_string());
    }
    Ok(out)
}

/// A minimal tar reader (ustar and GNU long names) for the two files.
pub fn untar(mut r: impl Read, dir: &Path) -> Result<Vec<String>, String> {
    let mut out = Vec::new();
    let mut long_name: Option<String> = None;
    let mut header = [0u8; 512];
    loop {
        if r.read_exact(&mut header).is_err() || header.iter().all(|b| *b == 0) {
            break;
        }
        let field = |a: usize, b: usize| String::from_utf8_lossy(&header[a..b]).trim_end_matches('\0').to_string();
        let size = u64::from_str_radix(field(124, 136).trim(), 8).map_err(|_| "bad tar header")?;
        let kind = header[156];
        let name = long_name.take().unwrap_or_else(|| {
            let (prefix, name) = (field(345, 500), field(0, 100));
            if prefix.is_empty() { name } else { format!("{prefix}/{name}") }
        });
        let mut body = (&mut r).take(size);
        match kind {
            b'L' => {
                let mut n = String::new();
                body.read_to_string(&mut n).map_err(|e| e.to_string())?;
                long_name = Some(n.trim_end_matches('\0').to_string());
            }
            b'0' | 0 => match wanted(&name) {
                Some(w) => {
                    write_exe(dir, w, &mut body)?;
                    out.push(w.to_string());
                }
                None => {
                    std::io::copy(&mut body, &mut std::io::sink()).map_err(|e| e.to_string())?;
                }
            },
            _ => {
                std::io::copy(&mut body, &mut std::io::sink()).map_err(|e| e.to_string())?;
            }
        }
        // Entries are padded to 512 bytes.
        let pad = (512 - size % 512) % 512;
        std::io::copy(&mut (&mut r).take(pad), &mut std::io::sink()).map_err(|e| e.to_string())?;
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A tar entry (ustar header + padded body).
    fn tar_entry(out: &mut Vec<u8>, name: &str, kind: u8, data: &[u8]) {
        let mut h = [0u8; 512];
        h[..name.len().min(100)].copy_from_slice(&name.as_bytes()[..name.len().min(100)]);
        h[100..108].copy_from_slice(b"0000755\0");
        h[124..136].copy_from_slice(format!("{:011o}\0", data.len()).as_bytes());
        h[156] = kind;
        h[257..263].copy_from_slice(b"ustar\0");
        // Checksum: the header's bytes with the checksum field as spaces.
        h[148..156].copy_from_slice(b"        ");
        let sum: u32 = h.iter().map(|b| *b as u32).sum();
        h[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
        out.extend_from_slice(&h);
        out.extend_from_slice(data);
        out.resize(out.len().div_ceil(512) * 512, 0);
    }

    fn archive(zip: bool) -> Vec<u8> {
        if zip {
            let mut out = Vec::new();
            let mut z = zip::ZipWriter::new(std::io::Cursor::new(&mut out));
            for (n, d) in [(EXE, &b"agent"[..]), (CLI, b"cli"), ("README.md", b"x")] {
                z.start_file(n, zip::write::SimpleFileOptions::default()).unwrap();
                std::io::Write::write_all(&mut z, d).unwrap();
            }
            z.finish().unwrap();
            out
        } else {
            let mut tar = Vec::new();
            tar_entry(&mut tar, "./", b'5', b"");
            // A long name (GNU 'L' record) for the agent.
            let long = format!("{}/{EXE}", "d".repeat(120));
            tar_entry(&mut tar, "././@LongLink", b'L', format!("{long}\0").as_bytes());
            tar_entry(&mut tar, "ignored", b'0', b"agent");
            tar_entry(&mut tar, CLI, b'0', &vec![7u8; 1000]);
            tar_entry(&mut tar, "LICENSE", b'0', b"x");
            tar.extend_from_slice(&[0u8; 1024]);
            let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
            std::io::Write::write_all(&mut gz, &tar).unwrap();
            gz.finish().unwrap()
        }
    }

    #[test]
    fn installs_both_archive_kinds_and_keeps_one_version() {
        for zip in [false, true] {
            let dir = std::env::temp_dir().join(format!("mtzd-agent-test-{zip}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            let a = dir.join("a.part");
            std::fs::write(&a, archive(zip)).unwrap();
            install(&dir, "v1.0.0", &a, zip).unwrap();
            let i = installed_in(&dir).unwrap();
            assert_eq!(i.version, "v1.0.0");
            assert_eq!(std::fs::read(&i.exe).unwrap(), b"agent");
            assert_eq!(std::fs::read(dir.join("v1.0.0").join(CLI)).unwrap().len(), if zip { 3 } else { 1000 });
            assert!(!dir.join("v1.0.0").join("README.md").exists() && !dir.join("v1.0.0").join("LICENSE").exists());
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                assert_eq!(std::fs::metadata(&i.exe).unwrap().permissions().mode() & 0o111, 0o111);
            }
            // A newer one replaces it.
            install(&dir, "v1.1.0", &a, zip).unwrap();
            assert_eq!(installed_in(&dir).unwrap().version, "v1.1.0");
            assert!(!dir.join("v1.0.0").exists());
            // An archive without the agent is refused, the current one kept.
            let bad = dir.join("bad.part");
            std::fs::write(&bad, if zip { Vec::new() } else { archive(true) }).unwrap();
            assert!(install(&dir, "v2.0.0", &bad, zip).is_err());
            assert_eq!(installed_in(&dir).unwrap().version, "v1.1.0");
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    #[test]
    fn picks_this_platforms_archive() {
        let v = serde_json::json!({"tag_name": "v0.114.0", "assets": [
            {"name": "claude-agent-acp-linux-x64.tar.gz", "browser_download_url": "https://x/l", "size": 5, "digest": "sha256:ABC"},
            {"name": "claude-agent-acp-windows-x64.zip", "browser_download_url": "https://x/w", "size": 6},
        ]});
        let r = parse_release(&v, "claude-agent-acp-linux-x64.tar.gz").unwrap();
        assert_eq!((r.version.as_str(), r.url.as_str(), r.size, r.sha256.as_deref()), ("v0.114.0", "https://x/l", 5, Some("abc")));
        assert_eq!(parse_release(&v, "claude-agent-acp-windows-x64.zip").unwrap().sha256, None);
        assert!(parse_release(&v, "claude-agent-acp-darwin-arm64.zip").is_none());
        if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
            assert_eq!(asset_name(), Some("claude-agent-acp-linux-x64.tar.gz"));
        }
    }

    /// The real release: download and unpack it (nothing is run). Run with
    /// `cargo test -- --ignored agent_download`.
    #[test]
    #[ignore]
    fn agent_download_from_github() {
        let dir = std::env::temp_dir().join(format!("mtzd-agent-live-{}", std::process::id()));
        let (tx, _rx) = channel();
        let v = run(&dir, &tx, &|| {}).unwrap();
        let i = installed_in(&dir).unwrap();
        assert_eq!(i.version, v);
        assert!(std::fs::metadata(&i.exe).unwrap().len() > 1 << 20);
        // Up to date: no second download.
        assert_eq!(run(&dir, &tx, &|| {}).unwrap(), v);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
