// The build's commit (CI), the Explorer thumbnail handler to carry (CI,
// Windows), and on Windows the exe's icon and version info.
fn main() {
    // The handler DLL (crates/thumbs-win), built first: the app installs it
    // from itself, so updates bring it along. Empty when not given.
    println!("cargo:rerun-if-env-changed=MTZD_THUMBS_DLL");
    let out = std::path::PathBuf::from(std::env::var("OUT_DIR").unwrap()).join("thumbs.dll");
    // Relative paths are from the package (the repository root).
    let dll = std::env::var("MTZD_THUMBS_DLL").ok().filter(|p| !p.is_empty()).map(|p| std::path::Path::new(&std::env::var("CARGO_MANIFEST_DIR").unwrap()).join(p).to_string_lossy().into_owned());
    if let Some(p) = &dll {
        println!("cargo:rerun-if-changed={p}");
    }
    let bytes = dll.map(|p| std::fs::read(&p).unwrap_or_else(|e| panic!("MTZD_THUMBS_DLL {p}: {e}"))).unwrap_or_default();
    std::fs::write(&out, bytes).unwrap();
    println!("cargo:rerun-if-changed=packaging/windows/mtzd-vector.ico");
    // The commit a CI build comes from: the updater compares releases to it.
    println!("cargo:rerun-if-env-changed=GITHUB_SHA");
    println!("cargo:rustc-env=MTZD_COMMIT={}", std::env::var("GITHUB_SHA").unwrap_or_default());
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("packaging/windows/mtzd-vector.ico").set("ProductName", "mtzdVector").set("FileDescription", "mtzdVector");
        if let Err(e) = res.compile() {
            // A missing resource compiler costs the icon, not the build.
            println!("cargo:warning=no exe icon: {e}");
        }
    }
}
