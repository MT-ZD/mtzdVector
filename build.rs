// The build's commit (CI), and on Windows the exe's icon and version info.
fn main() {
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
