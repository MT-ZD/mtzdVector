//! Explorer thumbnails for `.mvec`: the handler DLL (`crates/thumbs-win`)
//! travels inside the exe (CI builds), so installs, portable copies and
//! auto-updates all get it. On start it is written to the local app data
//! dir under a name made of its hash (a loaded old one can't be replaced,
//! a new name never needs to) and registered for the user.

use std::path::PathBuf;

static DLL: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/thumbs.dll"));

/// `crates/thumbs-win` CLSID.
const CLSID: &str = "{2710E8BF-394D-46A2-A573-D96BEB7C17EF}";
/// Explorer's thumbnail handler slot (IThumbnailProvider).
const SLOT: &str = "{E357FCCD-A995-4576-B01F-234630154E96}";
const PREFIX: &str = "mtzd_vector_thumbs-";

fn dir() -> Option<PathBuf> {
    Some(dirs::data_local_dir()?.join("mtzdVector").join("thumbnails"))
}

/// Install and register the handler when this build carries one. Returns
/// whether anything changed.
pub fn install() -> Result<bool, String> {
    if DLL.is_empty() {
        return Ok(false);
    }
    let dir = dir().ok_or("no local app data folder")?;
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let hash: String = sha2::Digest::finalize(<sha2::Sha256 as sha2::Digest>::new_with_prefix(DLL)).iter().take(8).map(|b| format!("{b:02x}")).collect();
    let file = dir.join(format!("{PREFIX}{hash}.dll"));
    let mut changed = false;
    if std::fs::read(&file).map(|d| d != DLL).unwrap_or(true) {
        let tmp = file.with_extension("tmp");
        std::fs::write(&tmp, DLL).map_err(|e| e.to_string())?;
        std::fs::rename(&tmp, &file).map_err(|e| e.to_string())?;
        changed = true;
    }
    let path = file.to_string_lossy().into_owned();
    let server = format!(r"Software\Classes\CLSID\{CLSID}\InprocServer32");
    let wanted = [
        (format!(r"Software\Classes\CLSID\{CLSID}"), None, "mtzdVector thumbnails".to_string()),
        (server.clone(), None, path.clone()),
        (server, Some("ThreadingModel"), "Apartment".to_string()),
        (format!(r"Software\Classes\.mvec\ShellEx\{SLOT}"), None, CLSID.to_string()),
    ];
    for (key, name, value) in &wanted {
        if reg::get(key, *name).as_deref() != Some(value.as_str()) {
            reg::set(key, *name, value)?;
            changed = true;
        }
    }
    // Copies of other versions (a loaded one stays until the next start).
    for e in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        if name.starts_with(PREFIX) && e.path() != file {
            let _ = std::fs::remove_file(e.path());
        }
    }
    if changed {
        use windows_sys::Win32::UI::Shell::{SHCNE_ASSOCCHANGED, SHCNF_IDLIST, SHChangeNotify};
        unsafe { SHChangeNotify(SHCNE_ASSOCCHANGED as i32, SHCNF_IDLIST, std::ptr::null(), std::ptr::null()) };
    }
    Ok(changed)
}

/// String values under HKEY_CURRENT_USER.
mod reg {
    use windows_sys::Win32::System::Registry::{HKEY_CURRENT_USER, REG_SZ, RRF_RT_REG_SZ, RegGetValueW, RegSetKeyValueW};

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain([0]).collect()
    }

    pub fn get(key: &str, name: Option<&str>) -> Option<String> {
        let (k, n) = (wide(key), name.map(wide));
        let np = n.as_ref().map_or(std::ptr::null(), |n| n.as_ptr());
        let mut buf = vec![0u16; 1024];
        let mut bytes = (buf.len() * 2) as u32;
        let err = unsafe { RegGetValueW(HKEY_CURRENT_USER, k.as_ptr(), np, RRF_RT_REG_SZ, std::ptr::null_mut(), buf.as_mut_ptr().cast(), &mut bytes) };
        if err != 0 {
            return None;
        }
        let len = (bytes as usize / 2).saturating_sub(1).min(buf.len());
        Some(String::from_utf16_lossy(&buf[..len]))
    }

    pub fn set(key: &str, name: Option<&str>, value: &str) -> Result<(), String> {
        let (k, n, v) = (wide(key), name.map(wide), wide(value));
        let np = n.as_ref().map_or(std::ptr::null(), |n| n.as_ptr());
        let err = unsafe { RegSetKeyValueW(HKEY_CURRENT_USER, k.as_ptr(), np, REG_SZ, v.as_ptr().cast(), (v.len() * 2) as u32) };
        if err != 0 { Err(format!("registry {key}: error {err}")) } else { Ok(()) }
    }
}
