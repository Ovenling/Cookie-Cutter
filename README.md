# Cookie Cutter

> [!NOTE]
> This project is made with AI.

> [!WARNING]
> This project is still in early development. Bugs, incomplete features, and
> breaking changes are likely before 1.0.

[Download a release](https://github.com/ovenling/cookie-cutter/releases) · [Verify a download](docs/releases.md#verify-a-download) · [Installation instructions](#installation)

Cookie Cutter is a local-only screenshot and annotation tool for [Windows 11 x64](#windows-11-x64) and Linux on X11 or Wayland. It captures every active monitor at once, freezes the desktop behind an editor, supports multiple disjoint capture regions, and can copy, save, or send the finished image to Rolling Pin.

![Cookie Cutter’s annotation toolbar above a snowy cabin marked with an arrow and “Meet here”](docs/images/screenshot.webp)

On Linux, Cookie Cutter supports native X11 sessions and native Wayland sessions on Hyprland, Sway, Niri, MangoWC, LabWC, Wayfire, KDE Plasma, and GNOME. It consists of:

- `cookie-cutterd`, a per-user daemon that owns capture, clipboard, and editor state;
- `cookie-cutter`, a small command-line client used by shortcuts and scripts;
- an egui toolbar and OpenGL ES canvas whose content rendering is shared with final export;
- a CPU reference renderer for the headless path and diagnostics, plus deterministic PNG encoding.

Cookie Cutter does not upload screenshots, use a network service or keep screenshot history. [Global capture shortcuts](#global-capture-shortcuts) are optional. On Windows, set a shortcut in **Cookie Cutter Settings** or use the [PowerShell command](#windows-11-x64). On Linux, you can also configure the compositor to run `cookie-cutter capture`. Desktop portal backends can create a screenshot file as part of capture; see [Requirements](#requirements).

> [!IMPORTANT]
> The author uses Cookie Cutter daily on Hyprland. Broader compatibility and recovery testing are still in progress. See [Limitations and development status](#limitations-and-development-status).

The tray icon starts a capture while the daemon is running. Right-click for **Settings**, **About Cookie Cutter** or **Quit Cookie Cutter**. Linux requires a StatusNotifierItem host with menu support.

## Contents

- [Windows 11 x64](#windows-11-x64)
- [Features](#features)
- [Requirements](#requirements)
- [Installation](#installation)
- [Starting Cookie Cutter](#starting-cookie-cutter)
- [Compositor setup](#compositor-setup)
- [Using the editor](#using-the-editor)
- [Rolling Pin integration](#rolling-pin-integration)
- [Command-line interface](#command-line-interface)
- [Configuration](#configuration)
- [Security and privacy](#security-and-privacy)
- [Limitations and development status](#limitations-and-development-status)
- [Troubleshooting](#troubleshooting)
- [Architecture](#architecture)
- [Building and contributing](#building-and-contributing)

## Windows 11 x64

Install [the per-user Windows package](docs/releases.md#windows-x64). The
installer is unsigned. Open **Cookie Cutter Settings** from Start or the
optional desktop shortcut. Setup finishes without launching a capture.
Choose a [global capture shortcut](#global-capture-shortcuts) and press
it to freeze the desktop. Drag a region, choose a drawing tool and press
**Enter** to copy, **Ctrl+S** to save, **Ctrl+Shift+S** to choose a path,
or **Esc** to cancel.

The setup wizard starts Cookie Cutter in the background immediately and registers it for future sign-ins. On the final screen, **Add a shortcut to the desktop** is checked by default.

The installer leaves PATH unchanged. To use the CLI in PowerShell, run:

```powershell
$cc = "$env:LOCALAPPDATA\Programs\Cookie Cutter\cookie-cutter.exe"
& $cc capture --wait
& $cc --file "C:\Pictures\example.png"
& $cc status --json
& $cc cancel
& $cc quit
```

Capture and file import start the per-session daemon on demand. The CLI also
accepts encoded bytes on standard input. Imports are limited to 64 MiB and
support PNG, JPEG, GIF, BMP, TIFF, WebP and ICO. Imported images open on
the monitor under the pointer and use Save As. Copy publishes both PNG
and DIBV5 to the Windows clipboard. Quick Save maps the shared directory
settings to Windows known folders, with Pictures as the default root.

Preferences live in `%APPDATA%\ing.ovenl.cookie_cutter\config.toml`.
Install [Rolling Pin](#rolling-pin-integration) or Pantry separately and enable
the corresponding integration in Settings. Both are off by default. With
Rolling Pin enabled, the editor asks it to hide pins during capture unless
**Include Rolling Pin images** is checked.

On Windows, the editor and Settings share `cookie_cutter_windows.dll`. Keep it
beside both launchers. They use Direct3D 12 on a compatible hardware adapter
and fall back to software if none is available. Set `COOKIE_CUTTER_RENDERER=cpu`
to use software explicitly. See [renderer checks](docs/releases.md#check-windows-rendering)
for diagnostics.

The Windows editor uses a single borderless surface spanning the virtual
desktop, with the toolbar on the monitor under the pointer. Selections and
annotations use physical desktop pixels. With **Region** active, hover over a
sidebar, toolbar or other panel and click the outline to select it. Hold
**Alt** to select the whole window. Under **Capture**, you can switch
**Easy section selection** and **Easy window selection** on or off independently.
The **Limits** page controls the analysis time, window count and number of
suggestions. Section detection runs locally on the frozen desktop after
the first frame. It skips imported images. Protected content may appear blank.
Windows handles notification duration. Text uses the shared CPU renderer
with installed fonts, so glyph fallback and spacing can differ from Linux.

The Windows CLI supports the commands shown by `& $cc --help`. The compositor,
portal, per-command notification flags, systemd and XDG instructions below
apply to Linux. See [Windows builds and installer checks](docs/releases.md#build-and-verify-the-installer).

## Features

### Multi-monitor capture

- Captures all active outputs as one transaction.
- Uses `ext-image-copy-capture-v1` when available, falls back to `wlr-screencopy`, and uses the desktop Screenshot portal when neither native protocol is advertised.
- Preserves monitor transforms, fractional-scale geometry, and relative desktop positions.
- Freezes each monitor behind a full-screen editor surface.
- By default, includes every screen in Copy, Save, and Pin; this can be disabled to require an explicit region.
- Allows regions and annotations to cross output boundaries in global logical coordinates.

### Multiple capture regions

- Add, move, resize, multi-select, and delete regions.
- Keep several disconnected regions in one screenshot.
- Preserve the regions' relative positions.
- Export transparent pixels in the gaps instead of forcing a background color.
- Show configurable repeating-color borders for regions and animated outlines for the current selection; the defaults alternate black and white.

### Edit an existing image

- Open an image from a file with `cookie-cutter --file PATH`.
- Pipe encoded image bytes directly into Cookie Cutter, for example `grim | cookie-cutter`.
- Preserve the imported image's native pixel dimensions, centering smaller images without upscaling and reducing only images that exceed one monitor.
- Treat the complete image as one implicit region until the user creates an explicit region.
- Remove the implicit region as soon as an explicit region exists, so Copy, Save, and Pin use only the explicit region union.
- Use the system Save As dialog for imported images without deriving a destination from the source path.

### Retained annotations

Every annotation stays editable until the capture is finalized:

- Pencil
- Brush
- Rectangle, Star, Heart, N-gon, Triangle, Diamond, and Hexagon
- Ellipse
- Arrow
- Numbered Step
- Text
- Highlight
- Blur Highlight
- Blur
- Smart censor
- Pixelate
- Strong blur
- Strong pixelate
- Eraser

Use Select to pick existing objects to change their colors, widths, fills, text properties, and other applicable parameters. Selection supports movement, resizing, deletion, stable forward/backward ordering, and undo/redo.

### Text editing

- A multiline egui text field in the toolbar, with immediate focus when creating text.
- Text selection, clipboard shortcuts, Home/End, and word navigation.
- Left, center, and right horizontal alignment; top, middle, and bottom vertical alignment.
- Light, normal, medium, semibold, bold, and black weights.
- Searchable installed font families and editable font size.
- Shaping, wrapping and fallback fonts for preview and export using Pango on Linux and cosmic-text on Windows.
- Clicking active text on the canvas positions the toolbar field's caret using shaped hit testing.

### Copy, save, and pin

- Copy the final PNG to the system clipboard.
- Quick-save ordinary captures atomically to a configured XDG user directory without overwriting an existing file.
- Save imported images through the system Save As dialog, also without overwriting an existing file.
- Optionally show a desktop notification after a confirmed Copy or Save.
- Send the exact exported PNG to the separate Rolling Pin application.
- Keep transparent gaps when exporting multi-region images to Rolling Pin.
- Choose 0, 4, 8, 16, 32, 48, 64, or 128 export pixels of output padding around each capture region for Copy, Save, or Pin. Zero preserves the exact selection; padding uses surrounding pixels from the frozen capture and clips at captured output edges.

### Local and bounded operation

- No networking, telemetry, uploads, plugins, shell hooks, or persistent project files.
- Per-user control socket, scoped to the sign-in session on Windows.
- Checked limits for capture size, export size, image memory, scene objects, text, and history.
- Event-driven idle operation rather than a fixed polling loop.
- Best-effort protection and clearing of CPU pixel buffers.

## Requirements

Windows requires Windows 11 x64. The following requirements apply to Linux.

The Linux build uses Wayland in Wayland sessions, including when XWayland is running. In an X11 session it connects to the X server directly.

| Desktop | Capture | Editor |
| --- | --- | --- |
| X11 | X11 root pixels, optional XFixes cursor | Borderless editor window per monitor |
| Hyprland, Sway, Niri, MangoWC, LabWC, Wayfire | ext-image-copy or wlr-screencopy | Layer-shell overlays |
| KDE Plasma / KWin | Desktop Screenshot portal | Layer-shell overlays |
| GNOME | Desktop Screenshot portal | Native xdg-shell fullscreen windows on each output |

Plasma and GNOME need `xdg-desktop-portal` and their desktop's portal backend
(`xdg-desktop-portal-kde` or `xdg-desktop-portal-gnome`). The optional GNOME Shell
extension enables automatic window and section selection. Assign
`cookie-cutter capture` to a desktop keyboard shortcut.
Rolling Pin and Pantry remain separate applications with their own desktop setup.

If you use layer animations on MangoWC, [exempt the editor](#mangowc-layer-rules)
so the frozen image appears immediately.

The [Screenshot portal](https://flatpak.github.io/xdg-desktop-portal/docs/doc-org.freedesktop.portal.Screenshot.html)
may ask for permission before opening the editor. Cancel the prompt or run
`cookie-cutter cancel` to cancel capture. Permission has a 60-second deadline.
The portal controls cursor inclusion and screenshot file storage; Cookie Cutter
reads the returned local image and leaves that desktop-owned file in place.
Whole-desktop portal images are split using the logical monitor layout and the
image's scale. A mismatched image extent or changed layout aborts capture.

On X11, use a local TrueColor display with EGL X11 support. Cookie Cutter
uses RandR monitor geometry, with Xinerama or the root window as a fallback.
It reads visible windows from the window manager for automatic selection,
uses the existing section detector and serves PNGs through the X11 clipboard.
XFixes is required only to include the cursor. The Wayland capture backend
preference is ignored. Both backends need EGL, OpenGL ES 2, Cairo/Pango,
GdkPixbuf, fonts, libxkbcommon, the session runtime directory and logind.
Save As and opening QR links use the desktop portals on either backend.

The Wayland runtime needs:

- a Wayland compositor with `zwlr_layer_shell_v1` or `xdg_wm_base`;
- `ext-image-copy-capture-v1`, `zwlr_screencopy_manager_v1`, or a desktop Screenshot portal;
- `xdg-output` logical output information;
- `wl_shm`;
- EGL with Wayland platform support, OpenGL ES 2, Cairo/Pango, and GdkPixbuf image loaders;
- libxkbcommon and installed fonts;
- a Wayland clipboard backend:
  - ext-data-control,
  - wlr-data-control, or
  - core `wl_data_device_manager` with a valid input serial;
- a graphical user session with `WAYLAND_DISPLAY` and `XDG_RUNTIME_DIR`;
- systemd/logind for the provided service and suspend/lock lifecycle integration;
- a desktop file chooser portal backend for Save As and saving imported images, and an OpenURI portal for opening decoded QR web links. Ordinary screenshot saving does not require a chooser.

See [verification coverage](#current-verification)
for the desktop versions tested and the limits of those checks.

## Installation

For Windows, see [Windows 11 x64](#windows-11-x64).

### Debian, Ubuntu and Fedora

Choose the x86-64 package for your distribution and version on
[GitHub Releases](https://github.com/ovenling/cookie-cutter/releases).
The release workflow targets Debian 13, Ubuntu 26.04 and Fedora 44.
[Verify the download](docs/releases.md#verify-a-download) before installing it.

Run the command for your distribution from the download directory, using
the actual package filename.

| Distribution | Install command |
| --- | --- |
| Debian or Ubuntu | `sudo apt install ./FILE.deb` |
| Fedora | `sudo dnf install ./FILE.rpm` |

The package starts the user service at the next graphical login if the desktop
activates `graphical-session.target` and imports `XDG_RUNTIME_DIR` along with
`DISPLAY` on X11 or `WAYLAND_DISPLAY` on Wayland. Import `XAUTHORITY` on X11 if set. To use Cookie Cutter in the current session, run

```console
systemctl --user daemon-reload
systemctl --user start ing.ovenl.cookie_cutter.service
cookie-cutter status
```

Run `cookie-cutter capture` to take a screenshot or open **Cookie Cutter Settings**
from the application menu.

### Install on NixOS

These steps assume an existing NixOS flake. While the repository is private,
Nix needs GitHub read access to `Ovenling/Cookie-Cutter` even when using Cachix.

**Without Cachix**, go straight to the installation steps below. Nix uses
your configured caches and builds any missing packages locally.

**With Cachix**, [enable the Ovenling cache](#enable-cachix-on-nixos) first.
Then follow the same steps. On x86-64 Linux, Nix can download a matching
build. Keep the app’s pinned inputs to maximize cache hits.

Add this input at the top level of your system’s `flake.nix`.

```nix
inputs.cookie-cutter.url = "github:Ovenling/Cookie-Cutter/v0.1.1";
```

Bind the inputs in your existing `outputs` function with
`outputs = inputs@{ nixpkgs, ... }: ...`. Add the following entries to
your host’s `nixpkgs.lib.nixosSystem` module list, keeping your other modules.

```nix
modules = [
  ./configuration.nix
  inputs.cookie-cutter.nixosModules.default
  ({ pkgs, ... }: {
    services.cookie-cutter = {
      enable = true;
      package = inputs.cookie-cutter.packages.${pkgs.stdenv.hostPlatform.system}.default;
    };
  })
];
```

From the flake directory, replace `HOST` with the name under
`nixosConfigurations` and apply the configuration.

```sh
sudo nixos-rebuild switch --flake .#HOST
```

Keep the updated `flake.lock`. Run `cookie-cutter capture` in a graphical session.

#### Enable Cachix on NixOS

This optional step trusts Ovenling’s signing key system-wide. Do it once
for all Ovenling apps. Add these settings inside `configuration.nix`,
appending to existing lists if present. The cache is public and needs no token.

```nix
nix.settings.substituters = [ "https://ovenling.cachix.org" ];
nix.settings.trusted-public-keys = [
  "ovenling.cachix.org-1:vqCffyVwImYT90BabnmfjphNsqCeiFj7KHYtrf/by10="
];
```

Before adding the app, rebuild with your host name and check that both
the URL and the signing key appear in the output.

```sh
sudo nixos-rebuild switch --flake .#HOST
grep -F ovenling.cachix.org /etc/nix/nix.conf
```

### Home Manager

For one user, import the Home Manager module. The package, app, NixOS module
and Home Manager module each have a `default` and a `cookie-cutter` export.
Add Cookie Cutter to your flake inputs.

```nix
{
  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";

    home-manager = {
      url = "github:nix-community/home-manager";
      inputs.nixpkgs.follows = "nixpkgs";
    };

    cookie-cutter = {
      url = "github:ovenling/cookie-cutter";
      inputs.nixpkgs.follows = "nixpkgs";
      inputs.home-manager.follows = "home-manager";
    };
  };
}
```

Pass `extraSpecialArgs = { inherit inputs; };` to `homeManagerConfiguration`, then import the module in the user's Home Manager configuration:

```nix
{
  inputs,
  ...
}:

{
  imports = [
    inputs.cookie-cutter.homeManagerModules.default
  ];

  services.cookie-cutter = {
    enable = true;
    autostart = true;

    settings = {
      capture.dimAmount = 0.35;
      editor.defaultTool = "region";
      save.directory = "xdg-pictures:Screenshots/{year}/{month}/{day}";
      rollingPin.enable = true;
    };
  };
}
```

The module installs the client, daemon, editor, and settings executables, writes the read-only base configuration to `$XDG_CONFIG_HOME/ing.ovenl.cookie_cutter/config.nix.toml`, and creates a hardened `ing.ovenl.cookie_cutter.service` under `systemd --user`. It starts with `graphical-session.target` when `autostart = true`.

Optional compositor rules are managed through Home Manager:

```nix
# Hyprland with Lua configuration (Home Manager with configType support):
wayland.windowManager.hyprland = {
  enable = true;
  configType = "lua";
};
services.cookie-cutter.hyprland.enable = true;

# Or MangoWC, after importing its Home Manager module:
# imports = [ inputs.mango.hmModules.mango ];
# wayland.windowManager.mango.enable = true;
# services.cookie-cutter.mango.enable = true;
```

Both switches default to `false` and require Cookie Cutter and the corresponding
compositor module to be enabled. They append exact layer rules for the normal
and diagnostic editors, preserving existing compositor configuration. Hyprland
disables layer animations; MangoWC also disables blur and shadows on these
layers. Configure shortcuts and session environment imports separately.
With the NixOS module, add the [Hyprland](#hyprland-binding)
or [MangoWC](#mangowc-layer-rules) rules manually.

For a local checkout, pin an existing full Git commit hash to keep the source reproducible:

```nix
cookie-cutter.url = "git+file:///absolute/path/to/cookie-cutter?ref=HEAD&rev=<full-commit-hash>";
```

### NixOS module

For the extended example below, use the [release input](#install-on-nixos) and pass `specialArgs = { inherit inputs; };` to `nixosSystem`.

The NixOS module installs Cookie Cutter and a global per-user service definition. The daemon still runs separately in each graphical user's session; it never runs as root.

```nix
{
  inputs,
  ...
}:

{
  imports = [
    inputs.cookie-cutter.nixosModules.default
  ];

  services.cookie-cutter = {
    enable = true;
    autostart = true;

    settings = {
      capture.preferredBackend = "auto";
      limits.maximumImageMemoryMiB = 1024;
    };
  };
}
```

This writes the lower-precedence system configuration to `/etc/xdg/ing.ovenl.cookie_cutter/config.nix.toml`. A user can override individual values in the matching writable `config.toml`; the Home Manager base and its writable overlay take precedence over the system pair.

### Install only the package

To install a specific release without enabling the service, replace `TAG`
with the release tag in both commands. Omit `/TAG` to use the default branch.

```console
nix profile add github:ovenling/cookie-cutter/TAG#cookie-cutter
```

The package exposes `cookie-cutter` and `cookie-cutter-settings` in PATH. The
service daemon and editor live in `libexec/cookie-cutter/` inside the package.
If you are not using a module, start the daemon from your graphical session with:

```console
nix run github:ovenling/cookie-cutter/TAG#cookie-cutterd
```

For a declarative install, set the flake input URL to
`github:ovenling/cookie-cutter/TAG` and add
`inputs.cookie-cutter.packages.${pkgs.stdenv.hostPlatform.system}.cookie-cutter`
to `environment.systemPackages` or `home.packages`. Commit your configuration's
`flake.lock` to record the exact revision and dependencies. See [Cachix setup](#enable-cachix-on-nixos). Overriding `nixpkgs` can require a local build.

### Build from source

The standalone development environment uses `devenv` (CLI 2.4 or newer):

```console
devenv shell
cargo build --release --workspace --locked
```

Without Nix, install a Rust toolchain plus the development files for `pkg-config`, Wayland, libxkbcommon, EGL/OpenGL ES, Cairo, Pango, and GdkPixbuf. Then build:

```console
cargo build --release --workspace --locked
```

The required runtime binaries are:

```text
target/release/cookie-cutter
target/release/cookie-cutterd
target/release/cookie-cutter-editor
target/release/cookie-cutter-settings
target/release/libcookie_cutter_gui.so
```

The Linux editor and Settings run as separate processes and load the same
private `libcookie_cutter_gui.so`. Build the whole package and keep all three
files together for local use. Native packages install the library beside the
editor under `libexec/cookie-cutter/`. The CLI and daemon do not load it.

`cookie-cutter-editor` stays beside `cookie-cutterd`; the daemon resolves the
editor relative to its own executable. Cargo places both in `target/release/`;
the Nix package installs both under `libexec/cookie-cutter/`. Neither helper is
added to PATH. Use the service or `nix run .#cookie-cutterd` to start the packaged
daemon manually. `cookie-cutter-settings` remains a direct command and desktop
application.

## Starting Cookie Cutter

Check the user service, its log, and Cookie Cutter’s status.

```console
systemctl --user status ing.ovenl.cookie_cutter.service
journalctl --user -u ing.ovenl.cookie_cutter.service
cookie-cutter status --verbose
```

Start or restart it manually:

```console
systemctl --user restart ing.ovenl.cookie_cutter.service
```

If the unit is skipped, import the environment from the current desktop.
On X11 use `systemctl --user import-environment DISPLAY XDG_RUNTIME_DIR`
and import `XAUTHORITY` as well if set. On Wayland use

```console
systemctl --user import-environment WAYLAND_DISPLAY XDG_RUNTIME_DIR
```

Then restart the service. The client does not start the daemon implicitly.

## Compositor setup

### Hyprland binding

For Hyprland versions using Lua configuration, add this to
`~/.config/hypr/hyprland.lua` or to a Lua file required by it:

```lua
hl.bind("Print", hl.dsp.exec_cmd("cookie-cutter capture"))
```

This follows Hyprland's current
[Lua bind API](https://wiki.hypr.land/configuring/core/binds/). Cookie Cutter's Home
Manager module deliberately leaves compositor shortcuts to your Hyprland Lua
configuration.

Use `capture --wait` when a script needs to remain attached until the user copies, saves, pins, or cancels:

```lua
hl.bind("CTRL + Print", hl.dsp.exec_cmd("cookie-cutter capture --wait"))
```

Disable compositor animations for egui capture windows so the editor appears
and closes without a transition:

```lua
hl.layer_rule {
  name = "cookie-cutter-instant-capture",
  match = { namespace = "^cookie-cutter-egui-canvas$" },
  no_anim = true,
}
hl.layer_rule {
  name = "cookie-cutter-instant-diagnostic",
  match = { namespace = "^cookie-cutter-editor$" },
  no_anim = true,
}
```

These [layer rules](https://wiki.hypr.land/configuring/core/rules/layer-rules/)
cover the normal editor and diagnostic presenter. Home Manager can append
both rules with `services.cookie-cutter.hyprland.enable = true`.

### MangoWC layer rules

On MangoWC 0.16.2, add these rules to the compositor configuration or use
`services.cookie-cutter.mango.enable = true` in Home Manager. They disable
animation, blur and shadows only on Cookie Cutter's two layers.

```ini
layerrule=noanim:1,noblur:1,noshadow:1,layer_name:^cookie-cutter-egui-canvas$
layerrule=noanim:1,noblur:1,noshadow:1,layer_name:^cookie-cutter-editor$
```

### Automatic window and section selection

The Region tool uses visible window rectangles from the desktop to suggest
windows and find sections in the frozen image. If the output layout changes
or the compositor cannot identify a target, you can still drag a region or
select a monitor. When using systemd, import `XDG_CURRENT_DESKTOP` and the
variable for your compositor into the user manager before starting the daemon.

| Desktop | Setup and limits |
| --- | --- |
| Windows 11 | Cookie Cutter reads visible window bounds from Windows and analyzes each monitor’s frozen pixels in the background. No setup is required. |
| Hyprland | The daemon uses `HYPRLAND_INSTANCE_SIGNATURE` for instance IPC. |
| Sway | Set `SWAYSOCK` for `GET_TREE` access to visible tiled and floating windows. |
| Niri | Set `NIRI_SOCKET`. Older versions report viewport positions only for floating windows. |
| MangoWC | Set `MANGO_INSTANCE_SIGNATURE` for client and monitor information. |
| Wayfire | Enable the `ipc` and `ipc-rules` plugins and set `WAYFIRE_SOCKET`. |
| GNOME Shell 50 | Enable the [Window Targets extension](#gnome-shell-50). |
| KDE Plasma | Allow access to [KWin's window management protocol](#kde-plasma), version 20 or newer. |
| LabWC | Use manual regions or monitor selection. |

Niri, MangoWC and Wayfire skip ambiguous overlapping windows.

#### GNOME Shell 50

The optional extension shares visible window rectangles and stacking order
on the session bus. It skips the lock screen and overview. Ordinary portal
capture works without it.

The DEB, RPM and Nix packages include the extension. If GNOME Shell already
lists it, skip to the enable command below.

To install it for the current user from a source checkout, run

```console
gnome-extensions pack --force gnome/extension
gnome-extensions install ing.ovenl.cookie_cutter.shell-extension.zip
```


After installing, sign out and back in if needed, then enable the extension.

```console
gnome-extensions enable ing.ovenl.cookie_cutter
```

#### KDE Plasma

If KWin restricts `org_kde_plasma_window_management`, create
`~/.local/share/applications/ing.ovenl.cookie_cutter.kwin_window_targets.desktop`
with the canonical path of the running daemon in `Exec`. For a DEB or RPM,
use `/usr/libexec/cookie-cutter/cookie-cutterd`. Update the entry
whenever that path changes.

```ini
[Desktop Entry]
Type=Application
Name=Cookie Cutter Window Targets
Exec="/absolute/path/to/cookie-cutterd"
NoDisplay=true
OnlyShowIn=KDE;
X-KDE-Wayland-Interfaces=org_kde_plasma_window_management
```

Run `kbuildsycoca6` to refresh Plasma's application cache. The permission
grants access to the KWin interface. Cookie Cutter reads geometry, visibility
and stacking order during capture and ignores window titles and controls.

## Using the editor

On screenshot capture, Cookie Cutter opens the egui editor once every captured frame and
the initial scene are ready. egui is the first visible screenshot UI; there is no
separate freeze-frame view before it. The desktop continues updating while
capture and editor preparation finish.

Run:

```console
cookie-cutter capture
```

Cookie Cutter captures every active monitor before it maps the editor. By default, every screen is undimmed and Copy, Save, Pin, and Enter include all screens. Creating a region limits those actions to the explicit region union and dims the rest of the desktop. Deleting every region restores the whole-desktop default. Set `capture.selectAllScreensByDefault = false` in Nix (`capture.select_all_screens_by_default` in TOML) to start dimmed and require an explicit region before Copy, Save, Pin, or Enter. Deleting the last region then returns to that empty state. Imported images remain ready to export. Effects and annotations do not change which areas are included. Each monitor has its own toolbar, initially centered horizontally 12 logical pixels from the top. Drag the dotted handle to move it, or hold Alt and drag with the left mouse button anywhere on the toolbar. You can also drag anywhere on the toolbar with the right mouse button. Controls wrap on narrow outputs.

Copy, Save, and Pin use the same content rendering as the egui preview, including effects, shapes, numbered steps, and text. The committed scene is rendered at export resolution, so fitting a large image into the editor does not reduce its final detail. Toolbars, selection handles, live gesture guides, and dimming are excluded. Gaps between screens or selected areas stay transparent.

The toolbar's **Output padding** control defaults to 0 px and offers 4, 8, 16, 32, 48, 64, or 128 px. With the Region tool selected, scrolling up over the canvas increases padding to the next preset and scrolling down decreases it; the value stops at 0 and 128 px. Each capture region expands independently before the export union is formed; separate regions retain transparent gaps between their padded areas. The setting applies to the Copy, Save, Save As, and Pin buttons and their keyboard shortcuts. It changes the exported image while preserving the editable capture regions.

The editor shows both boundaries together: the original regions keep their black/white outlines and selected resize handles, while a static cyan dashed outline marks the padded output. A subtle cyan tint identifies only the added pixels. Overlapping padding merges without doubled tint or internal borders, and the preview clips to captured screens. The selected region has a dimension badge; the bottom legend distinguishes Region from Padding included in output. Padding size appears only in the toolbar. These guides are non-interactive and never enter the exported image.

To edit an existing image instead, either pipe its encoded bytes into Cookie Cutter or provide a path:

```console
grim | cookie-cutter
cookie-cutter --file "/path/to/image.png"
```

For an image that needs no editing, use Rolling Pin directly:

```console
rolling-pin "/path/to/image.png"
cat "/path/to/image.png" | rolling-pin
```

The no-argument form reads one encoded image from standard input. It reports a usage error instead of waiting when standard input is a terminal. Piped bytes are staged in a private `0600` file below `$XDG_RUNTIME_DIR/ing.ovenl.cookie_cutter`, bounded to 1 GiB, and removed after the daemon has opened the editor or the request fails. `--file` requires an existing regular file. Decoding is provided by the installed GdkPixbuf loaders and remains subject to Cookie Cutter's configured image dimension, pixel-count, and memory limits.

An imported image is kept at native resolution and centered on one monitor's canvas. Images smaller than that canvas are shown at 100% without upscaling; oversized images are reduced to fit without aspect-ratio distortion. Before any explicit region exists, the complete image is undimmed and acts as one implicit region for Copy, Save, Pin, and Enter. Once the first explicit region is created, only the explicit region union is undimmed and exported, with transparent pixels between disconnected regions. Deleting every explicit region restores the implicit whole-image region.

Save on an imported image opens the system PNG Save As dialog. The imported source path is never used as an implicit destination. Publication is still collision-safe: if the chosen filename already exists, Cookie Cutter preserves it and writes a suffixed filename.

### Toolbar actions

Choose **Settings → Editor → Toolbar layout**. **Spacious** is the default and keeps the labeled tools above the controls. **Compact** puts icons, the profile, output padding, history and export actions on one row where space allows. Hover over an icon for its name and shortcut. Open **Default** or the active profile name to edit the current tool or selection and switch profiles. Use the pixel dropdown to change output padding.

Both layouts offer these actions:

All toolbar and QR action icons use the official Lucide set, embedded in its pinned icon font. No runtime icon downloads or installed icon fonts are needed; the upstream license and pinned mappings live in `crates/cookie-cutter-editor/assets/lucide/`.

| Action | Behavior |
|---|---|
| Copy | Render, copy the PNG, and close the editor |
| Save | Render, save the PNG, and close; imported images open Save As first |
| Pin (Rolling Pin enabled) | Render, send the PNG to Rolling Pin, and close after its first frame |
| Save ▾ → Save as... | Choose a PNG destination using the system dialog, then save and close |
| Close | Cancel the capture and close the editor |

In Spacious mode, the lower part shows the active profile, tool or selected-object parameters, Undo/Redo, and Arrange when objects are selected. Grouped tool buttons show the selected tool's icon and label. The controls wrap as needed; active text editing adds a multiline field below them.

### Optional tools

All tools are available by default. Hide individual tools and disable their shortcuts with the editor configuration:

```toml
[editor]
disabled_tools = ["qr", "pencil", "star", "smart-censor"]
```

The Nix equivalent is `settings.editor.disabledTools = [ "qr" "pencil" "star" "smart-censor" ];`. This follows the same managed `config.nix.toml` and writable `config.toml` layering as other settings. Region and Select are always available and cannot be disabled. Shape variants can be disabled separately: `rectangle`, `star`, `heart`, `polygon` (N-gon), `triangle`, `diamond`, `hexagon`, and `ellipse`.

Categories with no enabled tools disappear. A category with exactly one enabled tool becomes a direct tool button. If a disabled tool is configured as the initial tool, or a profile changes the current shape to a disabled shape, the editor falls back to Region.

### QR codes

Choose **QR** beside Select, or press **Q**, then drag a rectangle around the codes you want to read. Scanning starts only after releasing a nonempty QR selection. Activating QR, changing screenshot regions, or switching profiles does not scan automatically. QR selections do not change screenshot regions; draw a new QR selection to scan another area.

Set `editor.default_tool = "qr"` (`editor.defaultTool = "qr"` in Nix) to start in QR mode. A disabled default tool falls back to Region. The QR tool's color control sets scanner outlines and selected code markers; its TOML option is `tools.qr.color` (`tools.qr.color` in Nix), defaulting to `"#34d8ea"`. An optional alpha channel controls their opacity. QR always uses this default appearance. Numbered annotation profiles do not affect QR, and profile shortcuts are inactive while QR is selected.

Detected codes have numbered corner brackets. Click a code, use the result panel's Previous/Next controls, or press Left/Right to select a result. **Copy link** or **Copy text** copies the decoded text and keeps the editor open. The button shows **Copied** for three seconds, then restores its original label. A single result places its type and value at the top without a code count. HTTP/HTTPS values appear as clickable underlined links and also offer **Open link**, which uses the desktop OpenURI portal; a successful launch closes the editor so the browser can receive input. Cancel or failure restores the capture. Nothing opens automatically. Escape leaves QR mode; a second Escape closes the editor.

Scanning uses the original captured or imported image pixels, before annotations. QR guides and results never enter Copy, Save, Save As, or Pin output. Scans run off the UI thread with the configured image memory budget. UTF-8, Latin-1, Shift-JIS/Kanji, and common ECI text encodings are supported; unsupported encodings, invalid text, and binary payloads show a result explanation instead of copying replacement characters. The feature scans captured images, without camera access.

### Regions

Region is the default tool.

- Hover a window with Region to outline a panel suggested from the captured pixels when window geometry is available,
  or the whole window when no usable section is available. Click to select the outlined bounds.
  Hovering the gap between tags or buttons selects their row.
  Hold Shift to preview the last selected region extended to enclose the hovered target, including
  the space between them. Shift+click extends that region as one undoable edit. With no region
  selected, clicking selects the hovered target normally.
  Hold Alt to target the whole window instead of a section.
  By default, the solid amber border with a dark outline appears immediately, then moves between hover targets over 220 ms. Its color, transition duration, and easing function are configurable.
  The hover border is hidden while the cursor is inside any existing region, or when its bounds exactly match one.
  Animated dashed borders identify existing selected regions.
- Hover desktop space to outline that monitor; click to select the whole screen.
- Drag outside the selected region to create another region.
- Newly placed regions stay selected and can be moved or resized with Region still active.
- Use Select to pick an unselected region.
- Drag a selected region interior to move the selected region group.
- Drag one of its eight handles to resize it. A handle can cross the opposite edge and continues as the corresponding opposite handle.
- With Select, Shift-click adds another region to the selection.
- Ctrl-click toggles a region in or out of the selection.
- Delete removes selected regions.
- A click with up to four logical pixels of movement selects the outlined section, window, or screen; a real drag smaller than `editor.minimum_region_size` is discarded.

Regions may overlap, cross monitor boundaries, or be disconnected. Export uses their geometric union. The final image is the tight bounding rectangle around that union, with transparent pixels in the gaps.

Whole-window selection uses a best-effort snapshot of visible window geometry.
Hyprland and Sway can provide stacked window targets. Niri, MangoWC and Wayfire
can provide unambiguous targets where their IPC reports geometry. GNOME and KDE
Plasma use [optional compositor integrations](#automatic-window-and-section-selection).
Section selection uses an experimental local visual detector;
AT-SPI detection is temporarily disabled, with its implementation retained for comparison.
No application accessibility flags or screen-reader settings are needed for this detector.

The detector combines contrast edges, whitespace separators, and foreground content
bounds. It proposes sidebars, headers, toolbars, status bars, list sections, grid rows
and columns, as well as individual content. Whitespace grouping can separate panes
that share the same background color, without requiring a visible border. It groups
image-like areas, text-like marks into text blocks, and nearby images and text into combined
cards. This supports suggestions such as a video frame, a recommendation thumbnail,
its title, and the thumbnail with its title. Small avatars are kept separate from
text glyphs and attached to their own caption, without joining the neighboring
column. Indented titles can still form a complete card with their thumbnail.
Flat cards are checked using their own background color so text inside them can also
be found.

Hover selects the smallest proposed rectangle under the pointer. The gap between an
image and its text targets the combined card, including a detected caption avatar.
Blank margins around smaller groups can target the containing pane. Existing image,
text, and card bounds protect their internal gaps from layout splitting.
Hold Alt for the whole window.
These are approximate crop suggestions, not application-reported elements. Pixels
alone cannot distinguish a video from a still image, and text is grouped without
reading its words. Low contrast, touching content, unusual spacing, gradients, and
busy backgrounds can produce missing or incorrect proposals.

On Linux, window discovery has a 75 ms timeout on Hyprland and a 250 ms timeout for the
other providers. Portal captures query window geometry after screenshot consent.
Pixel analysis starts when captured pixels reach the worker and runs in the
background for up to `limits.easy_section_selection_timeout_ms` (1,000 ms by
default). The editor never waits for it.
Whole-window targets are available first, and panel targets appear as analysis progresses.
Updates preserve existing regions, annotations, and active gestures. The worker shares
the immutable capture and uses sampling and analysis buffers charged
to the image memory budget, without making another full-resolution screenshot copy.
Analysis has bounded sampling, work, and proposal counts. When its time or memory
budget is exhausted, available section proposals and whole-window targets remain
usable. See the [visual detector](./crates/cookie-cutter-daemon/src/window_targets/visual/mod.rs)
for the implementation limits.
There is no OCR, model download, network request, or application-content query.

Analysis uses the frozen pixels and accounts for output scaling and rotation. A
window crop that overlaps a window in front is skipped, keeping whole-window selection
as its fallback. Hovering makes no compositor requests and runs no image analysis.
Results belong only to the current capture; imported images have no window or panel
discovery. If window lookup is unavailable or slow, clicking outside the selected
region still selects the monitor. Dragging outside the selection creates a custom
region; dragging the selected region or its handles edits it.
The outline is editor feedback and never appears in copied, saved, or pinned images.

Window bounds crop the frozen desktop, including anything overlapping the window;
they do not recover obscured content. Hyprland reports the main window's target bounds,
so compositor borders, shadows, popups, and windows in mid-animation may not match those
bounds exactly. Other providers also report approximate bounds during compositor
animations, and unavailable or ambiguous geometry falls back to manual selection.

With the default capture settings, Enter exports all screens until an explicit region exists. With automatic screen selection disabled, create a region first. Imported images start with their whole-image region. Once explicit regions exist, only their union is exported. The Region tool's scroll wheel steps through the output-padding presets.

### Pointer and object selection

Use Select to select, move, or resize regions and annotations:

- Click an object to select it.
- Ctrl-click toggles an object in a multi-selection.
- Shift-click adds an object without removing the existing selection.
- Drag empty canvas to draw an object-selection marquee.
- Every object partially intersecting the marquee is preview-selected.
- On release, the marquee disappears and one group box surrounds the selection.
- Drag the group to move it.
- Drag group handles to scale it. Crossing either axis switches to the matching opposite side or corner handle and mirrors the selected objects across that axis.
- Move slightly outside a selection corner to see the curved rotation cursor, then drag to rotate the selected annotations around their center. Hold Shift to snap to 45° increments.
- Right-drag anywhere inside the selected group to resize it from the nearest side or corner handle. The handle keeps its original offset from the pointer, so the group grows or shrinks by exactly the distance dragged instead of jumping to the press position.
- Delete removes the selected objects.
- Alt-click cycles through overlapping objects.
- Alt-drag a resize handle to resize from the center.
- Arrow objects expose only start and end handles.

Only Select picks unselected objects on the canvas. Drawing tools automatically select each new mark so you can move it, resize it, rotate it, adjust its handles, or edit its parameters without changing tools. Double-click selected text to edit it again. Drawing elsewhere creates another mark, including over unselected content. Those parameter edits also become the active profile's tool defaults for the rest of the session, including when drawing on another monitor. They do not rewrite your configuration file.

Annotations remain visible across the complete frozen desktop while editing, including outside capture regions. Final export clips them to the selected-region union.

### Drawing and effect tools

| Tool | Interaction |
|---|---|
| Pencil | Drag to create a bounded freehand line; hold Shift for a straight line snapped to 45° increments |
| Brush | Drag to paint a soft freehand stroke; hold Shift for a straight line snapped to 45° increments |
| Rectangle / Star / Heart / N-gon / Triangle / Diamond / Hexagon | Choose a variant from Shapes and drag to create; a click without movement creates nothing |
| Ellipse | Drag to create; a click without movement creates nothing |
| Arrow | Press at the tail and drag toward the head; hold Shift to snap the direction to 45° increments |
| Step | Click to place a circular numbered marker; drag its visible center handle to add a tapered pointer |
| Text | Click for auto width or drag to establish a fixed wrap width |
| Highlight | Drag a rounded clear area and dim the rest of the capture |
| Blur Highlight | Drag a rounded clear area and blur the rest of the capture |
| Blur | Drag an area for ordinary source-derived blur |
| Smart censor | Drag an area to cover it with an automatically estimated background color; a click without movement creates nothing |
| Pixelate | Drag an area for nearest-neighbor pixelation |
| Strong blur | Drag an area for a stronger blur with no toolbar parameters |
| Strong pixelate | Drag an area for stronger pixelation with no toolbar parameters |
| Eraser | Drag to erase annotation pixels non-destructively |


Highlight dims the rest at 60% opacity; Blur Highlight blurs it with a radius of 12 logical pixels. Both start with 16-pixel rounded corners. Clear areas from Highlight and Blur Highlight combine as one union, so adding a new area keeps earlier areas clear. Their clear areas remain ordinary editable annotations.

Shapes support independent stroke and fill colors and opacity controls. Resizing redraws the geometry rather than stretching its border widths.

A selected Step always shows one additional round start handle. It begins at the center of the numbered circle; the tapered pointer stays hidden until you drag the handle. A click without dragging leaves the plain numbered circle unchanged. After dragging, the handle follows the pointer tip. Drag it again to change where the step points. The circle keeps its existing move and resize controls, and undo/redo restores pointer edits. Undoing the first drag returns the visible handle to the center. Only the numbered shape and pointer are exported; editor handles are not included.

Smart censor is an ordinary convenience annotation, not secure redaction. It deterministically chooses the dominant color from the two-pixel edge immediately outside the dragged rectangle, falling back to the rectangle itself only when no surrounding pixels exist. Staying at the edge prevents both the censored foreground and nearby labels or controls from overpowering the local background. It fills the rectangle without a border and exposes no settings. Strong blur and Strong pixelate are also visual effects, not cryptographic redaction. They remain derived from the source image and may preserve recoverable information. Use a completely opaque filled shape or exclude the sensitive area from all capture regions when concealment matters.

### Text

Selecting Text and clicking or dragging the canvas creates a text object and opens an egui text editor on the monitor containing that object.

- A click creates an auto-width text box.
- A drag creates a fixed wrap width without stretching the glyphs.
- Enter inserts a newline.
- Ctrl+Enter commits the text and performs Copy.
- Click elsewhere to commit the text without finalizing the screenshot.
- With Select, double-click text to edit it again; the Text tool can reopen its currently selected text object.
- Click within active canvas text to position the toolbar text field's caret using shaped hit testing.
- Use the toolbar field for selection, copy/paste, Home/End, and word navigation.

One selected, axis-aligned text object can be reflowed with its east or west handle. Corner handles resize it proportionally.

### Keyboard shortcuts

These are the built-in bindings. Use **Settings → Shortcuts** to replace them, add alternatives, clear an action, or restore defaults. Conflicting assignments can be moved to the action you are editing. Standard text-field editing and mouse gestures keep their normal behavior.

| Shortcut | Behavior |
|---|---|
| Escape | Cancel the capture when no dialog or popup is handling the key |
| Enter | Copy and close, except while the multiline text editor owns Enter |
| Ctrl+Enter | Copy and close while editing text |
| Ctrl+S | Save and close (opens Save As for imported images) |
| Ctrl+Shift+S | Open the system Save As dialog |
| Ctrl+P | Pin and close when Rolling Pin integration is enabled |
| Ctrl+C | Copy the selected editor objects |
| Ctrl+V | Paste copied editor objects, offset from the originals |
| Ctrl+X | Cut the selected editor objects |
| Ctrl+D | Duplicate the selected editor objects |
| Ctrl+A | Select every editor object, excluding capture regions |
| Ctrl+I | Invert the editor-object selection, excluding capture regions |
| Delete or Backspace | Delete the current region/object selection when not editing text |
| Arrow keys | Move the selection by 1 logical pixel |
| Shift+Arrow keys | Move the selection by 10 logical pixels |
| Ctrl+Arrow keys | Move the selection by 100 logical pixels |
| Ctrl+Z | Undo |
| Ctrl+Shift+Z | Redo |
| Ctrl+Y | Redo |
| 1–9 / numpad 1–9 | Switch tool profile when no text field is focused |
| 0 / numpad 0 / backtick | Return to the default profile |

Tool shortcuts work while no text field is focused:

| Tool | Shortcut | Tool | Shortcut |
|---|---|---|---|
| Region | R | Select | V |
| QR scanner | Q | | |
| Pencil | P | Brush | B |
| Rectangle | U | Ellipse | O |
| Arrow | A | Step | S |
| Text | T | Eraser | E |
| Highlight | I | Blur Highlight | K |
| Blur | L | Pixelate | X |
| Censor | C | Strong blur | H |
| Strong pixelate | J | | |
| Star | Shift+S | Heart | Shift+H |
| N-gon | N | Triangle | Shift+T |
| Diamond | D | Hexagon | G |

Tap the Select shortcut (**V** by default) to select Select. Hold it for at least 250 ms to use Select temporarily;
releasing it restores the previous tool and keeps the selection. Printable shortcut keys remain ordinary text input while
editing text or searching fonts, and Ctrl+V keeps its clipboard behavior.

Shapes includes Star, Heart, N-gon, Triangle, Diamond, and Hexagon. Star and N-gon
have a Sides control from 3 to 32; their settings and geometry remain editable
while selected. U always selects Rectangle, regardless of the last shape used.
S, H, and T still select Step, Strong blur, and Text without Shift.

Arrows have separate beginning and ending stroke widths, forming a tapered shaft.
Each end can use None, Normal, Open, Circle, Diamond, or Bar. Defaults are no head
at the beginning and a normal head at the end. The Start and End rows each expose stroke width, a color picker with opacity, head shape, and head size. Colors and opacity blend along the arrow. Ends with no head have round caps sized to that end's stroke width.

Color pickers for Pencil, Brush, shapes, Text, and Arrow edit color and opacity together. Step also includes opacity in its fill and text color pickers.

Text uses one alignment popover with a 3×3 grid of Left, Center, and Right combined
with Top, Middle, and Bottom. Each cell previews the position; choosing it updates
both axes. The button shows the current combined alignment. Dragging a
text box retains its height; the box grows if needed to fit additional text.

Grouped menus show the
active tool's icon and name, and return to their category label when you select
a tool outside that group. Dropdown tiles reserve room for both their caption and chevron. The lower row contains
spaced parameter controls, Undo/Redo, and Arrange for selected objects.
Arrange offers Bring to front, Raise, Lower, and Bring to back, in that order.

Hardness and dimming are shown as percentages; color opacity is edited in the
color picker. Over the canvas, wheel notches keep the parameter shortcuts below,
including opacity, and adjust values by one unit (one percentage point for
percentages). Combinations of these modifiers and missing controls do nothing.

| Tool | Wheel | Shift+wheel | Alt+wheel | Ctrl+wheel |
|---|---|---|---|---|
| Pencil | Size | Opacity | — | — |
| Brush | Size | Hardness | Opacity | — |
| Rectangle | Stroke | Corners | Stroke opacity | Fill opacity |
| Star / N-gon | Stroke | Sides | Stroke opacity | Fill opacity |
| Ellipse / Heart / Triangle / Diamond / Hexagon | Stroke | Stroke opacity | Fill opacity | — |
| Arrow | Start stroke | Start opacity | Start head size | End stroke |
| Step | Size | — | — | — |
| Text | Size | Opacity | — | — |
| Highlight | Dim | Corners | — | — |
| Blur Highlight | Radius | Corners | — | — |
| Blur | Radius | — | — | — |
| Pixelate | Block | — | — | — |
| Eraser | Size | Hardness | — | — |

The wheel edits the single selected object's controls and carries those settings
forward to the next mark. With no selection, it changes creation defaults. Pencil, Brush, Eraser, and Step replace the canvas
cursor with a circle matching their size; the panel and menus keep their normal
cursor. The circle is excluded from exports. Live freehand strokes use the same
rendering as committed strokes, including brush softness and erasing.

Step size, fill, and text color are directly available, including size when an
existing step is selected. Text family uses a wider searchable field of installed font families. Type to filter,
then click a result or use Up/Down and Enter to select it. Unconfirmed search text
does not change the font. Mouse Back and Forward perform Undo
and Redo. Enter copies the screenshot when no text field or dialog owns the key.

Save As is available for captures and imported images and uses the desktop's
[file chooser portal](https://flatpak.github.io/xdg-desktop-portal/docs/doc-org.freedesktop.portal.FileChooser.html).
A working file chooser portal backend is required. Canceling the dialog restores
the editor; a chooser error leaves edits available for retry. Existing files are
preserved with numbered filenames, even when a dialog offers replacement.

The editor-object clipboard is private to the current editing session. Copy and Cut preserve selected annotations and effects in their stable z-order; Paste and Duplicate create new object identities and select the new group. A multi-object paste is one undoable command. The final Copy, Save, and Pin paths close the editor only after the destination action is confirmed. A recoverable destination failure keeps the editor open.

## Rolling Pin integration

Turn on **Settings → Rolling Pin → Enable Rolling Pin integration** to make pinning available. While it is off, its shortcut is free for other actions.

Floating images are owned by the independent [Rolling Pin project](https://github.com/Ovenling/Rolling-Pin).
Cookie Cutter's **Pin** action and **Pin regions separately** export the exact
finished PNG through a private `0600` runtime file to `rolling-pin`, wait for its first presented frame, and then close
the editor. Rolling Pin starts its daemon automatically for an image handoff.
Install it separately and make its executable available to Cookie Cutter's service,
or configure an absolute executable path:

```toml
[rolling_pin]
enable = true
command = "rolling-pin"
```

The configured executable is invoked directly, without shell expansion. Cookie Cutter removes its staged PNG after the handoff completes or fails; a process crash may leave it until the runtime directory is cleared.
A missing executable or failed transfer leaves the editor open with an error so
Copy, Save, or another Pin attempt remains available. Disabling integration hides
Pin controls and disables their shortcuts. Output selection follows the edited
image. Screenshot pins receive `--x` and `--y` from the exported region union’s
global logical top-left, including output padding. Separate-region pins use each
group’s own position. Imported-image exports stay centered on their selected
output because their document coordinates are source pixels. Rolling Pin controls
fitted size, opacity and limits; Cookie Cutter does not pass `--width` or `--height`.

When the integration is enabled, Cookie Cutter acquires a scoped capture hold from a running
Rolling Pin daemon and waits for confirmed hiding. The connection is released
after screenshot acquisition on success, cancellation, error or process exit.
Rolling Pin composes holds with its manual hide state and lock/suspend state.
An absent daemon is never started merely to capture. If a running daemon does not
confirm the hold, capture fails. Set `capture.include_rolling_pin = true` to include pins instead.
Imported-image editing does not acquire a capture hold.

Use Rolling Pin directly for floating-image controls:

```console
rolling-pin image.png
rolling-pin pins interactive
rolling-pin status
```

Pin settings, menus, dragging, saving and lifecycle are documented by Rolling Pin.
The Nix option for including pins in a screenshot is `capture.includeRollingPin`.
Cookie Cutter uses control protocol version 2. Run the client, daemon and editor
from the same build.

## Command-line interface

The native Linux CLI requires a running daemon for captures, imports and daemon-control commands. Help, version output, and offline configuration validation do not.

| Command | Description |
|---|---|
| `grim \| cookie-cutter` | Open encoded image bytes read from standard input in the editor |
| `cookie-cutter --file PATH` | Open an existing regular image file in the editor |
| `cookie-cutter capture` | Start an interactive capture and return after the editor maps |
| `cookie-cutter capture --wait` | Start a capture and wait for Copy, Save, Pin, Cancel, or failure |
| `cookie-cutter cancel` | Cancel the active capture; succeeds harmlessly if none is active |
| `cookie-cutter status` | Show daemon state, selected backend, clipboard service health |
| `cookie-cutter status --verbose` | Also show protocol capabilities, diagnostics, and image-memory accounting |
| `cookie-cutter status --json` | Emit machine-readable status |
| `cookie-cutter reload` | Atomically reload configuration |
| `cookie-cutter config check --file PATH` | Validate a TOML file without contacting the daemon |
| `cookie-cutter config check --file PATH --print` | Validate and print fully defaulted canonical TOML |
| `cookie-cutter --version` | Show the version |

On Linux, `capture`, file import, and stdin import accept one-off notification overrides:

```console
cookie-cutter capture --notifications
cookie-cutter capture --notifications --no-save-notifications
cookie-cutter capture --notifications --copy-notification-title "Copied" --copy-notification-body ""
grim | cookie-cutter --notifications --notification-timeout-ms 8000
cookie-cutter --file image.png --notifications --save-notification-timeout-ms 0
```

Global flags are `--notifications`, `--no-notifications`, and `--notification-timeout-ms MILLISECONDS`. Copy has `--copy-notifications`, `--no-copy-notifications`, `--copy-notification-title FORMAT`, `--copy-notification-body FORMAT`, and `--copy-notification-timeout-ms MILLISECONDS`; replace `copy` with `save` for the equivalent Save overrides. From the defaults, `--notifications` enables both Copy and Save notifications. These flags affect only the capture or imported-image editing session started by that command and do not rewrite configuration.

The control socket is:

```text
$XDG_RUNTIME_DIR/ing.ovenl.cookie_cutter/control.sock
```

It accepts only the owning user's UID. Image data is never sent through this socket.

## Configuration

Windows reads a single user file at `%APPDATA%\ing.ovenl.cookie_cutter\config.toml`. The Linux configuration layers are listed below.

### Settings window

Launch **Cookie Cutter Settings** from your application menu or run:

```console
cookie-cutter-settings
# From this checkout:
nix run .#cookie-cutter-settings
```

The standalone window covers Capture, Editor, Shortcuts, Tools, Save, Notifications,
Rolling Pin integration, Limits, and Pantry. The Shortcuts tab configures every in-editor command, including
tool selection, exports, editing, movement, profiles, and QR controls. The Tools
profile selector switches between Default and presets 1–9, used by the editor's
number shortcuts. A smooth annotation preview,
combined color/opacity picker, and nine-position text alignment picker show the
selected style. Previews update without blocking the window. Undo/Redo applies
across settings and profiles (Ctrl+Z, Ctrl+Shift+Z or Ctrl+Y). The Limits page includes
the section-analysis time budget, maximum windows inspected, and maximum section
suggestions; these budgets are enforced by the capture worker. Nix package and
systemd service options remain installation choices.

Tools lists all optional tools, including those hidden from the editor toolbar.
Each entry has a **Show in toolbar** toggle and controls relevant to that tool.
QR's scan outlines and code markers have configurable color and opacity. The
Editor page also offers QR as the default tool. QR has no profile selector;
its appearance is shared across all annotation profiles. Tool visibility is
configured with **Show in toolbar** on each tool's page.

Tool controls are grouped by purpose, with paired columns beside the live
preview on wide windows. Smaller windows stack the groups and place the preview
in the scrollable content. Tools with only a few options keep a compact form.

**Apply** validates the complete configuration, saves only edited fields to
`$XDG_CONFIG_HOME/ing.ovenl.cookie_cutter/config.toml`, and requests a daemon reload.
Invalid values open an error dialog and keep the draft available for correction.
Existing comments and unedited values are retained. The writable user file takes
priority over Nix configuration. If the daemon is stopped, the saved values are
used on its next start; if a running daemon rejects a reload, the window reports
that the file was saved but the changes were not applied. **Discard** loads the
latest settings from disk. Closing with unsaved changes offers Apply, Discard,
and Cancel. Detected file changes and save failures retain the draft. Settings windows
coordinate saves with a file lock; external editors that do not use this lock
can still race with the final file replacement.

The flake installs the settings desktop entry; screenshot capture remains
available through the CLI and compositor shortcuts.

### Configuration files and precedence

Cookie Cutter starts with compiled defaults, then merges each discovered pair in order:

1. `ing.ovenl.cookie_cutter/config.nix.toml`, then `ing.ovenl.cookie_cutter/config.toml`, from each directory in `$XDG_CONFIG_DIRS`;
2. `$XDG_CONFIG_HOME/ing.ovenl.cookie_cutter/config.nix.toml`, then `$XDG_CONFIG_HOME/ing.ovenl.cookie_cutter/config.toml`.

The `.nix.toml` files are immutable Nix-generated bases. The matching `.toml` files are ordinary writable overlays. A key only overrides a lower layer when it is present, so a small user file can change one setting without copying the managed configuration.

The user file has the highest priority. Earlier XDG system directories have higher priority than later ones, following XDG search order.

Every present layer:

- must contain `schema_version = 1`;
- may contain only the values it overrides;
- must be valid UTF-8 TOML;
- must be at most 1 MiB;
- rejects unknown keys, invalid enum spellings, and invalid values.

Reload changes atomically:

```console
cookie-cutter reload
```

If validation or the shared image-memory limit update fails, the current configuration remains active.

Validate a file before reloading:

```console
cookie-cutter config check --file ~/.config/ing.ovenl.cookie_cutter/config.toml
```

### Example TOML

```toml
schema_version = 1

[capture]
dim_amount = 0.35
include_cursor = false
capture_timeout_ms = 1500
preferred_backend = "auto"
include_rolling_pin = false
select_all_screens_by_default = true
easy_window_selection = true
easy_window_section_selection = true

[editor]
handle_size = 9.0
hit_slop = 6.0
minimum_region_size = 3.0
undo_limit = 500
step_counter_start = 1
toolbar_layout = "spacious"
default_tool = "region"
region_colors = ["#ffffff", "#000000"]
selection_colors = ["#ffffff", "#000000"]
selection_animation_speed = 24.0
target_highlight_color = "#ffbf47"
target_transition_ms = 220
target_transition_easing = "ease-out"

[save]
directory = "xdg-pictures:Screenshots/{year}/{month}/{day}"
filename = "Screenshot_{date}_{time}.png"
create_directory = true
file_mode = "0600"

[notifications]
enabled = false
timeout_ms = 3000

[notifications.copy]
enabled = true
title = "Image copied"
body = "The image was copied to the clipboard."
timeout_ms = 3000

[notifications.save]
enabled = true
title = "Image saved"
body = "The image was saved successfully."
timeout_ms = 3000

[rolling_pin]
enable = false
command = "rolling-pin"

[limits]
maximum_capture_megapixels = 128
maximum_export_megapixels = 128
maximum_image_dimension = 65535
maximum_image_memory_mib = 1024
maximum_scene_objects = 10000
maximum_text_bytes = 65536

[tools.qr]
color = "#34d8ea"

[tools.pencil]
width = 3.0
color = "#ff3b30"
opacity = 1.0
smoothing = 0.25
cap = "round"

[tools.brush]
size = 16.0
hardness = 0.75
color = "#ff3b30"
opacity = 1.0

[tools.rectangle]
shape = "rectangle"
sides = 5.0
stroke_color = "#ff3b30"
stroke_width = 3.0
stroke_opacity = 1.0
fill_color = "#ff3b30"
fill_opacity = 0.0
corner_radius = 0.0

[tools.ellipse]
stroke_color = "#ff3b30"
stroke_width = 3.0
stroke_opacity = 1.0
fill_color = "#ff3b30"
fill_opacity = 0.0

[tools.arrow]
color = "#ff3b30"
stroke_width = 4.0
opacity = 1.0
head_size = 14.0
end_stroke_width = 4.0
start_head_style = "none"
head_style = "filled"
# Optional end_color, end_opacity, and end_head_size inherit their start values.
# end_color = "#0080ff"
# end_opacity = 0.5
# end_head_size = 24.0

[tools.step]
diameter = 28.0
fill_color = "#ff3b30"
text_color = "#ffffff"

[tools.text]
vertical_alignment = "top"
font_family = "sans-serif"
font_size = 24.0
alignment = "left"
weight = "normal"
color = "#ff3b30"
opacity = 1.0

[tools.highlight]
opacity = 0.6
corner_radius = 16.0

[tools.blur_highlight]
radius = 12.0
corner_radius = 16.0

[tools.blur]
radius = 12.0

[tools.pixelate]
block_size = 12.0

[tools.strong_blur]
radius = 12.0

[tools.strong_pixelate]
block_size = 12.0

[tools.eraser]
width = 18.0
hardness = 1.0
```

Colors accept `#RRGGBB` or `#RRGGBBAA`.

### Capture options

| TOML option | Nix option | Default | Meaning |
|---|---|---:|---|
| `capture.dim_amount` | `capture.dimAmount` | `0.35` | Darkening outside the selected-region union, from `0.0` to `1.0` |
| `capture.include_cursor` | `capture.includeCursor` | `false` | Ask native capture protocols to overlay the cursor; portal capture follows desktop policy |
| `capture.capture_timeout_ms` | `capture.captureTimeoutMs` | `1500` | Capture deadline, from 100 to 30000 ms |
| `capture.preferred_backend` | `capture.preferredBackend` | `"auto"` | `"auto"`, `"ext-image-copy"`, `"wlr-screencopy"`, or `"portal"`; explicit selections never switch to another backend |
| `capture.include_rolling_pin` | `capture.includeRollingPin` | `false` | Include Rolling Pin images in screenshots |
| `capture.select_all_screens_by_default` | `capture.selectAllScreensByDefault` | `true` | Include all screens until explicit regions exist; disable to start dimmed and require a region |
| `capture.easy_window_selection` | `capture.easyWindowSelection` | `true` | Suggest whole-window targets for hover/click selection |
| `capture.easy_window_section_selection` | `capture.easyWindowSectionSelection` | `true` | Discover and suggest sections from captured pixels; disabling this skips section analysis entirely |

### Editor options

| TOML option | Nix option | Default | Meaning |
|---|---|---:|---|
| `editor.handle_size` | `editor.handleSize` | `9.0` | Logical size of resize handles |
| `editor.hit_slop` | `editor.hitSlop` | `6.0` | Additional logical hit-test tolerance |
| `editor.minimum_region_size` | `editor.minimumRegionSize` | `3.0` | Minimum retained region width and height |
| `editor.undo_limit` | `editor.undoLimit` | `500` | Maximum semantic history entries |
| `editor.step_counter_start` | `editor.stepCounterStart` | `1` | First Step label for each profile in each capture |
| `editor.toolbar_layout` | `editor.toolbarLayout` | `"spacious"` | Labeled toolbar or `"compact"` icon layout |
| `editor.default_tool` | `editor.defaultTool` | `"region"` | Initially active tool, including `"qr"`; a disabled default falls back to Region |
| `editor.region_colors` | `editor.regionColors` | `["#ffffff", "#000000"]` | Repeating colors for static region outlines |
| `editor.selection_colors` | `editor.selectionColors` | `["#ffffff", "#000000"]` | Repeating colors for the selected object or region outline |
| `editor.selection_animation_speed` | `editor.selectionAnimationSpeed` | `24.0` | Selected-outline motion in logical pixels/second, from 0 to 10000; 0 stops motion |
| `editor.target_highlight_color` | `editor.targetHighlightColor` | `"#ffbf47"` | Solid window/section highlight color; the dark contrast outline remains |
| `editor.target_transition_ms` | `editor.targetTransitionMs` | `220` | Movement duration between hover targets, from 0 to 60000 ms; 0 changes immediately |
| `editor.target_transition_easing` | `editor.targetTransitionEasing` | `"ease-out"` | Timing curve: `"smoothstep"`, `"linear"`, `"ease-in"`, `"ease-out"`, or `"ease-in-out"` |

Color arrays may have any number of entries: one gives a solid outline, and an empty array hides that outline. Colors repeat in four-logical-pixel segments. A single-color or hidden selection outline does not animate. Resize handles remain visible independently of the outline palette. These colors affect editor feedback only, never exported pixels.

The window and section switches are independent. With windows disabled and sections enabled, Cookie Cutter still queries window geometry to locate sections, but does not suggest whole-window crops. With sections disabled, no visual analysis worker receives screenshot pixels. With both disabled, Cookie Cutter skips window lookup. Manual dragging and clicking desktop space to select a monitor remain available. Alt bypasses sections and falls back to the monitor when whole-window selection is disabled.

The default `ease-out` curve starts quickly and slows into the target. `smoothstep` preserves the original gradual start and stop; `ease-in` accelerates from a slow start; `ease-in-out` softens both ends more strongly than smoothstep. These three easing choices use cubic curves. `linear` moves at constant speed. All curves arrive without overshooting, keep the first highlight immediate, and retarget from the currently displayed bounds. A zero transition duration bypasses the timing curve.

For either the NixOS or Home Manager module:

```nix
services.cookie-cutter.settings = {
  capture = {
    selectAllScreensByDefault = false;
    easyWindowSelection = true;
    easyWindowSectionSelection = false;
  };
  editor = {
    regionColors = [ "#ffffff" "#0066cc" "#44cc88" ];
    selectionColors = [ "#ffffff" "#ff55aa" ];
    selectionAnimationSpeed = 36.0;
    targetHighlightColor = "#66ccff";
    targetTransitionMs = 150;
    targetTransitionEasing = "ease-out";
  };
};
```

Valid default tools are:

```text
region, pointer, pencil, brush, rectangle, ellipse, arrow, step,
text, highlight, blur-highlight, smart-censor, blur,
strong-blur, pixelate, strong-pixelate, eraser
```

### Save options

| TOML option | Nix option | Default | Meaning |
|---|---|---:|---|
| `save.directory` | `save.directory` | `"xdg-pictures:Screenshots/{year}/{month}/{day}"` | Safe XDG root and relative directory with UTC date placeholders |
| `save.filename` | `save.filename` | `"Screenshot_{date}_{time}.png"` | PNG basename template |
| `save.create_directory` | `save.createDirectory` | `true` | Create the configured directory when absent |
| `save.file_mode` | `save.fileMode` | `"0600"` | Non-executable Unix mode |

Supported roots are:

```text
xdg-pictures
xdg-documents
xdg-download
xdg-desktop
```

The suffix must be a safe relative path and supports `{year}`, `{month}`, and `{day}` for folders such as `Screenshots/2026/10/27`. The filename supports `{date}` and `{time}` and must end in `.png`. Both templates use the same UTC timestamp; filename dates and times render as `YYYY-MM-DD` and `HH-MM-SS`.

Saving is collision-safe and non-overwriting. Cookie Cutter stages a private partial file in the destination directory, then publishes it atomically. Existing names receive a numeric suffix.

When explicitly drawn capture regions form multiple non-overlapping groups, the Save dropdown
offers **Save regions separately**. Pin and Send to Pantry gain dropdowns with
equivalent separate-region actions. Each connected group of overlapping regions
produces one image; a chain of overlaps stays together, while touching edges or
corners alone do not join groups. Export padding is applied independently after
grouping, and annotations and effects are preserved. The main buttons and existing
shortcuts continue producing one combined image.

These extra choices are hidden for zero or one region, a single connected overlap
group, and automatic monitor selections. Disable them entirely in
**Settings → Editor → Toolbar actions → Separate region actions**, or use:

```toml
[editor]
separate_region_actions = false
```

The NixOS and Home Manager equivalent is
`services.cookie-cutter.settings.editor.separateRegionActions = false;`.
The default is `true`. Disabling this option also rejects separate-region
requests in the daemon; ordinary combined actions remain available.

Separate saves use the configured directory and collision-safe filename.
Separate Rolling Pin and Pantry transfers create one pin or item per image.
Rolling Pin checks its own count and image limits for each image. If a destination fails partway through,
the editor reports how many images completed and stops; it does not automatically
retry earlier images. Cancelling stops the remaining items after any destination
operation already committed finishes.

Every screenshot save flushes the file data before publication and synchronizes the destination directory afterward. This behavior is unconditional.

### Pantry integration

In **Settings → Pantry**, enable the integration, choose an optional shelf, and
set the Pantry executable name or path. Clearing the shelf removes the writable
override, restoring the inherited shelf or Pantry's default when none is configured.
These controls use the same Apply, Discard, and Undo/Redo actions as other settings.
Shelf names use 1–48 ASCII letters, digits, hyphens, or underscores, separated by
single spaces. Leading, trailing, or repeated spaces and path separators are rejected
before saving.

Enable the separate **Send to Pantry** action to send the finished screenshot
to a Pantry shelf. The QR result popup also gains **Send to Pantry**, which sends
the selected code's decoded text or link and keeps the editor open. Both buttons
are hidden by default. Copy, Save, and Pin do not send anything to Pantry.
Sending preserves the target shelf's visibility: hidden shelves stay hidden,
and visible shelves stay visible. Pantry must support `add --background` for
piped image imports.

For either the NixOS or Home Manager module:

```nix
services.cookie-cutter.settings.pantry = {
  enable = true;
  shelf = "main"; # Optional; omit to use Pantry's default shelf.
  command = "pantry"; # Executable name or an absolute path.
};
```

In `~/.config/ing.ovenl.cookie_cutter/config.toml`:

```toml
schema_version = 1

[pantry]
enable = true
# shelf = "main"
command = "pantry"
```

Omitting `shelf` in every configuration layer leaves the choice to Pantry.
The writable TOML overlay overrides only the values it specifies in the Nix
base. `command` defaults to `"pantry"` and names one executable, without shell
syntax or extra arguments. Install Pantry separately and ensure the executable
is available to the Cookie Cutter service, or specify its absolute path.

Screenshot transfers use the same finalized pixels as other export actions.
Large PNGs are compressed losslessly to fit Pantry's CLI. Pantry currently
accepts at most 32 megapixels and 11 MiB of encoded image data; an image that
still exceeds those limits produces a retryable error. Missing executables,
failed imports, and timeouts also leave the screenshot editor open for retry.

### Notification options

| TOML option | Nix option | Default | Meaning |
|---|---|---:|---|
| `notifications.enabled` | `notifications.enable` | `false` | Show best-effort desktop notifications after confirmed Copy and Save actions |
| `notifications.timeout_ms` | `notifications.timeoutMs` | `3000` | Requested display duration from 0 to 60000 ms; 0 asks the notification server to keep it until dismissed |
| `notifications.copy.enabled` | `notifications.copy.enable` | `true` | Enable Copy notifications while global notifications are enabled |
| `notifications.copy.title` | `notifications.copy.title` | `"Image copied"` | Copy title template, at most 256 bytes; empty is allowed |
| `notifications.copy.body` | `notifications.copy.body` | `"The image was copied to the clipboard."` | Copy body template, at most 4096 bytes; empty is allowed |
| `notifications.copy.timeout_ms` | `notifications.copy.timeoutMs` | inherited | Override the global timeout for Copy |
| `notifications.save.enabled` | `notifications.save.enable` | `true` | Enable Save notifications while global notifications are enabled |
| `notifications.save.title` | `notifications.save.title` | `"Image saved"` | Save title template, at most 256 bytes; empty is allowed |
| `notifications.save.body` | `notifications.save.body` | `"The image was saved successfully."` | Save body template, at most 4096 bytes; empty is allowed |
| `notifications.save.timeout_ms` | `notifications.save.timeoutMs` | inherited | Override the global timeout for Save |

Notifications are off by default because the global switch is disabled. Set `notifications.enabled = true` to show both Copy and Save notifications; either action can then be disabled independently. The global enable switch is authoritative. Nested timeouts override the global timeout, while omitted titles and bodies use their action-specific defaults. Title and body support `{action}` (`copied` or `saved`) and `{message}` (the complete built-in success sentence). Unknown or unmatched placeholders are rejected. The same hierarchy is available under `services.cookie-cutter.settings.notifications` in both the Home Manager and NixOS modules.

### Rolling Pin integration options

| TOML option | Nix option | Default | Meaning |
|---|---|---:|---|
| `rolling_pin.enable` | `rollingPin.enable` | `false` | Enable editor handoff and capture exclusion |
| `rolling_pin.command` | `rollingPin.command` | `"rolling-pin"` | Executable name or absolute path, invoked without a shell |

Presentation settings belong in Rolling Pin's own configuration.

### Resource limits

| TOML option | Nix option | Default | Meaning |
|---|---|---:|---|
| `limits.maximum_capture_megapixels` | `limits.maximumCaptureMegapixels` | `128` | Maximum aggregate captured pixels |
| `limits.maximum_export_megapixels` | `limits.maximumExportMegapixels` | `128` | Maximum final canvas pixels |
| `limits.maximum_image_dimension` | `limits.maximumImageDimension` | `65535` | Maximum image width or height |
| `limits.maximum_image_memory_mib` | `limits.maximumImageMemoryMiB` | `1024` | Shared checked image-payload limit |
| `limits.maximum_scene_objects` | `limits.maximumSceneObjects` | `10000` | Region and object count ceiling |
| `limits.maximum_text_bytes` | `limits.maximumTextBytes` | `65536` | UTF-8 bytes in one text object |

The image-memory counter covers charged capture images, editor render images, encoded PNGs, clipboard payloads, and image handoff payloads. Rolling Pin accounts for its own pin memory separately. It is not a whole-process RSS or VRAM limit. Scene and history memory has a separate derived ceiling of:

```text
min(maximum_image_memory / 4, 256 MiB)
```

### Global capture shortcuts

On Windows, X11 and Wayland desktops offering
[`xx-hotkey-v1`](https://wayland.app/protocols/xx-hotkey-v1), open
**Settings → Shortcuts → Global shortcuts → Capture screenshot**.
Click **Unbound** or an existing shortcut to open the dialog. Choose
**Record shortcut** and press the combination. To replace a shortcut,
select it in the dialog and choose **Record replacement**. Press **Esc**
while recording to cancel and keep the current bindings. The recorder reports conflicts before changing the binding. If a key is already in use, the existing shortcut stays in place.
Choose **Done**, then **Apply**. Global capture starts unbound. While
a capture is active, pressing the shortcut again leaves the editor open.

Hyprland 0.57.2 and [Niri builds with hotkey support](https://niri-wm.github.io/niri/Global-Shortcuts.html#xx-hotkey-v1)
are examples. Cookie Cutter checks the Wayland registry for
`xx_hotkey_manager_v1`. On other Wayland desktops it hides this group,
ignores the table at runtime and preserves it when saving unrelated settings.
You can still assign `cookie-cutter capture` in your desktop settings.
The offline `config check` command validates all settings without registering keys.

Add this table to your configuration file, keeping `schema_version = 1`
at the top of the file.

```toml
[global_shortcuts]
capture = ["Ctrl+Shift+F8"]
```

Both Home Manager and NixOS accept the same list.

```nix
services.cookie-cutter.settings.globalShortcuts.capture = [ "Ctrl+Shift+F8" ];
```

Each key combination starts the same action. Use the unshifted key name
with Shift as a separate modifier. Typing keys need Ctrl, Alt or Super.
PrintScreen can be used alone where available. Some desktops reserve it.
An omitted list inherits the managed value. **Restore** removes the user
override. **Unbind** writes `capture = []`.

The session daemon owns these shortcuts. On Linux, start the user service
before applying changes. On Windows, applying a binding starts the daemon
if needed. To start it without taking a screenshot, run
`cookie-cutterd.exe --background`. Use `cookie-cutter reload` after
editing TOML. Check `cookie-cutter status --verbose` for the number of
active shortcuts and registration errors. When a new key is unavailable,
the previous set stays active. Resolve the conflict and reload. If the
compositor revokes an active shortcut, unbind it and apply before assigning
it again.

### Editor shortcuts

Every in-editor shortcut can be rebound or unbound in **Settings → Shortcuts** or
under `[editor.shortcuts]` in TOML. Omitted actions inherit their current defaults;
an explicit list replaces all bindings for that action, and an empty list disables
it. Browsing shortcuts and saving other settings do not materialize inherited
bindings as overrides.

```toml
[editor.shortcuts]
save = ["Ctrl+Alt+S"]
pencil = ["F2"]
close = []
```

The same action names are available in both Nix modules:

```nix
services.cookie-cutter.settings.editor.shortcuts = {
  save = [ "Ctrl+Alt+S" ];
  pencil = [ "F2" ];
  close = [ ];
};
```

Nix `null` leaves the action inherited; `[ ]` explicitly unbinds it. Action names
use snake case: `copy`, `save`, `save_as`, `pin`, and `close` control screenshot
actions; `copy_selection`, `paste`, `cut`, `duplicate`, `select_all`,
`invert_selection`, `delete`, `undo`, and `redo` control editing. Tools and shapes
use their names, such as `select`, `qr`, `pencil`, `star`, and `blur_highlight`.
Movement uses `move_left`, `move_right`, `move_up`, and `move_down`; append `_fast`
for 10-pixel movement or `_faster` for 100 pixels. Profiles use `profile0` through
`profile9`; QR controls use `qr_previous`, `qr_next`, and `qr_exit`.

Chords accept `Ctrl`, `Alt`, `Shift`, and `Super`, followed by a character or named
key, including F1–F35, Enter, Esc, arrows, PageUp, Plus, and Backtick. Unicode
characters and `U+` codepoints are accepted; uncommon keys can use a raw hexadecimal
keysym such as `0x1008ffab`. Letter case is normalized while Shift remains explicit:
`P` and `Shift+P` are different bindings. Keypad digits work with Num Lock on or off
and share number-row bindings; keypad Enter shares Enter's bindings.

Duplicate bindings and conflicts between actions available in the same context are
rejected. QR navigation and exit can share arrows and Escape with canvas movement
and closing because those contexts are separate. Tool selection, screenshot actions,
and Undo/Redo remain available in both contexts. Text fields, dialogs, and active
gestures retain their own input handling.

### Tool profiles

The editor starts with the default profile, configured under `tools`. Press **1–9** to switch to a numbered profile; **0** or **backtick** returns to the default. The numeric keypad works with Num Lock on or off. The panel shows the active profile. These shortcuts do not take over text entry, focused parameter fields, modified key combinations, open dialogs, or active mouse gestures.

Each profile keeps its own tool parameters and step counter for the current capture. Every counter starts at `editor.step_counter_start`; switching profiles resumes that profile’s numbering. Deleting steps compacts only their own profile’s sequence, and undo/redo restores the corresponding counters. Switching clears selection and applies the profile to future marks; existing annotations keep their appearance. Editing an annotation's parameters also updates the active profile, as with the default profile. Switching away and back restores those edits. Closing the overlay discards edits to all profiles, including the default; the next capture loads the configured defaults again. Profile changes are shared across all monitor panels.

Numbered profiles start with distinct built-in presets, independent of `tools`:

| Key | Color | Shape style | Arrow end |
|---|---|---|---|
| 1 | Blue | Thin outline, square corners | Filled, 2→12 px taper, 36 px head, 100% opacity |
| 2 | Green | Rounded, light fill | Open |
| 3 | Yellow | Thick translucent strokes and fill | Filled |
| 4 | Purple | Rounded, translucent fill | Diamond |
| 5 | Orange | Bold outline | Filled at both ends |
| 6 | Pink | Thin rounded outline, light fill | Circle |
| 7 | White | Rounded outline | Open |
| 8 | Charcoal | Nearly opaque fill | Filled |
| 9 | Cyan | Thin rounded outline, light fill | Bar |

Each numbered profile supports the same tool settings as `tools`. Specify only what you want to change; omitted values retain that profile's built-in preset. For example, in NixOS or Home Manager:

```nix
services.cookie-cutter.settings = {
  tools.pencil.width = 4.0; # Default profile only
  profiles."1" = {
    pencil.color = "#2563eb";
    rectangle.cornerRadius = 12.0;
    rectangle.fillOpacity = 0.2;
    arrow.headStyle = "open";
  };
  profiles."9".text.fontSize = 32.0;
};
```

The corresponding TOML uses the same profile numbers and snake_case tool fields:

```toml
schema_version = 1

[profiles.1.pencil]
color = "#2563eb"

[profiles.1.rectangle]
corner_radius = 12.0
fill_opacity = 0.2

[profiles.1.arrow]
head_style = "open"

[profiles.9.text]
font_size = 32.0
```

Only profile keys `1` through `9` are accepted. Profile settings cover tool styles; capture, export, and editor appearance settings remain shared.

### Tool defaults

| Tool | Configurable defaults |
|---|---|
| Pencil | `width`, `color`, `opacity`, `smoothing`, `cap` (`round` or `square`) |
| Brush | `size`, `hardness`, `color`, `opacity` |
| Rectangle and its variants | `shape`, `sides` (Star/N-gon, 3–32), `stroke_color`, `stroke_width`, `stroke_opacity`, `fill_color`, `fill_opacity`, `corner_radius` (Rectangle) |
| Ellipse | `stroke_color`, `stroke_width`, `stroke_opacity`, `fill_color`, `fill_opacity`; the shared schema also accepts `shape`, `sides`, and `corner_radius`, which do not affect ellipse geometry |
| Arrow | `color`, `stroke_width`, `opacity`, `head_size`, `end_stroke_width`, optional `end_color`, `end_opacity`, `end_head_size`, `start_head_style`, `head_style` (end head: `none`, `filled`, `open`, `circle`, `diamond`, or `bar`) |
| Step | `diameter`, `fill_color`, `text_color` |
| Text | `font_family`, `font_size`, `alignment`, `vertical_alignment` (`top`, `middle`, `bottom`), `weight`, `color`, `opacity` |
| Highlight | `opacity` (0.6), `corner_radius` (16); Nix: `cornerRadius` |
| Blur Highlight (`blur_highlight`) | `radius` (12), `corner_radius` (16); Nix: `blurHighlight`, `cornerRadius` |
| Smart censor | No parameters; estimates the background from the surrounding edge, falling back to pixels inside its bounds |
| Blur | `radius` |
| Strong blur (`strong_blur`) | `radius` |
| Pixelate | `block_size` |
| Strong pixelate (`strong_pixelate`) | `block_size` |
| Eraser | `width`, `hardness` |

Highlight opacity accepts 0–1, clear-area corner radius accepts 0–4096 logical pixels, and Blur Highlight radius accepts 0.5–1024 logical pixels. Numbered profiles support these settings with the same sparse overrides as other tools.

Strong effect parameters are configurable as defaults but intentionally do not appear in the interactive toolbar. Strong blur and pixelate enforce at least four times the corresponding ordinary effect strength.

## Security and privacy

Cookie Cutter is local-only by design:

- no HTTP client or upload integration;
- no telemetry;
- no extension or plugin execution;
- no shell-command hooks;
- no screenshot history or editable project persistence;
- captured desktop pixels stay in the Windows editor. File and pipe imports send bounded encoded bytes through the session socket;
- no image content, annotation text, clipboard bytes, or resolved save path in normal diagnostics;
- Windows stores its session socket in the local user profile. Linux authenticates the peer UID;
- Windows files inherit their destination permissions. Linux defaults to `0600`;
- `LimitCORE=0` in the provided user service.

Mutable CPU capture and RGBA buffers prefer anonymous mappings with `MADV_DONTDUMP` on Linux and are wiped on release on a best-effort basis. Heap fallbacks are wiped but cannot be excluded from dumps in the same way. On Linux, screenshot conversion and editor export can write directly into private anonymous frame buffers. The producer permanently seals each completed buffer before sharing it read-only with the other process. Cancelled unfinished buffers are wiped; sealed buffers cannot be explicitly wiped and are released when their final owner exits or drops them.

These measures are not formal erasure guarantees. Pixel data may still exist in compositor or kernel buffers, GPU/driver memory, swap, allocator or library copies, clipboard consumers, saved files, or applications that receive a Ctrl-dragged pin.

Rolling Pin manages its own private image-import and drag-and-drop files; see its security documentation.

## Limitations and development status

### Platform and compositor

- Linux supports native X11 and Wayland sessions. Windows uses the interactive desktop in the signed-in session.
- X11 reads the visible root window. On Wayland, Plasma and GNOME use the desktop Screenshot portal.
- Portal capture adds the desktop's permission dialog and file-storage policy. Cursor inclusion cannot be requested through this portal API.
- GNOME uses ordinary fullscreen windows and follows the desktop's focus and workspace policies. Portal capture works with the optional extension disabled.
- [Automatic window and section selection](#automatic-window-and-section-selection) depends on having window geometry. Overlapping windows may only offer whole-window selection.

### Rendering and performance

- Interactive frozen frames and annotation previews use egui/OpenGL ES. Captured frames arrive through sealed shared memory and upload directly to source textures. Changed annotation bounds are rasterized into cached Cairo/Pango tiles; drawing does not rasterize the whole screenshot on the CPU.
- egui export prepares each output once and renders only the monitors intersecting each tile. The editor returns a sealed RGBA buffer over a private Unix socket, with a byte stream fallback for controllers without descriptor support. The daemon makes a writable copy only if the mask or transparent pixels require clearing, then encodes PNG directly into the buffer shared by Copy, Save and Pin. Cairo/Pango annotations still involve CPU work.
- The author reports that performance seems fine in normal use. This qualitative observation does not establish frame-rate, latency, or memory-use guarantees.
- Frame-rate and physical keypress-to-display latency guarantees have not been established. Startup logs measure software milestones, not display latency.
- The checked image-memory budget excludes total process overhead, font databases, toolkit allocations, and driver-managed VRAM.
- Large multi-monitor captures can therefore use substantial RAM and VRAM even when the configured image budget is respected.

### Visual and text limitations

- The author's earlier report of apparent preview/export consistency is qualitative. Preview and export now share content rendering, but different display scales, color management, fonts, and GPU drivers still need broader validation; this is not a universal pixel-parity guarantee.
- HDR and wide-gamut fidelity are not validated; the current prepared image model is 8-bit sRGB.
- Imported images are decoded through the GdkPixbuf loaders installed on the system, converted to 8-bit RGBA, and shown on one monitor; animated images are not edited as animations.
- IME/preedit integration is absent.
- Text reflow through side handles is specialized to one positive, axis-aligned text object. Multi-selection, rotated text, and north/south reflow use generic transforms or are unsupported.
- Individual EGL/GL rendering, pixel-download, and shaping calls cannot be interrupted internally. Export waiting, masking, and PNG encoding remain cancellation-aware; a preview rendering failure does not silently switch to another renderer.
- Font discovery and shaping metadata are process-lifetime state outside the image-memory budget.
- Strong blur and Strong pixelate are not irreversible redaction tools.

### External destinations

- Rolling Pin is installed and configured separately. Pin geometry, gestures and
  receiving-application interoperability belong to that project.
- Clipboard ownership prefers data-control. The core fallback depends on a valid
  serial from the same Wayland client connection.
- Desktop notifications are best-effort and require a working
  `org.freedesktop.Notifications` session service.

### Lifecycle and reliability

- Clipboard, saving, and pin workflows have author-reported egui use. Injected failure/retry tests cover recovery paths; real destination failures still need broader deliberate testing.
- Deliberate focus edge cases, display configurations beyond the author's current setup, suspend/resume, and compositor-failure recovery remain untested live.
- Lock, unlock, suspend, reload, cancellation, bounded setup, pin hiding, and teardown have deterministic tests; these do not close the remaining live recovery gaps.
- IPC is bounded and shutdown-aware, but it is not an exactly-once delivery protocol.
- Cookie Cutter does not persist an interrupted editing session.
- For native Linux packages, start the daemon before using the CLI.

### Current verification

On November 2, 2026, the [isolated desktop tests](tests/native/README.md)
exercised capture, image import, annotation, Copy, Save and cancellation.

| Desktop | Result in the software-rendered test session |
| --- | --- |
| Sway 1.12, Niri 26.04, MangoWC 0.16.2, LabWC 0.20.2, Wayfire 0.10.1 | Passed with native capture. |
| GNOME Shell 50.4 | Passed with portal consent and capture. Additional checks covered two virtual monitors and clipboard ownership after the editor closed. |
| Plasma / KWin 6.7.4 | Import, annotation and Copy passed. KWin could not initialize its OpenGL scene and portal capture returned `Cancelled`. |

These runs did not cover automatic window targets, physical GPU drivers or
fractional scaling. Focus changes, suspend and resume, and recovery after
compositor failures still need broader testing.

## Troubleshooting

### `cookie-cutter: daemon is unavailable`

Check:

```console
systemctl --user status ing.ovenl.cookie_cutter.service
journalctl --user -u ing.ovenl.cookie_cutter.service
```

Confirm the user manager knows the graphical environment:

```console
systemctl --user show-environment | grep -E 'DISPLAY|XAUTHORITY|XDG_RUNTIME_DIR'
```

Import the session variables and restart the service if necessary. On X11 use `DISPLAY` in place of `WAYLAND_DISPLAY` and also import `XAUTHORITY` if set.

```console
systemctl --user import-environment WAYLAND_DISPLAY XDG_RUNTIME_DIR
systemctl --user restart ing.ovenl.cookie_cutter.service
```

### The editor takes a while to appear

Cookie Cutter starts its egui helper only after accepting a capture request. On Wayland, EGL initialization starts as soon as the helper connects, so driver loading can overlap screenshot readback. After EGL initializes the display, a temporary worker sets up Wayland outputs and input devices while the main thread creates the graphics context. The worker finishes before the first editor frame. When the daemon owns a tightly packed Wayland frame, it converts pixels in its private readback buffer and seals that buffer for the editor. Padded rows are packed separately. Graphics setup uses an offscreen context before the helper receives the session; screenshot textures are uploaded once the frames arrive. It creates one editor window per output and waits for every frozen frame and the initial scene before presenting any of them. The helper exits with the session; there is no persistent idle helper or preliminary freeze window.

Inspect startup measurements with:

```console
journalctl --user -u ing.ovenl.cookie_cutter.service -n 100 --no-pager
```

`Cookie Cutter startup` separates capture preparation from editor setup through readiness.
`Cookie Cutter egui graphics prepared` records offscreen graphics preparation and its duration.
`Cookie Cutter egui submitted` records the first submitted frames.
`Cookie Cutter egui ready` waits for a frame callback on every output.
These timestamps do not measure physical keypress-to-display latency.
`GSK_RENDERER` and GTK-specific renderer settings no longer affect the editor.

### Capture times out

Check whether outputs are awake:

```console
hyprctl monitors all -j
```

On the development setup, configured outputs with `dpmsStatus: false` accepted capture requests but produced neither success nor protocol failure.

Also inspect capabilities:

```console
cookie-cutter status --verbose
```

### Copy, Save, or Pin appears to do nothing

Export and destination failures now show a message at the bottom of the editor. Your edits remain available, and retrying clears the previous message. The message is editor feedback and is excluded from the exported image. Service logs also distinguish an accepted action, an already pending action, and an export failure without logging screenshot contents.

Check `journalctl --user -u ing.ovenl.cookie_cutter.service` for the action's error and retry after correcting its destination or clipboard problem. For Save As, also check the desktop file chooser portal. If a failure is reproducible, record the tool sequence and diagnostic messages without including sensitive screenshot content.

### Configuration reload fails

Validate the exact file first:

```console
cookie-cutter config check --file ~/.config/ing.ovenl.cookie_cutter/config.toml --print
```

Each configuration layer must contain `schema_version = 1`, even when it overrides only one setting.

### Copy is unavailable

Use `cookie-cutter status --verbose` to inspect clipboard health. Some compositors expose only core `wl_data_device_manager`, which requires a recent input event and exact connection-local serial.

### Save succeeds somewhere unexpected

Cookie Cutter reads `~/.config/user-dirs.dirs` directly and supports only its Pictures, Documents, Downloads, and Desktop roots. Screenshots default to `Pictures/Screenshots/YYYY/MM/DD/`, with zero-padded month and day folders created as needed. The directory placeholders `{year}`, `{month}`, and `{day}` use the same UTC save timestamp as the `{date}` and `{time}` filename values. Explicitly configured directories keep their layout unless they include these placeholders.

### High memory use

Verbose status reports only Cookie Cutter's checked image-payload accounting:

```console
cookie-cutter status --verbose
```

The daemon counter includes sealed shared-frame pages until capture and editor handoff owners release them. Unrotated screenshots and imported images share the same sealed allocation with the editor. Transformed frames may need a charged handoff copy. The egui helper separately limits its source mappings, estimated texture/window storage, annotation tiles, and export scratch against the configured image ceiling. Its counter is not combined with the daemon's status counter. Neither counter measures total RSS or driver-managed VRAM: fonts, toolkit state, driver caches, and compositor copies add overhead.

Editor windows, captured frames, and graphics resources are released between captures.
On desktops with only the core Wayland clipboard, including GNOME, the helper
remains as an event-driven PNG clipboard owner after Copy. The daemon owns its
lifetime and releases it when the selection is replaced or cleared, or the
daemon stops. As with the existing clipboard backends, a completed Copy survives
lock/suspend; active capture/editor sessions are cancelled. Other desktops retain
clipboard ownership in the daemon. Rolling Pin retains its floating images in its own process.
Compare process memory and driver-reported GPU memory separately from Cookie
Cutter's image-payload counters.

## Architecture

The Rust workspace separates compositor-independent state from integration:

- [`ovenling-crossplatform`](https://github.com/Ovenling/ovenling-crossplatform) — image memory leases, desktop clipboard ownership, session events, native X11 surfaces, Wayland setup and Windows presentation.
- [`ovenling-hotkeys`](https://github.com/Ovenling/ovenling-hotkeys) — keyboard chord parsing and native global shortcut registration.
- `cookie-cutter-core` — configuration, coordinate spaces, retained scene, history, interaction, memory accounting, and export planning.
- `cookie-cutter-render` — deterministic CPU compositing, effects, text support, and bounded PNG encoding.
- `cookie-cutter-editor` — on-demand X11, layer-shell or fullscreen xdg-shell windows, toolbar/input, cached annotation rendering, and shared preview/export composition.
- `cookie-cutter-editor-protocol` — typed helper messages and ordered sealed-frame transport.
- `cookie-cutter-shared-memory` — checked read-only mappings of sealed anonymous frame buffers.
- `cookie-cutter-wayland` — protocol discovery, ext/wlr capture and the adapter for shared Wayland services.
- `cookie-cutter-ipc` — bounded local protocol and runtime paths.
- `cookie-cutter-daemon` — service lifecycle, native/portal capture coordination, editor coordination, saving, notifications, and external image handoffs.
- `cookie-cutter-cli` — capture, cancel, status, reload, and offline configuration validation.

The separate Windows manifest under `crates/cookie-cutter-windows` builds the
CLI, daemon, editor and settings executables. The daemon manages one editor
process per session and cancels captures on lock or disconnect. The editor
uses GDI to acquire the frozen image before opening the overlay, then reuses
the document controller, toolbar, history, selection guides and export planner.
The Windows GUI DLL uses wgpu with only the Direct3D 12 backend. It caches
the preview texture between image changes and draws selection dimming and
egui controls on the GPU. The reference renderer still rasterizes changes to
annotations and final exports on the CPU. Settings shares the configuration
schema, controls and validation with Linux. The CLI and daemon run without
loading the GUI DLL.

On Linux, the daemon retains capture, editing, history, clipboard and save ownership. Rolling Pin owns floating images. The on-demand `cookie-cutter-editor` owns every visible editor surface and its input. The daemon monitors outputs and seats without mapping duplicate editor surfaces. Screenshot frames travel as sealed anonymous mappings over a private Unix socket. egui composites the frozen textures and cached annotation tiles; export uses the same content shapes at output resolution, without toolbar, selection chrome, or dimming. The daemon applies the region mask and encodes/publishes the PNG. EGL/GL resources stay on the helper's main thread, while bounded frame input and text clipboard transfers avoid blocking its event loop. Cairo/Pango remain for annotation rasterization and GdkPixbuf for imported-image decoding; GTK widgets and GTK layer-shell are no longer production dependencies.

Cargo pins `ovenling-ui`, `ovenling-hotkeys` and `ovenling-crossplatform` to
exact Git revisions in the root and standalone Windows workspaces. Fetch the locked
dependencies for each workspace before building offline.

## Settings accessibility

Use Ctrl+Page Up and Ctrl+Page Down to cycle through categories, Ctrl+F to find
a setting, and Tab or Shift+Tab to move focus. The settings window exposes
controls to assistive technologies through AccessKit. To reduce motion manually,
launch with `OVENLING_REDUCED_MOTION=1`.

## Building and contributing

On Linux, run the settings visual regression tests in the development shell.
They compare compact and wide layouts in both themes at 150% and 100% scale,
respectively.

```sh
cargo test --locked -p cookie-cutter-editor --features visual-tests settings_visual_regression
```

For intentional changes, prefix the command with `OVENLING_UPDATE_GOLDENS=1`
and review the images in `crates/cookie-cutter-editor/tests/visual/` before committing.

Run the normal host-side checks inside `devenv shell`:

```console
dev-fmt
dev-lint
cargo test --workspace --all-targets --all-features --locked --offline
cargo test --workspace --all-features --locked --offline
cargo build --workspace --all-targets --all-features --locked --offline
cargo run --locked --offline -p cookie-cutter-cli -- config check --file examples/config.example.toml
```

`devenv.yaml` and the generated `devenv.lock` pin the standalone development inputs. They use the same nixpkgs revision as `flake.lock`; `rust-toolchain.toml` remains the Rust 1.95.0 declaration. Entering the shell does not evaluate the application package.

The optional native-tests profile provides private Sway, Niri, MangoWC, LabWC,
Wayfire, Plasma/KWin and GNOME sessions, virtual input, real desktop portals and
clipboard receivers:

```console
devenv shell -- cargo build --workspace --lib --bins --examples --locked --offline
devenv --profile native-tests shell -- python3 tests/native/x11.py
devenv --profile native-tests shell -- dev-test-compositors --output /path/to/new-results
devenv --profile native-tests shell -- dev-test-compositors --compositor mangowc labwc wayfire --output /path/to/new-results
```

The runner creates a fresh artifact directory and isolated home, runtime, buses,
clipboard and compositor processes. An explicit `--output` directory must not
exist. Failures retain logs and screenshots and return a failing exit status.
Missing desktop capabilities do not count as passes. See the
[native test guide](tests/native/README.md) for the MangoWC virtual GPU setup,
GNOME options and the `--client-egl-platform x11` Wayland regression check.

To evaluate the Home Manager layer rules, check the generated Lua and parse
the merged MangoWC configuration, run the first command below. The second
evaluates the service and settings module check without building Cookie Cutter.

```console
devenv --profile module-tests shell -- dev-test-layer-rules
devenv shell -- nix eval --raw .#checks.x86_64-linux.module-interface.drvPath
```

Nix package, install and module checks remain in the packaging flake:

```console
nix flake check
```

Nix builds use [Crane](https://crane.dev/) to cache compiled Rust dependencies separately from Cookie Cutter's source. The package runs its full workspace test suite; development formatting, Clippy and tests are available as `dev-fmt`, `dev-lint` and `dev-test` in `devenv shell`. `dev-check` checks all workspace targets. `devenv test` only checks the development environment. The first build creates the cache; later Rust edits rebuild Cookie Cutter’s own crates and rerun checks. Dependency, toolchain, build-option, or native-library changes can invalidate the cache, and garbage collection can remove it. Release optimizations remain enabled.

Changes to this README or repository metadata do not rebuild the package. Installed manuals, completions, example configuration, and the service unit remain package inputs. This cache lives in the Nix store on disk and does not require an idle helper process.

The release-mode synthetic renderer diagnostic is opt-in:

```console
cargo run --release -p cookie-cutter-render --example synthetic_reference_profile
```

Live compositor tests can map surfaces, capture pixels, change clipboard ownership, or create pins. Run them only in an appropriate graphical test session. When reporting results, identify the compositor, renderer and display setup you tested.
The private controller harness's `--padding-preview` checks also require `--magick /path/to/magick` (ImageMagick) to read pixels from the saved Grim captures.

### Publishing a release

See the [release guide](docs/releases.md#publishing-a-release) for tag requirements,
GitHub Actions configuration and recovery from interrupted uploads.

## License

Cookie Cutter is licensed under the [MIT License](./LICENSE).
