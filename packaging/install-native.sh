#!/usr/bin/env bash
set -euo pipefail
usr=${1:?staging directory required}/usr
unit=$usr/lib/systemd/user
id=ing.ovenl.cookie_cutter
install -Dm755 target/release/{cookie-cutter,cookie-cutter-settings} -t "$usr/bin"
install -Dm755 target/release/{cookie-cutterd,cookie-cutter-editor,libcookie_cutter_gui.so} -t "$usr/libexec/cookie-cutter"
install -Dm644 "packaging/systemd/$id.service" "$unit/$id.service"
sed -i -e 's|^ExecStart=cookie-cutterd$|ExecStart=/usr/libexec/cookie-cutter/cookie-cutterd|' \
    -e 's|^ExecReload=cookie-cutter reload$|ExecReload=/usr/bin/cookie-cutter reload|' \
    -e '/^PartOf=graphical-session.target$/i DefaultDependencies=no\nBefore=shutdown.target\nConflicts=shutdown.target' \
    "$unit/$id.service"
install -d "$unit/graphical-session.target.wants"
ln -s "../$id.service" "$unit/graphical-session.target.wants/$id.service"
install -Dm644 packaging/desktop/"$id"{,.settings}.desktop -t "$usr/share/applications"
desktop-file-validate "$usr/share/applications/"*.desktop
for size in 16 24 32 48 64 128 256 512; do
    install -Dm644 "assets/icons/${size}x$size/cookie-cutter.png" \
        "$usr/share/icons/hicolor/${size}x$size/apps/$id.png"
done
install -Dm644 gnome/extension/{extension.js,metadata.json} \
    -t "$usr/share/gnome-shell/extensions/$id"
install -Dm644 packaging/man/{cookie-cutter,cookie-cutterd}.1 -t "$usr/share/man/man1"
install -Dm644 packaging/completions/cookie-cutter.bash "$usr/share/bash-completion/completions/cookie-cutter"
install -Dm644 examples/config.example.toml -t "$usr/share/doc/cookie-cutter"
licenses=$usr/share/licenses/cookie-cutter
install -Dm644 LICENSE -t "$licenses"
install -m644 crates/cookie-cutter-daemon/src/window_targets/plasma-protocol/plasma-window-management.xml -t "$licenses"
install -Dm644 packaging/THIRD-PARTY-NOTICES.txt "$licenses/THIRD-PARTY-NOTICES.txt"
install -m644 cargo-sources/ovenling-hotkeys-*/LICENSE "$licenses/ovenling-hotkeys-LICENSE"
install -m644 cargo-sources/ovenling-hotkeys-*/protocols/xx-hotkey-v1.xml "$licenses/xx-hotkey-v1.xml"
install -m644 crates/cookie-cutter-editor/assets/lucide/LICENSE "$licenses/lucide-LICENSE"
install -m644 crates/cookie-cutter-editor/assets/settings/LICENSE.txt "$licenses/inter-LICENSE"
install -m644 crates/cookie-cutter-daemon/src/window_targets/plasma-protocol/LGPL-2.1-or-later.txt \
    "$licenses/plasma-window-management-LICENSE"
