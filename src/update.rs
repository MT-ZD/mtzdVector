//! Updates for the Windows build from GitHub Releases.
//!
//! CI stamps each build with its commit (`MTZD_COMMIT`, see build.rs).
//! On start the app asks GitHub whether the latest release's tag is ahead of
//! that commit; if so it downloads the release's Windows zip, checks it
//! against the SHA-256 GitHub lists for the asset, and puts the new exe in
//! place of the running one (Windows lets a running exe be renamed, not
//! overwritten: it becomes `mtzd-vector.exe.old`, deleted on the next
//! start). The new version runs after a restart.
//!
//! Local builds have no commit and never update themselves.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, channel};

use serde_json::Value;

pub const REPO: &str = "MT-ZD/mtzdVector";
/// The release asset with the Windows build.
const ASSET_SUFFIX: &str = "-windows-x86_64.zip";
const EXE: &str = "mtzd-vector.exe";

/// The commit this binary was built from (CI builds only).
pub fn commit() -> Option<&'static str> {
    option_env!("MTZD_COMMIT").filter(|c| !c.is_empty())
}

/// This build can update itself: a Windows build from CI.
pub fn supported() -> bool {
    cfg!(windows) && commit().is_some()
}

#[derive(Clone, Debug, PartialEq)]
pub struct Release {
    pub tag: String,
    /// The release page.
    pub page: String,
    pub asset: Option<Asset>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Asset {
    pub url: String,
    pub size: u64,
    /// Hex, from GitHub's `digest` ("sha256:…") when it lists one.
    pub sha256: Option<String>,
}

/// A release from the GitHub API (`/releases/latest`).
pub fn parse_release(v: &Value) -> Option<Release> {
    let tag = v["tag_name"].as_str()?.to_string();
    let page = v["html_url"].as_str().unwrap_or_default().to_string();
    let asset = v["assets"].as_array().into_iter().flatten().find(|a| a["name"].as_str().is_some_and(|n| n.ends_with(ASSET_SUFFIX))).and_then(|a| {
        Some(Asset {
            url: a["browser_download_url"].as_str()?.to_string(),
            size: a["size"].as_u64().unwrap_or(0),
            sha256: a["digest"].as_str().and_then(|d| d.strip_prefix("sha256:")).map(|d| d.to_ascii_lowercase()),
        })
    });
    Some(Release { tag, page, asset })
}

#[derive(Clone, Debug, PartialEq, Default)]
pub enum Status {
    #[default]
    Idle,
    Checking,
    UpToDate(String),
    Downloading(String),
    /// Installed: the version runs after a restart.
    Ready(String),
    /// What went wrong, and the release page to get it by hand (if known).
    Failed(String, Option<String>),
}

#[derive(Default)]
pub struct Updater {
    pub status: Status,
    rx: Option<Receiver<Status>>,
    /// Started from the menu: report "up to date" and errors too.
    pub manual: bool,
    /// Start the new version when this one exits.
    pub restart: bool,
}

impl Updater {
    pub fn busy(&self) -> bool {
        matches!(self.status, Status::Checking | Status::Downloading(_))
    }

    /// Check (and update) in the background; `wake` repaints the window.
    pub fn start(&mut self, manual: bool, wake: impl Fn() + Send + 'static) {
        let Some(own) = commit() else { return };
        if self.busy() || matches!(self.status, Status::Ready(_)) {
            return;
        }
        self.manual = manual;
        self.status = Status::Checking;
        let (tx, rx) = channel();
        self.rx = Some(rx);
        let exe = std::env::current_exe();
        std::thread::spawn(move || {
            let send = |s: Status| {
                let _ = tx.send(s);
                wake();
            };
            match exe.map_err(|e| (e.to_string(), None)).and_then(|exe| run(own, &exe, &tx)) {
                Ok(s) => send(s),
                Err((e, page)) => send(Status::Failed(e, page)),
            }
        });
    }

