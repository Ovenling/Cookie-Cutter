"""Private X11 end-to-end test. Takes an optional binary directory."""
import io
import json
import os
from pathlib import Path
import secrets
import sys
from tempfile import TemporaryDirectory

from PIL import Image
from session import PROJECT, Session


def check(session, binaries):
    s = session
    s.env.update(XDG_SESSION_TYPE="x11", QT_QPA_PLATFORM="xcb", GDK_BACKEND="x11",
                 DISPLAY=f":{300 + secrets.randbelow(30000)}", XAUTHORITY=str(s.root / "auth"))
    s.start_bus()
    Path(s.env["XAUTHORITY"]).touch(mode=0o600)
    s.run(["xauth", "add", s.env["DISPLAY"], ".", secrets.token_hex(16)], check=True)
    server = s.launch(["Xvfb", s.env["DISPLAY"], "-screen", "0", "1280x800x24",
                       "-auth", s.env["XAUTHORITY"], "-nolisten", "tcp", "-noreset"], "server")
    s.critical.append(server)
    s.wait(lambda: s.run(["xrandr", "-q"]).returncode == 0, "Xvfb failed to start")
    for name, offset, output in [("LEFT", 0, "screen"), ("RIGHT", 640, "none")]:
        s.run(["xrandr", "--setmonitor", name, f"640/170x800/200+{offset}+0", output], check=True)
    assert b"Monitors: 2" in s.run(["xrandr", "--listmonitors"], check=True).stdout
    config = s.root / "config/ing.ovenl.cookie_cutter/config.toml"
    config.parent.mkdir()
    config.write_text('schema_version = 1\n[capture]\nselect_all_screens_by_default = false\n'
                      '[global_shortcuts]\ncapture=["PrintScreen"]\n')
    cli = str(binaries / "cookie-cutter")

    def status():
        p = s.run([cli, "status", "--json"])
        return json.loads(p.stdout) if not p.returncode else {}

    def state(name):
        s.wait(lambda: status().get("state") == name, f"expected {name}")

    def input_event(*args):
        return s.run(["xdotool", *map(str, args)], check=True).stdout

    # Access only this authenticated X server, even when launched under Wayland.
    from Xlib import display
    os.environ["XAUTHORITY"] = s.env["XAUTHORITY"]
    x = display.Display(s.env["DISPLAY"])
    root = x.screen().root
    colors = [(40, 80, 120), (128, 64, 16)]
    for i, (r, g, b) in enumerate(colors):
        gc = root.create_gc(foreground=(r << 16) | (g << 8) | b)
        root.fill_rectangle(gc, 640 * i, 0, 640, 800)
    x.sync()
    daemon = s.launch([str(binaries / "cookie-cutterd")], "daemon")
    s.critical.append(daemon)
    state("idle")
    initial = status()
    assert initial["backend"]["selected"] == "x11" and initial["clipboard_service"]["usable"]
    assert initial["capture_hotkeys"] == 1
    input_event("keydown", "Print", "sleep", ".2", "keyup", "Print")
    state("editing")
    windows = [w for w in root.query_tree().children if w.get_wm_name() == "Cookie Cutter"]
    bounds = sorted((g.x, g.y, g.width, g.height) for g in (w.get_geometry() for w in windows))
    assert bounds == [(0, 0, 640, 800), (640, 0, 640, 800)], bounds
    input_event("mousemove", 770, 334, "sleep", ".05", "mousedown", 1, "sleep", ".05",
                "mousemove", 990, 580, "sleep", ".1", "mouseup", 1, "sleep", ".1", "key", "Return")
    state("idle")
    png = s.run(["xclip", "-selection", "clipboard", "-target", "image/png", "-out"], check=True)
    with Image.open(io.BytesIO(png.stdout)) as image:
        assert image.size == (220, 246), image.size
        assert image.convert("RGB").getpixel((110, 110)) == colors[1]
    s.run([cli, "capture", "--no-notifications"], check=True)
    state("editing")
    input_event("key", "Escape")
    state("idle")
    settings = s.launch([str(binaries / "cookie-cutter-settings")], "settings")
    window = s.wait(lambda: next((w for w in root.query_tree().children
                                  if w.get_wm_name() == "Cookie Cutter Settings" and
                                  w.get_attributes().map_state == 2), None), "missing settings")
    input_event("windowsize", window.id, 920, 650, "windowfocus", window.id)
    s.wait(lambda: '"Shortcuts":' in (s.report / "settings.log").read_text(), "missing settings UI")
    input_event("key", "Escape")
    assert settings.wait(timeout=6) == 0
    x.close()
    print("X11 hotkey, two outputs, PNG selection, clipboard, cancellation and settings passed")


if __name__ == "__main__":
    with TemporaryDirectory(dir="/tmp", prefix="cookie-cutter-native-comp-") as tmp:
        root = Path(tmp)
        session = Session(root, root, None)
        try:
            check(session, Path(sys.argv[1]).resolve() if len(sys.argv) > 1 else PROJECT / "target/debug")
        except Exception:
            for path in root.glob("*.log"):
                print(path.name, path.read_text(errors="replace")[-1000:], file=sys.stderr)
            raise
        finally:
            session.close()
