{ pkgs, ... }:
{
  # Keep the toolchain from the packaging nixpkgs pin; rust-toolchain.toml
  # continues to declare 1.95.0 for developers who use rustup.
  packages = with pkgs; [
    cargo clippy rustc rustfmt wayland-scanner
    # These were inherited from the package through mkShell.inputsFrom.
    pkg-config installShellFiles makeWrapper
    wayland libxkbcommon cairo pango gdk-pixbuf libglvnd
  ];
  # The synthetic shell output contains spaces in this checkout path.
  env.NIX_NO_SELF_RPATH = "1";

  scripts.dev-fmt.exec = "cargo fmt --all -- --check";
  scripts.dev-lint.exec = "cargo clippy --workspace --all-targets --all-features --locked --offline -- -D warnings";
  scripts.dev-test.exec = "cargo test --workspace --all-features --locked --offline";
  scripts.dev-check.exec = "cargo check --workspace --all-targets --all-features --locked --offline";

  # Environment smoke only: entering or testing the shell does not build the app.
  enterTest = ''
    echo "Development environment smoke checks"
    cargo --version
    rustc --version
    pkg-config --modversion wayland-client xkbcommon cairo pango gdk-pixbuf-2.0 egl glesv2
    test "$NIX_NO_SELF_RPATH" = 1
  '';

  # Evaluation and parser checks only; this profile does not build Cookie Cutter.
  profiles.module-tests.module = { pkgs, ... }: {
    packages = [ pkgs.lua pkgs.mango ];
    scripts.dev-test-layer-rules.exec = "bash nix/tests/check-layer-rules.sh";
  };

  # Optional, pinned desktop fixtures. They never connect to the host session.
  profiles.native-tests.module = {
    env.LD_LIBRARY_PATH = pkgs.lib.makeLibraryPath [
      pkgs.libglvnd pkgs.wayland pkgs.libxkbcommon
    ];
    packages = with pkgs; [
      stdenv.cc dbus glib.bin grim wl-clipboard wayland-utils xorg-server xdotool xclip xauth xrandr
      sway-unwrapped swaybg niri mango labwc wayfire gnome-shell mutter gjs bubblewrap
      kdePackages.kwin kdePackages.plasma-workspace kdePackages.plasma-desktop
      kdePackages.kactivitymanagerd xdg-desktop-portal
      xdg-desktop-portal-gnome kdePackages.xdg-desktop-portal-kde
      (python3.withPackages (p: [ p.pillow p.dbus-next p.python-xlib ]))
    ];
    env.COOKIE_CUTTER_TEST_MESA = "${pkgs.mesa}";
    env.COOKIE_CUTTER_TEST_FONTCONFIG_FILE = pkgs.writeText "cookie-cutter-test-fonts.conf" ''
      <?xml version="1.0"?>
      <!DOCTYPE fontconfig SYSTEM "urn:fontconfig:fonts.dtd">
      <fontconfig>
        <dir>${pkgs.dejavu_fonts}/share/fonts/truetype</dir>
        <cachedir prefix="xdg">fontconfig</cachedir>
      </fontconfig>
    '';
    # MangoWC's isolated software test uses a virtual GPU, without host device
    # passthrough or changes to the running desktop or kernel.
    env.COOKIE_CUTTER_TEST_VM_QEMU = "${pkgs.qemu}/bin/qemu-system-x86_64";
    env.COOKIE_CUTTER_TEST_VM_KERNEL = "${pkgs.linuxPackages.kernel}";
    env.COOKIE_CUTTER_TEST_VM_MODULES = "${pkgs.linuxPackages.kernel.modules}";
    env.COOKIE_CUTTER_TEST_VM_KERNEL_VERSION = pkgs.linuxPackages.kernel.modDirVersion;
    env.COOKIE_CUTTER_TEST_VM_SHELL = "${pkgs.pkgsStatic.busybox}/bin/sh";
    env.COOKIE_CUTTER_TEST_VM_MOUNT = "${pkgs.util-linux}/bin/mount";
    env.COOKIE_CUTTER_TEST_VM_INSMOD = "${pkgs.kmod}/bin/insmod";
    env.COOKIE_CUTTER_TEST_VM_MODPROBE = "${pkgs.kmod}/bin/modprobe";
    env.COOKIE_CUTTER_TEST_PLASMA_DESKTOP = "${pkgs.kdePackages.plasma-desktop}";
    env.COOKIE_CUTTER_TEST_KACTIVITYMANAGERD = "${pkgs.kdePackages.kactivitymanagerd}/libexec/kactivitymanagerd";
    env.COOKIE_CUTTER_TEST_PORTAL = "${pkgs.xdg-desktop-portal}/libexec/xdg-desktop-portal";
    env.COOKIE_CUTTER_TEST_PORTAL_GNOME = "${pkgs.xdg-desktop-portal-gnome}/libexec/xdg-desktop-portal-gnome";
    env.COOKIE_CUTTER_TEST_PORTAL_KDE = "${pkgs.kdePackages.xdg-desktop-portal-kde}/libexec/xdg-desktop-portal-kde";
    env.COOKIE_CUTTER_TEST_PORTAL_GNOME_DATA = "${pkgs.xdg-desktop-portal-gnome}/share";
    env.COOKIE_CUTTER_TEST_PORTAL_KDE_DATA = "${pkgs.kdePackages.xdg-desktop-portal-kde}/share";
    scripts.dev-test-compositors.exec = ''
      set -euo pipefail
      bash tests/native/build-input.sh
      python3 tests/native/compositors.py "$@"
    '';
  };
}