    /// New statuses since the last frame (the last one, if several).
    pub fn poll(&mut self) -> Option<Status> {
        let last = self.rx.as_ref()?.try_iter().last()?;
        self.status = last.clone();
        Some(last)
    }
}

type Failure = (String, Option<String>);

fn run(own: &str, exe: &Path, tx: &Sender<Status>) -> Result<Status, Failure> {
    let latest: Value = serde_json::from_slice(&get(&format!("https://api.github.com/repos/{REPO}/releases/latest"), 1 << 20).map_err(|e| (e, None))?).map_err(|e| (e.to_string(), None))?;
    let rel = parse_release(&latest).ok_or(("GitHub sent an unexpected answer".to_string(), None))?;
    let page = Some(rel.page.clone());
    // How the release's tag relates to this build's commit.
    let cmp: Value = serde_json::from_slice(&get(&format!("https://api.github.com/repos/{REPO}/compare/{own}...{}", rel.tag), 4 << 20).map_err(|e| (e, page.clone()))?).map_err(|e| (e.to_string(), page.clone()))?;
    if cmp["status"].as_str() != Some("ahead") {
        return Ok(Status::UpToDate(rel.tag));
    }
    let asset = rel.asset.ok_or((format!("{} has no Windows build", rel.tag), page.clone()))?;
    let _ = tx.send(Status::Downloading(rel.tag.clone()));
    let zip = get(&asset.url, (asset.size + (1 << 20)).max(64 << 20)).map_err(|e| (e, page.clone()))?;
    if let Some(want) = &asset.sha256
        && sha256_hex(&zip) != *want
    {
        return Err(("the download is damaged (checksum mismatch)".into(), page));
    }
    let new = extract_exe(&zip).map_err(|e| (e, page.clone()))?;
    install(exe, &new).map_err(|e| (format!("couldn't replace the program file: {e}"), page))?;
    Ok(Status::Ready(rel.tag))
}

pub fn get(url: &str, limit: u64) -> Result<Vec<u8>, String> {
    let mut resp = ureq::get(url)
        .header("User-Agent", "mtzd-vector-updater")
        .header("Accept", "application/vnd.github+json")
        .call()
        .map_err(|e| format!("couldn't reach GitHub: {e}"))?;
    resp.body_mut().with_config().limit(limit).read_to_vec().map_err(|e| e.to_string())
}

pub fn sha256_hex(data: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(data).iter().map(|b| format!("{b:02x}")).collect()
}

/// `mtzd-vector.exe` out of the release zip (it sits in a folder).
pub fn extract_exe(zip: &[u8]) -> Result<Vec<u8>, String> {
    let mut z = zip::ZipArchive::new(std::io::Cursor::new(zip)).map_err(|e| format!("not a zip: {e}"))?;
    for i in 0..z.len() {
        let mut f = z.by_index(i).map_err(|e| e.to_string())?;
        if f.name().is_ok_and(|n| n.rsplit('/').next() == Some(EXE)) {
            let mut out = Vec::with_capacity(f.size() as usize);
            std::io::copy(&mut f, &mut out).map_err(|e| e.to_string())?;
            return Ok(out);
        }
    }
    Err(format!("{EXE} is missing from the download"))
}

fn sibling(exe: &Path, ext: &str) -> PathBuf {
    let mut name = exe.file_name().unwrap_or_default().to_os_string();
    name.push(ext);
    exe.with_file_name(name)
}

/// The running exe, moved aside by [`install`].
pub fn old_path(exe: &Path) -> PathBuf {
    sibling(exe, ".old")
}

/// Put `new` in place of `exe`; the old one becomes `exe.old`. Undone when a
/// step fails.
pub fn install(exe: &Path, new: &[u8]) -> std::io::Result<()> {
    let staged = sibling(exe, ".new");
    std::fs::write(&staged, new)?;
    let old = old_path(exe);
    let _ = std::fs::remove_file(&old);
    if let Err(e) = std::fs::rename(exe, &old) {
        let _ = std::fs::remove_file(&staged);
        return Err(e);
    }
    if let Err(e) = std::fs::rename(&staged, exe) {
        let _ = std::fs::rename(&old, exe);
        let _ = std::fs::remove_file(&staged);
        return Err(e);
    }
    Ok(())
}

/// Remove the exe a previous update left behind (it can't delete itself).
pub fn cleanup() {
    if let Ok(exe) = std::env::current_exe() {
        let _ = std::fs::remove_file(old_path(&exe));
    }
}

/// Start the (updated) exe after this process exits, with `files` open.
/// It waits for this process first so it becomes the single instance.
pub fn relaunch(files: &[PathBuf]) {
    let Ok(exe) = std::env::current_exe() else { return };
    let mut cmd = std::process::Command::new(exe);
    cmd.arg("--wait-pid").arg(std::process::id().to_string()).args(files);
    if let Err(e) = cmd.spawn() {
        eprintln!("restart after update failed: {e}");
    }
}

impl crate::app::App {
    /// Help › Check for Updates.
    pub fn check_updates(&mut self, ctx: &egui::Context) {
        match &self.updater.status {
            Status::Ready(tag) => return self.notify(format!("{tag} is installed: restart to use it")),
            Status::Checking | Status::Downloading(_) => {
                self.updater.manual = true;
                return self.notify("Already checking for updates…");
            }
            _ => {}
        }
        let ctx = ctx.clone();
        self.updater.start(true, move || ctx.request_repaint());
        self.notify("Checking for updates…");
    }

