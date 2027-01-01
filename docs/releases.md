# Cookie Cutter releases

[GitHub Releases](https://github.com/ovenling/cookie-cutter/releases) offers
x86-64 DEBs for Debian 13 and Ubuntu 26.04, an RPM for Fedora 44,
and a [Windows x64 installer](#windows-x64).

See the installation instructions for [native packages](../README.md#debian-ubuntu-and-fedora) and
[Nix](../README.md#install-only-the-package).

GitHub provides the tagged application source as ZIP and tar.gz downloads.
These generated downloads are outside the release manifest and `SHA256SUMS`.

## Verify a download

Replace `TAG` and `FILE` with the release tag and downloaded filename to verify it.

```console
gh release verify-asset TAG FILE -R ovenling/cookie-cutter
```

You can also compare the package checksum with `SHA256SUMS`.
`release-manifest.json` lists the source commit, build targets and checksums.
`source.spdx.json` contains the source software bill of materials.

## Windows x64

Download `Cookie-Cutter-VERSION-x64-setup.exe` from the same release as the
Linux packages. The installer is unsigned. [Verify the download](#verify-a-download)
before opening it.

Setup installs Cookie Cutter for the current account in
`%LOCALAPPDATA%\Programs\Cookie Cutter`. It leaves PATH unchanged. At sign-in, Windows runs the session daemon in the background
to listen for [configured capture shortcuts](../README.md#global-capture-shortcuts).
The setup wizard starts the daemon immediately on installation and upgrade.
Silent setup (`/S`) registers it for sign-in without starting it in the current session.

The only Start menu entry is **Cookie Cutter Settings**. The optional
desktop shortcut opens the same window. On the final screen, **Add a shortcut to the desktop** is checked by default. Preferences are saved in `%APPDATA%\ing.ovenl.cookie_cutter\config.toml`.

Use a configured shortcut or the PowerShell capture command below to freeze
the desktop. Capture starts the background process on demand. The quit
command cancels any active capture and exits the background process.

Install Rolling Pin separately to pin finished images. Cookie Cutter hides
running Rolling Pin images during screenshots by default. Turn on **Include
Rolling Pin images** under **Capture** to keep them visible in screenshots.

To use the CLI in PowerShell, run the executable directly.

```powershell
$cc = "$env:LOCALAPPDATA\Programs\Cookie Cutter\cookie-cutter.exe"
& $cc capture
& $cc status --json
& $cc cancel
& $cc quit
```

Finish editing and close the settings window before upgrading or removing
Cookie Cutter. Run the new installer to upgrade in place. To uninstall, select
**Settings → Apps → Installed apps → Cookie Cutter**. Both operations stop
an idle daemon. Uninstalling keeps your data by default, as do upgrades
and silent uninstalls. Checking **Also permanently delete
all Cookie Cutter app data** removes the preferences,
hotkeys and runtime files in the two `ing.ovenl.cookie_cutter` AppData folders.
Screenshots saved elsewhere are kept.

### Build and verify the installer

On Linux, install the MinGW-w64 POSIX tools, Python 3.11+ and NSIS listed in
the [Windows build job](../.github/workflows/release.yml). The Windows
application uses a separate Cargo manifest and lockfile. Its version must
match the main workspace version. Run the following commands from the repository root.

```sh
export RUSTUP_TOOLCHAIN=1.97.1
rustup toolchain install "$RUSTUP_TOOLCHAIN" --profile minimal --target x86_64-pc-windows-gnu
cargo fetch --locked --manifest-path crates/cookie-cutter-windows/Cargo.toml
bash packaging/windows/build.sh
```

The installer is written under `$CARGO_TARGET_DIR/windows`, defaulting to
`target/windows`. GitHub Actions checks the four executables and their shared GUI library.
It verifies the two launcher imports, DLL exports, architecture, executable
subsystems and DLL import names. Assembly verifies the installer checksum.

The manual PowerShell test checks installation, file versions, shortcuts,
CLI and daemon operation, startup, upgrades, busy files, settings preservation
and removal without taking a screenshot. To run it from the repository
root in a disposable Windows account, set the version and installer path.

```powershell
$version = '0.1.1'
.\packaging\windows\check-installer.ps1 -Installer ".\Cookie-Cutter-$version-x64-setup.exe" -Version $version
```

### Check Windows rendering

The editor and Settings run in separate processes. Both launchers need the
matching `cookie_cutter_windows.dll` in the installation directory. The daemon
and CLI do not load the GUI. Automatic selection prefers a hardware Direct3D 12
adapter. Unsupported adapters, oversized textures, initialization failures
and device loss trigger software rendering.

The Windows editor keeps the capture on the GPU. Pencil, brush, eraser,
shape and ordinary blur previews update changed regions in place.
The editor copies a native-size preview directly to the swap chain and
samples a texture for scaled imports. Text, privacy effects and unsupported
combinations use the CPU reference path for the affected pixels. Copy and
Save always render from the original capture and document, independently of
the preview.

To diagnose a driver issue, set `COOKIE_CUTTER_RENDERER` before launching
the application. Use `cpu` for the software painter, `dx12` to also allow a
software Direct3D device such as WARP, or `auto` to log normal selection.
The renderer is reported on stderr when the variable is set. A running
daemon passes its own environment to newly started editors.

Set `COOKIE_CUTTER_FRAME_PROFILE=1` to print update, presentation and
total frame times to stderr. These wall-clock times include any waits on
the drawing thread. They do not measure when a monitor displays a frame.
The `DX12-copy` label indicates a direct GPU copy. To compare synthetic
GPU previews with the reference renderer on a Windows development machine, run
`cargo test --manifest-path crates/cookie-cutter-windows/Cargo.toml --lib preview_matches_reference -- --ignored`.

Run the following in an unlocked test session with one display. The test
opens Settings, resizes it, imports a striped image and checks arrow, pencil,
rectangle, ellipse, blur and undo with real mouse and keyboard input. For the DX12 check, a software
Direct3D driver is sufficient. It does not establish hardware performance.

```powershell
$bin = "$env:LOCALAPPDATA\Programs\Cookie Cutter"
foreach ($mode in 'auto', 'cpu', 'dx12') {
    .\tests\windows\rendering.ps1 -Bin $bin -Renderer $mode
}
```

### Check mixed-DPI capture

On a disposable Windows desktop with two extended displays at different
scales, run the [monitor test](../tests/windows/monitors.ps1) in a fresh
PowerShell process. It moves the pointer, covers the screens with solid
colors and checks the editor bounds and captured pixels on both displays.

```powershell
powershell.exe -NoProfile -STA -File .\tests\windows\monitors.ps1 -Bin "$env:LOCALAPPDATA\Programs\Cookie Cutter"
```

## Publishing a release

Enable immutable releases in GitHub. Restrict `v*` tags to trusted maintainers
with a tag ruleset where available.

Cachix is optional. Set the Actions variable `CACHIX_CACHE` to the cache
name to use it before the Nix flake check and build. For a private cache,
set the Actions secret `CACHIX_READ_TOKEN` to a read-only token. Set
`CACHIX_AUTH_TOKEN` to a write token to upload and pin the Nix
outputs after the tag build. Cache failures do not block the release.

Push a `vMAJOR.MINOR.PATCH` tag matching the workspace version in `Cargo.toml`.
The [release workflow](../.github/workflows/release.yml) builds DEB and RPM
packages for the [configured targets](../.github/release.json), a Windows installer
and the Nix packages. It verifies the tag and draft assets before publishing them together with
`release-manifest.json` and `SHA256SUMS` using the built-in `GITHUB_TOKEN`
and verifies the immutable release.

The Windows job passes its SHA-256 digest separately from the installer.
Assembly checks the installer, native packages and Nix outputs
against the pinned commit and version, then adds the SPDX
inventory, manifest and `SHA256SUMS`. Only the publish job has `contents: write`. It checks
the checksum list against the digest from assembly, verifies the exact
file set and checks every uploaded digest before publishing. It uses
`attestations: read` to verify the published release with `gh release verify`.

The publisher retries draft lookup and attestation verification if GitHub
needs time to show them. Each check allows up to two minutes of backoff.
It never retries release creation, uploads or publication automatically.

If an upload stops, rerun the failed publish job from the same run to reuse
the original files. The publisher fills in missing assets on a matching
draft. It refuses conflicting assets, prereleases, changed tags and already
published releases. If a final check fails after publication, verify the
existing release before preparing a new version.

## Third-party notices

After updating dependencies, refresh the Linux notices from the locked sources.
The release workflow checks this file. Windows setup generates its own notices.

```sh
cargo fetch --locked
python3 packaging/notices.py --linux packaging/THIRD-PARTY-NOTICES.txt
```

The GNOME Shell extension includes the MIT grant for Ovenling's code.
GNOME Shell retains its own GPL terms. See the
[GNOME extension license guidelines](https://gjs.guide/extensions/review-guidelines/review-guidelines.html).
