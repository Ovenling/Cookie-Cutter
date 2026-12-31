#!/usr/bin/env bash
set -euo pipefail
cmp packaging/THIRD-PARTY-NOTICES.txt /usr/share/licenses/cookie-cutter/THIRD-PARTY-NOTICES.txt
cmp crates/cookie-cutter-daemon/src/window_targets/plasma-protocol/plasma-window-management.xml /usr/share/licenses/cookie-cutter/plasma-window-management.xml
unit=/usr/lib/systemd/user/ing.ovenl.cookie_cutter.service
test -f "$unit"
test "$unit" -ef /usr/lib/systemd/user/graphical-session.target.wants/ing.ovenl.cookie_cutter.service
grep -Fx 'ExecStart=/usr/libexec/cookie-cutter/cookie-cutterd' "$unit"
grep -Fx 'ExecReload=/usr/bin/cookie-cutter reload' "$unit"
for exe in /usr/bin/cookie-cutter{,-settings} /usr/libexec/cookie-cutter/{cookie-cutterd,cookie-cutter-editor,libcookie_cutter_gui.so}; do
    test -x "$exe"
    libraries=$(ldd "$exe")
    if grep -F 'not found' <<< "$libraries"; then exit 1; fi
done
desktop-file-validate /usr/share/applications/ing.ovenl.cookie_cutter*.desktop
extension=/usr/share/gnome-shell/extensions/ing.ovenl.cookie_cutter
test -s "$extension/extension.js"
uuid=$(python3 -c 'import json, sys; print(json.load(sys.stdin)["uuid"])' < "$extension/metadata.json")
test "$uuid" = "${extension##*/}"
test "$(cookie-cutter-settings --version)" = "Cookie Cutter Settings $1"
test "$(cookie-cutter --version)" = "Cookie Cutter $1"
cookie-cutter config check --file /usr/share/doc/cookie-cutter/config.example.toml
