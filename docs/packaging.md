# Packaging and installers

Spec: [SPEC §0](SPEC.md) (Packaging), [§13](SPEC.md) M4. Epic #29.

## How builds are produced

`.github/workflows/release.yml` builds every installer. It runs on **manual dispatch**
(Actions > release > Run workflow) and on **`v*` tags**, and also on pull requests that touch
`packaging/` or the workflow itself, so packaging changes are proven before merging.

Builds are **private**: installers are uploaded as workflow artefacts (14-day retention). No
GitHub Release is created and nothing is submitted to Flathub. A `SHA256SUMS-<version>`
artefact lists the hash of every installer.

The version comes from the tag (`v1.2.3` -> `1.2.3`), otherwise from `Cargo.toml` plus the short
commit (`0.0.0-dev.abc1234`).

## Signing (not yet)

All installers are **unsigned**. Each platform has a signing step in the workflow that is skipped
until its secret exists. To enable signing later, add the secrets in
Settings > Secrets and variables > Actions; never commit certificates or passwords.

| Platform | Secrets the stub will look for |
|---|---|
| Windows (Authenticode) | `WINDOWS_CERT_PFX_BASE64`, `WINDOWS_CERT_PASSWORD` |
| macOS (Developer ID + notarisation) | `MACOS_CERT_P12_BASE64`, `MACOS_CERT_PASSWORD`, `APPLE_ID`, `APPLE_TEAM_ID`, `APPLE_APP_PASSWORD` |

Until then, expect the warnings below.

## Pinned tools

Every packaging tool is pinned to an exact version (and a SHA-256 where it is downloaded); bump
them deliberately, not by floating tags.

## Windows (#245)

Artefacts: `Locus-<version>-windows-setup.exe` (Inno Setup 7.1.1) and
`Locus-<version>-windows-portable.zip` (`locus.exe`, `locus-cli.exe`, licence, notices).

The installer is **per-user** (no admin rights; installs to `%LOCALAPPDATA%\Programs\Locus`),
adds a Start menu entry, registers the `.lcs`, `.locus` and `.locusplugin` file types under
`HKCU\Software\Classes`, and has an uninstaller (Settings > Apps) that removes the files and the
registry keys. Double-clicking a `.locus` file runs `locus.exe "<file>"`, which opens it.
`.locusplugin` is registered so Windows recognises the type; the app does not yet install a plugin
from a double-click (use Plugins > Install from file).

CI installs, associates, runs `locus-cli.exe`, uninstalls and checks nothing is left behind.
The script is `packaging/windows/locus.iss`; the stable `AppId` GUID must never change.

### SmartScreen warning (unsigned)

Until the binaries are signed, Windows shows **"Windows protected your PC"** the first time you run
the installer or `locus.exe`: click **More info**, then **Run anyway**. A browser-downloaded file
can be unblocked beforehand with right-click > Properties > **Unblock**. The warning fades as the
file gains reputation, and disappears with an Authenticode certificate (see Signing).

## macOS (#246)

Artefact: `Locus-<version>-macos-universal.dmg` containing `Locus.app` (arm64 + x86_64, built
natively on a macOS runner and joined with `lipo`), an `Applications` shortcut and a short
"READ ME FIRST". The bundle has an icon, an `Info.plist` declaring the `.lcs` / `.locus` document type
(UTI `io.github.nerdtisan.locus.document`) and `.locusplugin`, and carries `locus-cli` in
`Contents/Resources`. It is ad-hoc signed (required for arm64 to run) but **not** Developer-ID
signed or notarised; both steps are stubbed in the workflow for a future Apple account
(`SIGN_IDENTITY` is honoured by `packaging/macos/build-dmg.sh`).

CI mounts the dmg, checks both architectures and the signature, runs `locus-cli`, and launches the
GUI binary for 10 seconds.

Known limitation: Finder delivers a double-clicked document as an Apple Event, not a command-line
argument, and the GUI toolkit does not forward that yet. So double-clicking a `.locus` launches
Locus but does not open the file; use File > Open. (The command line `locus file.locus` works.)

### Gatekeeper warning (unsigned)

macOS says Locus "cannot be opened because Apple cannot check it for malicious software". Once:
drag Locus to Applications, Control-click it > **Open** > **Open**; or System Settings >
Privacy & Security > **Open Anyway**; or `xattr -dr com.apple.quarantine /Applications/Locus.app`.

## Linux: AppImage (#247) and .deb (#249)

Artefacts: `Locus-<version>-linux-x86_64.AppImage` (appimagetool 1.9.1) and
`locus_<version>_amd64.deb`. Both are built from the same staged tree
(`packaging/linux/stage.sh`): `locus` and `locus-cli`, a desktop entry, MIME types for `.lcs`, `.locus`
and `.locusplugin`, and the icon (SVG plus 48/256/512 px PNGs). The binaries are built in the
Debian 12 dev container, so they need glibc 2.36 or newer.

The AppImage does not bundle system libraries: it needs a working GPU driver stack
(Vulkan or OpenGL), `libxkbcommon` and X11 or Wayland on the host, like any wgpu application.
Run it with `chmod +x Locus-*.AppImage && ./Locus-*.AppImage` (or
`--appimage-extract-and-run` if FUSE is missing). The `.deb` declares the common ones as
Recommends; install with `sudo apt install ./locus_*.deb`.

CI smoke tests: the AppImage is extracted, its CLI run and the GUI started under Xvfb with
software Vulkan; the `.deb` is installed in clean `debian:bookworm` and `ubuntu:24.04`
containers, the desktop file validated, the GUI started under Xvfb, and the package removed.

## Linux: Flatpak (#248)

Artefact: `Locus-<version>-linux-x86_64.flatpak`, a single-file bundle (manifest
`packaging/flatpak/io.github.nerdtisan.Locus.yml`, runtime `org.freedesktop.Platform` 26.08).
It is private: there is no Flathub submission. The manifest repackages the release binaries CI
already built (no Rust compile inside the sandbox).

Install and run (the runtime comes from Flathub):

```bash
flatpak remote-add --user --if-not-exists flathub https://dl.flathub.org/repo/flathub.flatpakrepo
flatpak install --user Locus-*.flatpak
flatpak run io.github.nerdtisan.Locus
```

Sandbox: Wayland/X11, GPU (`--device=dri`) and nothing else - **no filesystem and no network
access**. Open/Save dialogs go through the file chooser portal, so Locus only sees files you pick.
(`locus-cli` is available as `flatpak run --command=locus-cli io.github.nerdtisan.Locus`.)

CI installs the bundle, runs the CLI and starts the GUI headless under Xvfb.

## Data folder (#667)

By default the desktop app keeps its settings, window layout, recent files, fonts and plugins in
the OS's data folder (`%APPDATA%\locus\data` on Windows). To keep them somewhere else, such as a
test run that must not touch your own settings, start Locus with `--data-dir <folder>` or set
`LOCUS_DATA_DIR`. The option wins over the variable. The folder is made if it is missing. If it
can't be created or written to, Locus says why and doesn't start; it never falls back to the usual
folder. While a different folder is in use, the status bar says **Custom data folder** (hover for
the path). The web build is unchanged.
