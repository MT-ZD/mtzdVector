# Packaging

App id: `pro.mtzd.MtzdVector` · MIME type: `application/x-mtzdvector` (`*.mvec`)

| File | Purpose |
|---|---|
| `pro.mtzd.MtzdVector.desktop` | Launcher; handles `.mvec` (`MimeType=`) and opens every file passed (`%F`) |
| `pro.mtzd.MtzdVector.xml` | shared-mime-info definition of `.mvec` (glob + `{"artboards"` magic) |
| `pro.mtzd.MtzdVector.metainfo.xml` | AppStream metadata |
| `pro.mtzd.MtzdVector.thumbnailer` | freedesktop thumbnailer template (Dolphin, GNOME Files, Nemo, Thunar…); installed as `mtzdVector.thumbnailer` |
| `flatpak/` | Flatpak manifest (preferred packaging) |

Icons are generated from `logo.svg`: `mtzd-vector --write-icons DIR` writes
`DIR/NxN/apps/pro.mtzd.MtzdVector.png`.

Thumbnails come from the app itself (CPU render of the first artboard):

    mtzd-vector --thumbnail INPUT|- OUTPUT.png|- [SIZE]

## Flatpak

    packaging/flatpak/build.sh [--run] [--clean] [--bundle]

The script vendors the crates (`cargo-sources.json`, regenerated whenever
`Cargo.lock` changes), then builds and installs or updates the app for the
current user.

Flatpak exports the desktop entry, icons, MIME type and metainfo, so `.mvec`
files open in mtzdVector. It can't export thumbnailers, so the app writes
`~/.local/share/thumbnailers/mtzdVector.thumbnailer` on the host when it
starts (`Exec=flatpak run --command=mtzd-vector pro.mtzd.MtzdVector
--thumbnail %i %o %s`), unless a native build's working entry is there. The
`/tmp` permission lets it write the PNG where the file manager asks.

CI uses `build.sh --bundle-only`, which leaves any installed copy alone.

## AppImage

    cargo build --release
    packaging/appimage/build.sh target/release/mtzd-vector mtzd-vector.AppImage

The AppImage contains the app only, so build it on an old distro: it needs
that distro's glibc or newer. On start it registers the `.AppImage` file
itself as the launcher and thumbnailer.

## CI and releases

Every push to `main` runs **Build** (`.github/workflows/build.yml`): the
Linux tarballs and AppImages, the Flatpaks and the Windows zip, kept as
workflow artifacts named after the commit. Publishing is manual: Actions ›
**Release** › Run workflow takes the newest successful Build of `main`,
picks the next version (patch, minor or major bump of the latest release,
or an exact version), renames the files to it, and creates the tag and the
GitHub Release with generated notes. Nothing is rebuilt.

## Windows

CI builds `mtzd-vector.exe` with MSVC (`windows` job in
`.github/workflows/build.yml`) and zips it with the license and readme.
It also builds an installer with Inno Setup (`windows/mtzd-vector.iss`) and
checks it with a silent install and uninstall. The installer is per user
(`%LOCALAPPDATA%\Programs\mtzdVector`, no admin prompt, and writable for
the updater), makes mtzdVector the default app for `.mvec` and offers it
under "Open with" for SVG, PDF, AI and EPS. To build it locally:
`iscc packaging\windows\mtzd-vector.iss` after `cargo build --release`.

Explorer thumbnails come from `crates/thumbs-win`, a COM
`IThumbnailProvider` DLL that shows the `preview.png` every saved document
carries. CI builds it first and embeds it in the exe (`MTZD_THUMBS_DLL`,
read by `build.rs`); on every start the app writes it to
`%LOCALAPPDATA%\mtzdVector\thumbnails` under a hashed name and registers it
for the user (`src/platform/thumbs_win.rs`, also `--install-desktop`). So
the installer, the portable zip and auto-updates all bring it.
`build.rs` embeds `windows/mtzd-vector.ico` (made from `logo.svg`) as the
exe icon and records the commit (`GITHUB_SHA`), which the updater
(`src/update.rs`) compares with the latest release's tag through the GitHub
API. A newer release's zip is downloaded, checked against the asset's
SHA-256, and its exe swapped in beside the running one (renamed to
`mtzd-vector.exe.old`, deleted on the next start). Local builds have no
commit and don't update. Release builds are GUI programs (no console window); command-line
modes such as `--export` attach to the terminal they were started from.

## Native builds

A native binary registers itself on start (and with `--install-desktop`):
desktop entry, icons, MIME type and thumbnailer in `~/.local/share`, pointing
at the running executable.

## Dolphin thumbnails (KDE)

KIO reads freedesktop `.thumbnailer` files, so Dolphin uses the same entry
as GNOME Files. If Dolphin's preview settings were saved before, tick
"mtzdVector" under Settings → Interface → Previews.
