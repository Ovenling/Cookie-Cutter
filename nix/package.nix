{
  appRevision ? "Local build",
  lib,
  pkgs,
  craneLib ? import (builtins.fetchTree (builtins.fromJSON (builtins.readFile ../flake.lock))
    .nodes.crane.locked) { inherit pkgs; },
  installShellFiles,
  cairo,
  pango,
  gdk-pixbuf,
  libglvnd,
  makeWrapper,
  libxkbcommon,
  pkg-config,
  wayland,
}:

let
  # Only Cargo inputs enter compilation; repository metadata and docs do not.
  rustSource = lib.cleanSourceWith {
    name = "cookie-cutter-source";
    src = ../.;
    filter =
      path: type:
      let
        relative = lib.removePrefix (toString ../. + "/") (toString path);
        root = builtins.head (lib.splitString "/" relative);
      in
      lib.elem root [
        "Cargo.toml"
        "Cargo.lock"
        "crates"
        ".cargo"
      ]
      && (
        craneLib.filterCargoSources path type
        || lib.hasPrefix "crates/cookie-cutter-daemon/src/window_targets/plasma-protocol/" relative
        || lib.hasPrefix "crates/cookie-cutter-editor/assets/lucide/" relative
        || lib.hasPrefix "crates/cookie-cutter-editor/assets/settings/" relative
        || (
          lib.hasPrefix "crates/cookie-cutter-editor/tests/visual/" relative
          && lib.hasSuffix ".png" relative
        )
        || (
          lib.hasPrefix "crates/cookie-cutter-editor/tests/fixtures/qr/" relative
          && lib.hasSuffix ".pgm" relative
        )
      );
  };
  commonArgs = {
    cargoVendorDir = craneLib.vendorCargoDeps {
      cargoLock = ../Cargo.lock;
      outputHashes = {
        "git+https://github.com/Ovenling/ovenling-crossplatform?rev=1ccfcadf7a7da1317c8a8bf109ac231cf66e011c#1ccfcadf7a7da1317c8a8bf109ac231cf66e011c" = "sha256-YiF5bthinMS3JfK9g20PgO2c+CmsXZZglKb2+mGg5SU=";
        "git+https://github.com/Ovenling/ovenling-hotkeys?rev=b6ff4d7caf80a61c8f5fcc870fb89a9bf6d83372#b6ff4d7caf80a61c8f5fcc870fb89a9bf6d83372" = "sha256-XqGus5LK+OjI97H4B7xz0lR85F2cM6CTsrgd9oJ6+MA=";
        "git+https://github.com/Ovenling/ovenling-ui?rev=2306c9b9c40fcc01250957ca27e998cb21bf7473#2306c9b9c40fcc01250957ca27e998cb21bf7473" = "sha256-7pMTu7QgDqytSXZW42qZS3yO9aRPcrQ9jozoZPfFd7k=";
      };
    };
    pname = "cookie-cutter";
    version = (builtins.fromTOML (builtins.readFile ../Cargo.toml)).workspace.package.version;
    src = rustSource;
    env.CARGO_PROFILE_RELEASE_CODEGEN_UNITS = "16";
    cargoExtraArgs = "--locked --offline --workspace --all-features";
    # Cache release builds and normal-profile tests together in buildDepsOnly.
    # Keep this shared so the package check reuses the same test artifacts.
    cargoTestCommand = "cargo test";
    # Keep dependency and final build environments identical for Crane reuse.
    nativeBuildInputs = [
      pkg-config
      installShellFiles
      makeWrapper
    ];
    buildInputs = [
      wayland
      libxkbcommon
      cairo
      pango
      gdk-pixbuf
      libglvnd
    ];
    doCheck = true;
    strictDeps = true;
  };
  cargoArtifacts = craneLib.buildDepsOnly commonArgs;
