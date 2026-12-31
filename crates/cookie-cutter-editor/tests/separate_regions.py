#!/usr/bin/env python3
"""Verify grouped Save/Pin/Pantry outputs through the real daemon on private Sway."""
import argparse
import json
import os
from pathlib import Path
import shutil
import signal
import socket
import uuid
import struct
import subprocess
import sys
import tempfile
import time
import tomllib

from geometry import center, widgets


def dimensions(path):
    data = path.read_bytes()
    assert data[:8] == b"\x89PNG\r\n\x1a\n"
    return struct.unpack("!II", data[16:24])


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ["daemon", "cli", "sway", "input", "grim", "output"]:
        parser.add_argument("--" + name, required=True)
    parser.add_argument("--settings")
    parser.add_argument("--options-only", action="store_true")
    args = parser.parse_args()
    if args.options_only and not args.settings:
        parser.error("--options-only requires --settings")
    report = Path(args.output).resolve()
    report.mkdir(parents=True, exist_ok=True)
    root = Path(tempfile.mkdtemp(prefix="cc-separate-regions-"))
    root.chmod(0o700)
    env = os.environ.copy()
    for key in ["DISPLAY", "WAYLAND_DISPLAY", "WAYLAND_SOCKET", "SWAYSOCK", "DBUS_SESSION_BUS_ADDRESS", "NOTIFY_SOCKET"]:
        env.pop(key, None)
    env.update(HOME=str(root), XDG_RUNTIME_DIR=str(root), XDG_CONFIG_HOME=str(root / "config"),
               XDG_CONFIG_DIRS=str(root / "system-config"), XDG_CACHE_HOME=str(root / "cache"),
               WLR_BACKENDS="headless", WLR_HEADLESS_OUTPUTS="1", WLR_RENDERER="pixman",
               WLR_LIBINPUT_NO_DEVICES="1", LIBGL_ALWAYS_SOFTWARE="1", GALLIUM_DRIVER="llvmpipe",
               COOKIE_CUTTER_PRIVATE_COMPOSITOR_TEST="1", COOKIE_CUTTER_TEST_UI_GEOMETRY="1")
    (root / "sway.conf").write_text("xwayland disable\nseat seat0 fallback true\noutput HEADLESS-1 mode 1280x720 bg #285078 solid_color\n")
    mock = root / "pantry-mock"
    mock.write_text(f"#!{sys.executable}\n" + '''import json, struct, sys, time
from pathlib import Path
root = Path(__file__).parent
calls = root / "calls.jsonl"
index = len(calls.read_text().splitlines()) + 1 if calls.exists() else 1
payload = sys.stdin.buffer.read()
with calls.open("a") as out:
    out.write(json.dumps({"index":index, "dimensions":struct.unpack("!II", payload[16:24]), "args":sys.argv[1:]}) + "\\n")
if (root / "fail-at").exists() and index == int((root / "fail-at").read_text()):
    sys.exit(7)
(root / f"received-{index}.png").write_bytes(payload)
if (root / "delay").exists(): time.sleep(1)
''')
    mock.chmod(0o700)
    pin_root = root / "rolling-pin-fixture"
    pin_root.mkdir()
    pin_mock = pin_root / "rolling pin"
    pin_mock.write_text(f"#!{sys.executable}\n" + '''import json, os, stat, struct, sys, uuid
from pathlib import Path
root = Path(__file__).parent
if sys.argv[1:2] == ["close"]:
    assert len(sys.argv) == 3
    uuid.UUID(sys.argv[2])
    with (root / "closed.jsonl").open("a") as out:
        out.write(json.dumps({"pin_id": sys.argv[2]}) + "\\n")
    sys.exit(0)
assert sys.argv[2:5] == ["--json", "--output", "HEADLESS-1"], sys.argv
assert sys.argv[5::2] == ["--x", "--y"], sys.argv
position = [float(sys.argv[6]), float(sys.argv[8])]
image = Path(sys.argv[1])
assert image.is_absolute() and image.is_file(), "expected a staged image file"
metadata = image.lstat()
assert stat.S_ISREG(metadata.st_mode) and stat.S_IMODE(metadata.st_mode) == 0o600
assert metadata.st_uid == os.getuid(), "staged image is not user-owned"
payload = image.read_bytes()
assert payload[:8] == b"\\x89PNG\\r\\n\\x1a\\n" and payload[-8:-4] == b"IEND", "incomplete PNG"
calls = root / "calls.jsonl"
index = len(calls.read_text().splitlines()) + 1 if calls.exists() else 1
assert position == ([100.0, 300.0] if index % 2 else [700.0, 300.0]), position
pin_id = str(uuid.UUID(int=index))
with calls.open("a") as out:
    out.write(json.dumps({"index": index, "dimensions": struct.unpack("!II", payload[16:24]), "args": sys.argv[1:], "pin_id": pin_id, "path": str(image)}) + "\\n")
if (root / "fail-at").exists() and index == int((root / "fail-at").read_text()):
    print("synthetic Rolling Pin failure", file=sys.stderr)
    sys.exit(7)
(root / f"received-{index}.png").write_bytes(payload)
print(json.dumps({"pin_id": pin_id}))
''')
    pin_mock.chmod(0o700)
    config = root / "config/ing.ovenl.cookie_cutter/config.toml"
    config.parent.mkdir(parents=True)

    def configure(separate_region_actions=None):
        text = "schema_version = 1\n[capture]\nselect_all_screens_by_default = false\neasy_window_selection = false\neasy_window_section_selection = false\ninclude_rolling_pin = true\n[save]\nfilename = 'Separate.png'\n[pantry]\nenable = true\ncommand = " + json.dumps(str(mock)) + "\n[rolling_pin]\nenable = true\ncommand = " + json.dumps(str(pin_mock)) + "\n"
        if separate_region_actions is not None:
            text += "[editor]\nseparate_region_actions = " + str(separate_region_actions).lower() + "\n"
        config.write_text(text)

    configure()
    processes, logs = [], []

    def launch(command, tag, **kwargs):
        log = (report / f"{tag}.stderr").open("wb")
        logs.append(log)
        process = subprocess.Popen(command, env=env, stderr=log, start_new_session=True, **kwargs)
        processes.append(process)
        return process

    def wait(predicate, message):
        deadline = time.monotonic() + 20
        while time.monotonic() < deadline:
            value = predicate()
            if value:
                return value
            time.sleep(.03)
        raise TimeoutError(message)

    def cli(*command):
        return subprocess.check_output([args.cli, *command], env=env, stderr=subprocess.PIPE, timeout=15).decode()

    def status():
        # Read the private test daemon directly: CLI intentionally sanitizes error text.
        request = json.dumps(dict(protocol=2, request_id=str(uuid.uuid4()), method="daemon.status", params={})).encode()
        with socket.socket(socket.AF_UNIX) as connection:
            connection.settimeout(10)
            connection.connect(str(root / "ing.ovenl.cookie_cutter/control.sock"))
            connection.sendall(struct.pack("!I", len(request)) + request)
            with connection.makefile("rb") as stream:
                length, = struct.unpack("!I", stream.read(4))
                return json.loads(stream.read(length))["result"]

    def calls():
        path = root / "calls.jsonl"
        return [json.loads(line) for line in path.read_text().splitlines()] if path.exists() else []

    def pin_calls():
        path = pin_root / "calls.jsonl"
        return [json.loads(line) for line in path.read_text().splitlines()] if path.exists() else []

    try:
        launch([args.sway, "--unsupported-gpu", "--config", str(root / "sway.conf")], "sway", stdout=subprocess.DEVNULL)
        lock = wait(lambda: next(root.glob("wayland-*.lock"), None), "private compositor")
        env["WAYLAND_DISPLAY"] = lock.name.removesuffix(".lock")
        env["SWAYSOCK"] = str(wait(lambda: next(root.glob("sway-ipc.*.sock"), None), "private Sway socket"))
        env["PATH"] = str(Path(args.cli).parent) + os.pathsep + env.get("PATH", "")
        inputs = launch([args.input], "input", stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True)
        assert inputs.stdout.readline().strip() == "ready"
        daemon = launch([args.daemon], "daemon", stdout=subprocess.DEVNULL)
        log = report / "daemon.stderr"

        def ready():
            assert daemon.poll() is None, log.read_text()[-4000:]
            try:
                return status()["state"] == "idle"
            except (subprocess.CalledProcessError, OSError):
                return False

        wait(ready, "private daemon")

        def input_command(command):
            inputs.stdin.write(command + "\n")
            inputs.stdin.flush()
            assert inputs.stdout.readline().strip() == "ok"
            time.sleep(.06)

        def button(label):
            x, y = center(log, "HEADLESS-1", label)
            input_command(f"move {x} {y} 1280 720")
            input_command("button 1")
            input_command("button 0")

        def drag(x, y, end_x, end_y):
            input_command(f"move {x} {y} 1280 720")
            input_command("button 1")
            input_command(f"move {end_x} {end_y} 1280 720")
            input_command("button 0")

        def screenshot(name):
            subprocess.run([args.grim, str(report / (name + ".png"))], env=env, check=True)

        def start_capture(tag):
            input_command("move 1270 710 1280 720")
            previous = log.read_text().count("Cookie Cutter egui ready")
            child = launch([args.cli, "capture", "--wait"], tag, stdout=subprocess.PIPE)
            wait(lambda: log.read_text().count("Cookie Cutter egui ready") > previous, "editor mapping")
            time.sleep(.15)
            return child

        def capture(tag):
            child = start_capture(tag)
            # Second drag starts outside the first region, then overlaps it.
            drag(100, 300, 300, 450)
            drag(400, 500, 250, 350)
            drag(700, 300, 850, 400)
            return child

        if args.options_only:
            def actions(expected):
                wait(lambda: ("Pin menu" in widgets(log, "HEADLESS-1")) == expected, "conditional Pin menu")
                assert ("Send to Pantry menu" in widgets(log, "HEADLESS-1")) == expected
                button("Save menu")
                geometry = widgets(log, "HEADLESS-1", "Save as...")
                assert ("Save regions separately" in geometry) == expected
                button("Save menu")

            selecting = start_capture("visibility")
            actions(False)
            drag(100, 300, 300, 450)
            actions(False)
            drag(400, 500, 250, 350)
            actions(False)
            drag(700, 300, 850, 400)
            actions(True)
            input_command("key 44 4")  # Ctrl+Z removes the disjoint region.
            actions(False)
            input_command("key 44 5")  # Ctrl+Shift+Z restores it.
            actions(True)
            screenshot("conditional-actions")
            button("Close")
            assert b"cancelled" in selecting.communicate(timeout=10)[0]

            configure(separate_region_actions=False)
            cli("reload")
            disabled = capture("toml-disabled")
            actions(False)
            screenshot("disabled-actions")
            button("Close")
            assert b"cancelled" in disabled.communicate(timeout=10)[0]

            configure()
            managed = config.with_name("config.nix.toml")
            managed.write_text("schema_version = 1\n[editor]\nseparate_region_actions = false\n")
            cli("reload")
            disabled = capture("managed-disabled")
            actions(False)
            button("Close")
            assert b"cancelled" in disabled.communicate(timeout=10)[0]

            def settings_toggle(value):
                settings = launch([args.settings], f"settings-{value}", stdout=subprocess.DEVNULL)
                settings_log = report / f"settings-{value}.stderr"
                widgets(settings_log, "settings", "Editor")
                swaymsg = str(Path(args.sway).with_name("swaymsg"))
                def window():
                    tree = json.loads(subprocess.check_output([swaymsg, "-t", "get_tree", "-r"], env=env))
                    def find(node):
                        if node.get("app_id") == "ing.ovenl.cookie_cutter.settings":
                            return node["rect"]
                        for child in node.get("nodes", []) + node.get("floating_nodes", []):
                            found = find(child)
                            if found:
                                return found
                    return find(tree)

                wait(window, "mapped settings window")
                subprocess.run([swaymsg, '[app_id="ing.ovenl.cookie_cutter.settings"] floating enable, resize set 1200 660, move position 40 20'], env=env, check=True, stdout=subprocess.DEVNULL)

                def settings_button(label):
                    x, y = center(settings_log, "settings", label)
                    origin = window()
                    input_command(f"move {x + origin['x']} {y + origin['y']} 1280 720")
                    input_command("button 1")
                    input_command("button 0")

                time.sleep(.2)
                settings_button("Editor")
                for _ in range(20):
                    geometry = widgets(settings_log, "settings", "Separate region actions")
                    rect = geometry["Separate region actions"]
                    if rect[1] > geometry["Category sidebar"][1] + 8 and rect[3] < geometry["Settings footer"][1] - 8:
                        break
                    origin = window()
                    input_command(f"move {origin['x'] + origin['width']//2} {origin['y'] + origin['height']//2} 1280 720")
                    input_command(f"scroll {round((rect[1] + rect[3])/2 - origin['height']/2)}")
                else:
                    raise AssertionError("setting did not scroll into view")
                settings_button("Separate region actions")
                screenshot(f"settings-{value}")
                settings_button("Apply settings")
                wait(lambda: tomllib.loads(config.read_text()).get("editor", {}).get("separate_region_actions") is value, "GUI setting persistence")
                input_command("key 1 0")  # Escape closes settings.
                settings.wait(timeout=10)
                cli("reload")

            # The GUI enables a writable override above the disabled Nix-managed value.
            settings_toggle(True)
            enabled = capture("gui-enabled")
            actions(True)
            button("Save menu")
            button("Save regions separately")
            assert b"saved" in enabled.communicate(timeout=15)[0]
            assert len(list((root / "Pictures/Screenshots").rglob("*.png"))) == 2
            settings_toggle(False)
            disabled = capture("gui-disabled")
            actions(False)
            button("Close")
            assert b"cancelled" in disabled.communicate(timeout=10)[0]
            result = dict(zero_one_and_overlapping_groups_hidden=True,
                          independent_groups_visible=True, undo_redo_updates_visibility=True,
                          toml_disables_actions=True, managed_toml_disables_actions=True,
                          gui_override_enables_actions=True, gui_disables_actions=True,
                          gui_enabled_separate_save_works=True)
            (report / "result.json").write_text(json.dumps(result, indent=2) + "\n")
            print(json.dumps(result))
            return

        saved = capture("save")
        for title, label in [("Save", "Save regions separately"), ("Pin", "Pin regions separately"),
                             ("Send to Pantry", "Send regions separately to Pantry")]:
            button(title + " menu")
            widgets(log, "HEADLESS-1", label)
            screenshot(title.lower().replace(" ", "-") + "-menu")
            button(title + " menu")  # Toggle closed without invoking the editor Close shortcut.
        button("Save menu")
        button("Save regions separately")
        assert b"saved" in saved.communicate(timeout=15)[0]
        files = sorted((root / "Pictures/Screenshots").rglob("*.png"))
        assert len(files) == 2, files
        assert sorted(dimensions(path) for path in files) == [(150, 100), (300, 200)]
        assert all(len(path.relative_to(root / "Pictures/Screenshots").parts) == 4 for path in files)
        for index, path in enumerate(files):
            shutil.copyfile(path, report / f"saved-{index}.png")

        # Repeating a batch preserves existing files and resolves name collisions.
        repeated = capture("save-again")
        button("Save menu")
        button("Save regions separately")
        assert b"saved" in repeated.communicate(timeout=15)[0]
        assert len(list((root / "Pictures/Screenshots").rglob("*.png"))) == 4

        sending = capture("send")
        button("Send to Pantry menu")
        button("Send regions separately to Pantry")
        assert b"sent to Pantry" in sending.communicate(timeout=15)[0]
        assert [entry["dimensions"] for entry in calls()] == [[300, 200], [150, 100]], calls()
        saved_by_size = {dimensions(path): path.read_bytes() for path in files}
        assert (root / "received-1.png").read_bytes() == saved_by_size[(300, 200)]
        assert (root / "received-2.png").read_bytes() == saved_by_size[(150, 100)]

        (root / "fail-at").write_text("4")
        failing = capture("partial-failure")
        button("Send to Pantry menu")
        button("Send regions separately to Pantry")
        wait(lambda: "1 of 2 region images completed" in (status().get("last_error") or {}).get("message", ""), "partial failure report")
        time.sleep(.3)
        assert failing.poll() is None
        assert len(calls()) == 4, "successful transfers were automatically repeated"
        screenshot("partial-failure")
        button("Close")
        assert b"cancelled" in failing.communicate(timeout=10)[0]

        pinning = capture("pin")
        button("Pin menu")
        button("Pin regions separately")
        pin_output = pinning.communicate(timeout=15)[0]
        assert b"pinned" in pin_output and str(uuid.UUID(int=2)).encode() in pin_output, pin_output
        assert [entry["dimensions"] for entry in pin_calls()] == [[300, 200], [150, 100]], pin_calls()
        assert all(not Path(entry["path"]).exists() for entry in pin_calls()), "successful transfer leaked staged image"
        for index, size in [(1, (300, 200)), (2, (150, 100))]:
            path = pin_root / f"received-{index}.png"
            assert path.read_bytes() == saved_by_size[size], "Rolling Pin and Save pixels differ"
            shutil.copyfile(path, report / f"pin-export-{index}.png")

        # Rolling Pin enforces its own limits. Cookie Cutter reports a rejected
        # item without repeating earlier successful transfers automatically.
        (pin_root / "fail-at").write_text("4")
        pin_retry = capture("pin-partial-failure")
        button("Pin menu")
        button("Pin regions separately")
        wait(lambda: "1 of 2 region images completed" in (status().get("last_error") or {}).get("message", ""), "Rolling Pin partial failure report")
        time.sleep(.3)
        assert status()["state"] == "editing" and pin_retry.poll() is None
        assert len(pin_calls()) == 4, "successful pin transfers were automatically repeated"
        assert all(not Path(entry["path"]).exists() for entry in pin_calls()), "failed transfer leaked staged image"
        assert (pin_root / "received-3.png").exists() and not (pin_root / "received-4.png").exists()
        screenshot("pin-partial-failure")
        (pin_root / "fail-at").unlink()
        button("Pin menu")
        button("Pin regions separately")
        retry_output = pin_retry.communicate(timeout=15)[0]
        assert b"pinned" in retry_output and str(uuid.UUID(int=6)).encode() in retry_output, retry_output
        assert [entry["dimensions"] for entry in pin_calls()] == [[300, 200], [150, 100]] * 3
        assert (pin_root / "received-3.png").read_bytes() == (pin_root / "received-5.png").read_bytes()
        assert (pin_root / "received-6.png").read_bytes() == saved_by_size[(150, 100)]
        assert not (pin_root / "closed.jsonl").exists(), "accepted external pins were closed"
        assert all(not Path(entry["path"]).exists() for entry in pin_calls()), "retry leaked staged image"

        (root / "delay").touch()
        cancelled = capture("cancel")
        button("Send to Pantry menu")
        button("Send regions separately to Pantry")
        wait(lambda: len(calls()) == 5, "first cancellation-test item")
        input_command("key 1 0")
        assert b"cancelled" in cancelled.communicate(timeout=15)[0]
        assert len(calls()) == 5, "a second item started after cancellation"

        result = dict(overlapping_regions_merged=True, disjoint_regions_separated=True,
                      menu_screenshots=True, dated_save_folders=True, collision_safe=True,
                      save_pantry_byte_parity=True, save_rolling_pin_byte_parity=True,
                      external_pin_batch_exports=True, external_pin_global_positions=True, external_pin_ids_reported=True,
                      pin_partial_failure_count=True, pin_failure_keeps_editor_open=True,
                      pin_no_automatic_retry=True, explicit_pin_retry_repeats_full_batch=True,
                      pin_transfer_files_private_and_cleaned=True,
                      partial_failure_count=True, no_automatic_retry=True,
                      cancellation_stops_remaining_items=True)
        (report / "rolling-pin-calls.json").write_text(json.dumps(pin_calls(), indent=2) + "\n")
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
