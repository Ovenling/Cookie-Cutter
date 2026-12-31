#!/usr/bin/env python3
"""Verify opt-in Pantry actions on an owned compositor with a recording mock CLI."""
import argparse
import json
import os
from pathlib import Path
import shutil
import signal
import struct
import subprocess
import sys
import tempfile
import time
import zlib

from geometry import center, widgets


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ["daemon", "cli", "sway", "input", "qr-fixture", "output"]:
        parser.add_argument("--" + name, required=True)
    parser.add_argument("--grim")
    args = parser.parse_args()
    report = Path(args.output).resolve()
    report.mkdir(parents=True, exist_ok=True)
    root = Path(tempfile.mkdtemp(prefix="cc-pantry-"))
    env = os.environ.copy()
    for key in ["DISPLAY", "WAYLAND_DISPLAY", "WAYLAND_SOCKET", "SWAYSOCK", "DBUS_SESSION_BUS_ADDRESS", "NOTIFY_SOCKET"]:
        env.pop(key, None)
    env.update(HOME=str(root), XDG_RUNTIME_DIR=str(root), XDG_CONFIG_HOME=str(root / "config"),
               XDG_CONFIG_DIRS=str(root / "system-config"), XDG_CACHE_HOME=str(root / "cache"),
               WLR_BACKENDS="headless", WLR_HEADLESS_OUTPUTS="1", WLR_RENDERER="pixman",
               WLR_LIBINPUT_NO_DEVICES="1", LIBGL_ALWAYS_SOFTWARE="1", GALLIUM_DRIVER="llvmpipe",
               COOKIE_CUTTER_PRIVATE_COMPOSITOR_TEST="1", COOKIE_CUTTER_TEST_UI_GEOMETRY="1")
    (root / "sway.conf").write_text("xwayland disable\nseat seat0 fallback true\noutput HEADLESS-1 mode 1280x720 bg #285078 solid_color\n")
    config = root / "config/ing.ovenl.cookie_cutter/config.toml"
    config.parent.mkdir(parents=True)
    config.write_text("schema_version = 1\n")
    mock = root / "renamed pantry"
    mock.write_text(f"#!{sys.executable}\n" + '''import json, sys
from pathlib import Path
root = Path(__file__).parent
if (root / "fail").exists():
    print("synthetic Pantry failure", file=sys.stderr)
    sys.exit(7)
payload = sys.stdin.buffer.read()
with (root / "calls.jsonl").open("a") as out:
    out.write(json.dumps({"args": sys.argv[1:], "bytes": len(payload)}) + "\\n")
if payload:
    (root / "received.png").write_bytes(payload)
''')
    mock.chmod(0o700)
    processes, logs = [], []

    def launch(command, tag, **kwargs):
        log = (report / f"{tag}.stderr").open("wb")
        logs.append(log)
        process = subprocess.Popen(command, env=env, stderr=log, start_new_session=True, **kwargs)
        processes.append(process)
        return process

    def wait(predicate, message):
        deadline = time.monotonic() + 15
        while time.monotonic() < deadline:
            value = predicate()
            if value:
                return value
            time.sleep(.03)
        raise TimeoutError(message)

    def cli(*command):
        return subprocess.check_output([args.cli, *command], env=env, stderr=subprocess.PIPE, timeout=15).decode()

    def calls():
        path = root / "calls.jsonl"
        return [json.loads(line) for line in path.read_text().splitlines()] if path.exists() else []

    try:
        launch([args.sway, "--unsupported-gpu", "--config", str(root / "sway.conf")], "sway", stdout=subprocess.DEVNULL)
        lock = wait(lambda: next(root.glob("wayland-*.lock"), None), "private compositor")
        env["WAYLAND_DISPLAY"] = lock.name.removesuffix(".lock")
        inputs = launch([args.input], "input", stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True)
        assert inputs.stdout.readline().strip() == "ready"
        daemon = launch([args.daemon], "daemon", stdout=subprocess.DEVNULL)
        log = report / "daemon.stderr"

        def ready():
            assert daemon.poll() is None, log.read_text()[-4000:]
            try:
                return json.loads(cli("status", "--json"))["state"] == "idle"
            except subprocess.CalledProcessError:
                return False

        wait(ready, "private daemon")

        def input_command(command):
            inputs.stdin.write(command + "\n")
            inputs.stdin.flush()
            assert inputs.stdout.readline().strip() == "ok"
            time.sleep(.06)

        def button(label):
            x, y = center(log, "HEADLESS-1", label)
            input_command(f"click {x} {y} 1280 720")

        def capture(tag):
            # The private compositor can bake its software cursor into captures.
            # Keep it at the same position for the Save/Send byte comparison.
            input_command("move 1270 710 1280 720")
            previous = log.read_text().count("Cookie Cutter egui ready")
            child = launch([args.cli, "capture", "--wait"], tag, stdout=subprocess.PIPE)
            wait(lambda: log.read_text().count("Cookie Cutter egui ready") > previous, "editor mapping")
            time.sleep(.15)
            return child

        disabled = capture("disabled")
        assert "Send to Pantry" not in widgets(log, "HEADLESS-1")
        button("Close")
        assert b"cancelled" in disabled.communicate(timeout=5)[0]
        assert not calls()

        config.write_text("schema_version = 1\n[pantry]\nenable = true\nshelf = 'work'\ncommand = " + json.dumps(str(mock)) + "\n")
        cli("reload")
        saved = capture("save")
        assert "Send to Pantry" in widgets(log, "HEADLESS-1")
        button("Save")
        assert b"saved" in saved.communicate(timeout=5)[0]
        assert not calls(), "Save unexpectedly sent to Pantry"
        saved_png, = (root / "Pictures/Screenshots").rglob("*.png")

        sending = capture("send")
        toolbar = widgets(log, "HEADLESS-1")
        assert abs(toolbar["panel"][2] - 10 - toolbar["Close"][2]) < 1.5
        for label in ["Copy", "Send to Pantry"]:
            assert toolbar[label][2] - toolbar[label][0] < 64
            assert abs(toolbar[label][1] - toolbar["Region"][1]) < 1
        if args.grim:
            subprocess.run([args.grim, str(report / "toolbar.png")], env=env, check=True)
        button("Send to Pantry")
        # No status polling or synthetic input may wake completion.
        assert b"sent to Pantry" in sending.communicate(timeout=10)[0]
        assert calls() == [{"args": ["--shelf=work", "add", "--background"], "bytes": (root / "received.png").stat().st_size}]
        shutil.copyfile(saved_png, report / "saved.png")
        shutil.copyfile(root / "received.png", report / "received.png")
        assert (root / "received.png").read_bytes() == saved_png.read_bytes(), "Pantry and Save pixels differ"

        (root / "fail").touch()
        retry = capture("retry")
        button("Send to Pantry")
        wait(lambda: (json.loads(cli("status", "--json")).get("last_error") or {}).get("code") == "pantry_unavailable", "recoverable Pantry failure")
        assert retry.poll() is None, "failed transfer closed the editor"
        (root / "fail").unlink()
        button("Send to Pantry")
        assert b"sent to Pantry" in retry.communicate(timeout=10)[0]
        assert len(calls()) == 2

        subprocess.run([args.qr_fixture, str(root), "1"], env=env, check=True)
        rgba = (root / "qr-source.rgba").read_bytes()
        def chunk(kind, data):
            return struct.pack("!I", len(data)) + kind + data + struct.pack("!I", zlib.crc32(kind + data))
        raw = b"".join(b"\0" + rgba[y*1280*4:(y+1)*1280*4] for y in range(720))
        image = root / "qr.png"
        image.write_bytes(b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack("!2I5B", 1280, 720, 8, 6, 0, 0, 0)) + chunk(b"IDAT", zlib.compress(raw)) + chunk(b"IEND", b""))
        previous = log.read_text().count("Cookie Cutter egui ready")
        cli("--file", str(image))
        wait(lambda: log.read_text().count("Cookie Cutter egui ready") > previous, "QR image editor")
        button("QR")
        top = round(widgets(log, "HEADLESS-1")["panel"][3]) + 24
        input_command(f"move 20 {top} 1280 720")
        input_command("button 1")
        input_command("move 1240 650 1280 720")
        input_command("button 0")
        original_qr = widgets(log, "HEADLESS-1", "Copy link")
        if args.grim:
            subprocess.run([args.grim, str(report / "qr-result.png")], env=env, check=True)
        button("Send to Pantry")
        sent = widgets(log, "HEADLESS-1", "Sent to Pantry")
        sent_at = time.monotonic()
        assert sent["Sent to Pantry"] == original_qr["Send to Pantry"]
        assert sent["QR result"] == original_qr["QR result"], "success grew the popup"
        if args.grim:
            subprocess.run([args.grim, str(report / "qr-sent.png")], env=env, check=True)
        wait(lambda: len(calls()) == 3, "QR transfer")
        assert calls()[-1] == {"args": ["--shelf=work", "add", "--background", "text", "--", "https://example.com/menu"], "bytes": 0}
        assert json.loads(cli("status", "--json"))["state"] == "editing"
        # Completion and expiration must repaint without keyboard/pointer input.
        def restored_qr():
            geometry = widgets(log, "HEADLESS-1")
            if "Sent to Pantry" not in geometry and geometry.get("Send to Pantry") == original_qr["Send to Pantry"]:
                return geometry
        restored = wait(restored_qr, "QR button feedback expiration")
        feedback_seconds = time.monotonic() - sent_at
        assert 2.7 < feedback_seconds < 3.7, feedback_seconds
        assert restored["QR result"] == original_qr["QR result"]
        assert "Sent to Pantry" not in restored
        button("Close")
        wait(ready, "editor closed")

        result = dict(disabled_button_hidden=True, enabled_button_visible=True, save_does_not_send=True,
                      screenshot_matches_save=True, completion_without_extra_input=True,
                      failed_transfer_retries=True, qr_sends_selected_text=True, qr_keeps_editor_open=True,
                      compact_right_aligned_actions=True, qr_feedback_seconds=round(feedback_seconds, 3),
                      qr_feedback_preserves_popup=True)
        (report / "result.json").write_text(json.dumps(result, indent=2) + "\n")
        print(json.dumps(result))
    finally:
        for process in reversed(processes):
            try:
                os.killpg(process.pid, signal.SIGTERM)
            except ProcessLookupError:
                pass
            try:
                process.wait(timeout=3)
            except subprocess.TimeoutExpired:
                os.killpg(process.pid, signal.SIGKILL)
                process.wait(timeout=3)
        for log in logs:
            log.close()
        shutil.rmtree(root)


if __name__ == "__main__":
    main()
