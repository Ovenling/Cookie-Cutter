%global debug_package %{nil}
# Avoid generating full Rust debug data that would be stripped from the RPM.
%global rustflags_debuginfo 0
Name:           cookie-cutter
Version:        %{upstream_version}
Release:        1%{?dist}
Summary:        X11 and Wayland screenshot capture and annotation tool
# MIT covers the application. The package also ships dependency code and assets.
License:        MIT AND Apache-2.0 AND BSD-2-Clause AND BSD-3-Clause AND ISC AND Unicode-3.0 AND Zlib AND OFL-1.1 AND Bitstream-Vera AND Ubuntu-font-1.0 AND LGPL-2.1-or-later
URL:            https://ovenl.ing/cookie-cutter/
Source0:        %{name}-%{version}.tar.gz
ExclusiveArch:  x86_64
BuildRequires:  gcc, pkgconf-pkg-config, desktop-file-utils
BuildRequires:  wayland-devel, libxkbcommon-devel, cairo-devel, cairo-gobject-devel, pango-devel
BuildRequires:  gdk-pixbuf2-devel, libglvnd-devel
Requires:       systemd, libwayland-client, libwayland-egl, libxkbcommon
Requires:       libglvnd-egl, libglvnd-gles
Recommends:     xdg-desktop-portal

%description
Capture, annotate, copy and save screenshots with a per-user background
service, an interactive editor, a command-line client and settings.

%prep
%setup -q

%build
CARGO_PROFILE_RELEASE_CODEGEN_UNITS=16 cargo build --frozen --release --workspace --all-features

%install
bash packaging/install-native.sh "%{buildroot}"

%check
CARGO_PROFILE_RELEASE_CODEGEN_UNITS=16 cargo test --frozen --release -p cookie-cutter-core --lib

%files
/usr/bin/cookie-cutter
/usr/bin/cookie-cutter-settings
/usr/libexec/cookie-cutter
/usr/lib/systemd/user/ing.ovenl.cookie_cutter.service
/usr/lib/systemd/user/graphical-session.target.wants/ing.ovenl.cookie_cutter.service
/usr/share/applications/ing.ovenl.cookie_cutter*.desktop
/usr/share/icons/hicolor/*/apps/ing.ovenl.cookie_cutter.png
/usr/share/gnome-shell/extensions/ing.ovenl.cookie_cutter
/usr/share/man/man1/cookie-cutter*.1*
/usr/share/bash-completion/completions/cookie-cutter
%doc /usr/share/doc/cookie-cutter
%license /usr/share/licenses/cookie-cutter