in
craneLib.buildPackage (
  commonArgs
  // {
    OVENLING_REVISION = appRevision;
    inherit cargoArtifacts;
    passthru = {
      inherit
        cargoArtifacts
        commonArgs
        craneLib
        rustSource
        ;
    };

    postInstall = ''
      mkdir -p "$out/libexec/cookie-cutter"
      mv "$out/bin/cookie-cutterd" "$out/libexec/cookie-cutter/cookie-cutterd"
      mv "$out/lib/libcookie_cutter_gui.so" "$out/libexec/cookie-cutter/libcookie_cutter_gui.so"
      mv "$out/bin/cookie-cutter-editor" "$out/libexec/cookie-cutter/cookie-cutter-editor"
      install -Dm644 ${../LICENSE} $out/share/licenses/cookie-cutter/LICENSE
      install -Dm644 ${../crates/cookie-cutter-daemon/src/window_targets/plasma-protocol/plasma-window-management.xml} $out/share/licenses/cookie-cutter/plasma-window-management.xml
      install -Dm644 ${../packaging/THIRD-PARTY-NOTICES.txt} $out/share/licenses/cookie-cutter/THIRD-PARTY-NOTICES.txt
      install -Dm644 ${commonArgs.cargoVendorDir}/*/ovenling-hotkeys-*/LICENSE $out/share/licenses/cookie-cutter/ovenling-hotkeys-LICENSE
      install -Dm644 ${commonArgs.cargoVendorDir}/*/ovenling-hotkeys-*/protocols/xx-hotkey-v1.xml $out/share/licenses/cookie-cutter/xx-hotkey-v1.xml
      install -Dm644 ${../crates/cookie-cutter-editor/assets/lucide/LICENSE} \
        $out/share/licenses/cookie-cutter/lucide-LICENSE
      install -Dm644 ${../crates/cookie-cutter-editor/assets/settings/LICENSE.txt} \
        $out/share/licenses/cookie-cutter/inter-LICENSE
      install -Dm644 ${../packaging/desktop/ing.ovenl.cookie_cutter.settings.desktop} \
        $out/share/applications/ing.ovenl.cookie_cutter.settings.desktop
      extension="$out/share/gnome-shell/extensions/ing.ovenl.cookie_cutter"
      install -Dm644 ${../gnome/extension/extension.js} "$extension/extension.js"
      install -Dm644 ${../gnome/extension/metadata.json} "$extension/metadata.json"
      install -Dm644 ${../crates/cookie-cutter-daemon/src/window_targets/plasma-protocol/LGPL-2.1-or-later.txt} \
        $out/share/licenses/cookie-cutter/plasma-window-management-LICENSE
      for size in 16 24 32 48 64 128 256 512; do
        install -Dm644 ${../assets/icons}/''${size}x''${size}/cookie-cutter.png \
          $out/share/icons/hicolor/''${size}x''${size}/apps/ing.ovenl.cookie_cutter.png
      done

      wrapProgram "$out/libexec/cookie-cutter/cookie-cutter-editor" \
        --prefix LD_LIBRARY_PATH : "${
          lib.makeLibraryPath [
            libglvnd
            wayland
          ]
        }"

      wrapProgram "$out/bin/cookie-cutter-settings" \
        --prefix LD_LIBRARY_PATH : "${
          lib.makeLibraryPath [
            libglvnd
            wayland
          ]
        }"

      installManPage ${../packaging/man/cookie-cutter.1} ${../packaging/man/cookie-cutterd.1}
      installShellCompletion --bash --name cookie-cutter ${../packaging/completions/cookie-cutter.bash}

      install -Dm444 ${../examples/config.example.toml} \
        "$out/share/doc/cookie-cutter/config.example.toml"
      install -Dm444 ${../packaging/systemd/ing.ovenl.cookie_cutter.service} \
        "$out/lib/systemd/user/ing.ovenl.cookie_cutter.service"
      substituteInPlace "$out/lib/systemd/user/ing.ovenl.cookie_cutter.service" \
        --replace-fail 'ExecStart=cookie-cutterd' "ExecStart=$out/libexec/cookie-cutter/cookie-cutterd" \
        --replace-fail 'ExecReload=cookie-cutter reload' "ExecReload=$out/bin/cookie-cutter reload"
    '';

    doCheck = true;

    meta = {
      description = "Cookie Cutter local-only X11 and Wayland screenshot capture and annotation system";
      homepage = "https://github.com/ovenling/cookie-cutter";
      license = lib.licenses.mit;
      mainProgram = "cookie-cutter";
      platforms = lib.platforms.linux;
    };
  }
)