    /// Per frame: report what the updater did (quietly unless asked for).
    pub fn update_tick(&mut self) {
        let Some(s) = self.updater.poll() else { return };
        let manual = self.updater.manual;
        match s {
            Status::Ready(tag) => self.notify(format!("mtzdVector {tag} is installed: restart to use it")),
            Status::Downloading(tag) if manual => self.notify(format!("Downloading {tag}…")),
            Status::UpToDate(tag) if manual => self.notify(format!("mtzdVector is up to date ({tag})")),
            Status::Failed(e, _) if manual => self.notify(format!("Update failed: {e}")),
            Status::Failed(e, _) => eprintln!("update check failed: {e}"),
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_windows_asset_of_a_release() {
        let v = serde_json::json!({
            "tag_name": "v0.2.1", "html_url": "https://github.com/x/y/releases/tag/v0.2.1",
            "assets": [
                {"name": "mtzd-vector-v0.2.1-x86_64.AppImage", "browser_download_url": "https://a/app", "size": 5},
                {"name": "mtzd-vector-v0.2.1-windows-x86_64.zip", "browser_download_url": "https://a/win.zip", "size": 7, "digest": "sha256:ABCD"},
            ]
        });
        let r = parse_release(&v).unwrap();
        assert_eq!(r.tag, "v0.2.1");
        assert_eq!(r.asset, Some(Asset { url: "https://a/win.zip".into(), size: 7, sha256: Some("abcd".into()) }));
        // No Windows build: no asset, still a release.
        assert_eq!(parse_release(&serde_json::json!({"tag_name": "v1.0.0", "assets": []})).unwrap().asset, None);
        assert!(parse_release(&serde_json::json!({"message": "Not Found"})).is_none());
    }

    #[test]
    fn hashes_like_sha256sum() {
        assert_eq!(sha256_hex(b"abc"), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
    }

    #[test]
    fn takes_the_exe_out_of_the_release_zip() {
        use std::io::Write;
        let mut z = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        let o = zip::write::SimpleFileOptions::default();
        for (name, data) in [("mtzd-vector-windows-x86_64/README.md", &b"readme"[..]), ("mtzd-vector-windows-x86_64/mtzd-vector.exe", b"MZ new")] {
            z.start_file(name, o).unwrap();
            z.write_all(data).unwrap();
        }
        let zip = z.finish().unwrap().into_inner();
        assert_eq!(extract_exe(&zip).unwrap(), b"MZ new");
        assert!(extract_exe(b"not a zip").is_err());
    }

    #[test]
    fn swaps_the_exe_and_keeps_the_old_one_aside() {
        let dir = std::env::temp_dir().join(format!("mtzd-update-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let exe = dir.join("mtzd-vector.exe");
        std::fs::write(&exe, b"old").unwrap();
        std::fs::write(old_path(&exe), b"older").unwrap();
        install(&exe, b"new").unwrap();
        assert_eq!(std::fs::read(&exe).unwrap(), b"new");
        assert_eq!(std::fs::read(old_path(&exe)).unwrap(), b"old");
        assert!(!dir.join("mtzd-vector.exe.new").exists());
        // A missing exe: nothing changes, nothing left behind.
        let gone = dir.join("missing.exe");
        assert!(install(&gone, b"x").is_err());
        assert!(!gone.exists() && !dir.join("missing.exe.new").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The whole flow against the real latest release (network; run by hand
    /// with --ignored): an old commit gets the release's exe, the release's
    /// own commit is up to date.
    #[test]
    #[ignore]
    fn updates_from_github() {
        let dir = std::env::temp_dir().join(format!("mtzd-update-live-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let exe = dir.join(EXE);
        std::fs::write(&exe, b"old").unwrap();
        let (tx, rx) = channel();
        let old = std::env::var("OLD_COMMIT").unwrap();
        match run(&old, &exe, &tx) {
            Ok(Status::Ready(tag)) => eprintln!("installed {tag}"),
            other => panic!("{other:?}"),
        }
        assert!(matches!(rx.try_recv(), Ok(Status::Downloading(_))));
        let new = std::fs::read(&exe).unwrap();
        assert_eq!(&new[..2], b"MZ", "a Windows exe");
        assert_eq!(std::fs::read(old_path(&exe)).unwrap(), b"old");
        let same = std::env::var("RELEASED_COMMIT").unwrap();
        assert!(matches!(run(&same, &exe, &tx), Ok(Status::UpToDate(_))));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn local_builds_do_not_update() {
        // Tests are built without GITHUB_SHA (outside CI).
        if std::env::var_os("GITHUB_SHA").is_none() {
            assert!(commit().is_none() && !supported());
        }
    }
}
