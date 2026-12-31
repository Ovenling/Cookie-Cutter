#!/usr/bin/env python3
"""Drag one region across outputs through the real editor on private Sway."""
import argparse
import json
import math
import os
from pathlib import Path
import select
import selectors
import shutil
import signal
import subprocess
import tempfile
import time


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("fixture", "sway", "input", "output"):
        parser.add_argument("--" + name, required=True)
    parser.add_argument("--grim", help="Optionally retain screenshots of each selection")
    parser.add_argument("--vertical", action="store_true")
    parser.add_argument("--mixed-scale", action="store_true")
    args = parser.parse_args()
    report = Path(args.output).resolve()
    report.mkdir(parents=True, exist_ok=True)
    runtime = Path(tempfile.mkdtemp(prefix="cc-cross-monitor-"))
    runtime.chmod(0o700)
    env = os.environ.copy()
    for key in ("DISPLAY", "WAYLAND_DISPLAY", "WAYLAND_SOCKET", "SWAYSOCK",
                "DBUS_SESSION_BUS_ADDRESS", "NOTIFY_SOCKET"):
        env.pop(key, None)
    env.update(XDG_RUNTIME_DIR=str(runtime), XDG_CONFIG_HOME=str(runtime / "config"),
               XDG_CACHE_HOME=str(runtime / "cache"), WLR_BACKENDS="headless",
               WLR_HEADLESS_OUTPUTS="3", WLR_RENDERER="pixman",
               WLR_LIBINPUT_NO_DEVICES="1", LIBGL_ALWAYS_SOFTWARE="1",
               GALLIUM_DRIVER="llvmpipe", COOKIE_CUTTER_PRIVATE_COMPOSITOR_TEST="1")
    scales = [1, 1.5, 1.25] if args.mixed_scale else [1, 1, 1]
    config = "xwayland disable\nseat seat0 fallback true\n"
    for i, scale in enumerate(scales):
        x, y = (0, (i - 1) * 720) if args.vertical else ((i - 1) * 1280, 0)
        config += (f"output HEADLESS-{i + 1} mode {round(1280 * scale)}x{round(720 * scale)} "
                   f"position {x} {y} scale {scale}\n")
    (runtime / "sway.conf").write_text(config)
    (report / "sway.conf").write_text(config)
    processes, logs = [], []

    def launch(command, tag, **kwargs):
        log = (report / f"{tag}.stderr").open("wb")
        logs.append(log)
        child = subprocess.Popen(command, env=env, stderr=log, start_new_session=True, **kwargs)
        processes.append(child)
        return child

    try:
        sway = launch([args.sway, "--unsupported-gpu", "--config", str(runtime / "sway.conf")],
                      "sway", stdout=subprocess.DEVNULL)
        deadline = time.monotonic() + 10
        while not list(runtime.glob("wayland-*.lock")):
            assert sway.poll() is None, (report / "sway.stderr").read_text()
            if time.monotonic() > deadline:
                raise TimeoutError("private compositor startup")
            time.sleep(.02)
        env["WAYLAND_DISPLAY"] = next(runtime.glob("wayland-*.lock")).name.removesuffix(".lock")
        inputs = launch([args.input], "input", stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True)
        assert select.select([inputs.stdout], [], [], 10)[0], "input startup timed out"
        assert inputs.stdout.readline().strip() == "ready"
        fixture = launch([args.fixture, str(report)], "fixture", stdin=subprocess.DEVNULL,
                         stdout=subprocess.PIPE, bufsize=0)
        selector = selectors.DefaultSelector()
        selector.register(fixture.stdout, selectors.EVENT_READ)
        buffer = bytearray()

        def until(kind):
            for _ in range(100):
                while b"\n" not in buffer:
                    if not selector.select(20):
                        raise TimeoutError("fixture response")
                    data = os.read(fixture.stdout.fileno(), 65536)
                    assert data, "fixture exited; see fixture.stderr"
                    buffer.extend(data)
                line, _, tail = buffer.partition(b"\n")
                buffer[:] = tail
                with (report / "events.jsonl").open("ab") as log:
                    log.write(line + b"\n")
                event = json.loads(line)
                if event["kind"] == kind:
                    return event
            raise AssertionError("expected " + kind)

        def command(value):
            inputs.stdin.write(value + "\n")
            inputs.stdin.flush()
            assert select.select([inputs.stdout], [], [], 10)[0], "input command timed out"
            assert inputs.stdout.readline().strip() == "ok"
            time.sleep(.12)

        def point(along, across):
            # Coordinates are relative to the output layout's negative origin.
            x, y = (across, along) if args.vertical else (along, across)
            width, height = (1280, 2160) if args.vertical else (3840, 720)
            command(f"move {x} {y} {width} {height}")

        def drag(start, end):
            point(*start)
            command("button 1")
            point(*end)
            command("button 0")

        seam = 720 if args.vertical else 1280
        results = []

        def export(label, origin, along, across, last=False):
            if args.grim:
                subprocess.run([args.grim, "-s", "1", str(report / f"{label}.png")],
                               env=env, check=True, timeout=10)
            command("key 28 0")  # Enter copies through the canonical exporter.
            event = until("finalize")
            output_indices = [0] if label == "move" else [0, 1]
            export_scale = max(scales[i] for i in output_indices)
            width, height = (across, along) if args.vertical else (along, across)
            x, y = (300, origin) if args.vertical else (origin, 300)
            bounds = {"min": {"x": x, "y": y}, "max": {"x": x + width, "y": y + height}}
            assert all(math.isclose(event["bounds"][edge][axis], bounds[edge][axis],
                                    rel_tol=0, abs_tol=1e-6)
                       for edge in ("min", "max") for axis in ("x", "y")), (label, event["bounds"], bounds)
            # Export covers the retained bounds on an outward-rounded pixel
            # grid, including subpixel roundoff from a resize transform.
            expected = [math.ceil(event["bounds"]["max"][axis] * export_scale)
                        - math.floor(event["bounds"]["min"][axis] * export_scale)
                        for axis in ("x", "y")]
            actual = [event["width"], event["height"]]
            assert actual == expected, (label, actual, expected)
            assert sorted(event["outputs"]) == [f"HEADLESS-{i + 1}" for i in output_indices], event
            results.append({"gesture": label, "dimensions": actual, "bounds": event["bounds"]})
            if not last:
                until("failed")  # The fixture retains edits for the next gesture.

        assert until("mapped")["outputs"] == 3
        drag((seam - 180, 300), (seam + 220, 500))
        export("forward", -180, 400, 200)
        command("key 44 4")  # Ctrl+Z removes the first region.
        drag((seam + 320, 550), (seam - 280, 300))
        export("reverse", -280, 600, 250)
        # Move the selection through the seam, then extend its far edge back
        # across it. Both operations use the originating surface's pointer grab.
        # End far enough from the bottom of the first output that the fixture's
        # synthetic-failure notice cannot cover the vertical resize handle.
        drag((seam + 200, 425), (seam - 220, 425))
        export("move", -700, 600, 250)
        drag((seam - 100, 425), (seam + 180, 425))
        export("resize", -700, 880, 250, last=True)
        finished = until("finished")
        assert finished["regions"] == 1 and finished["objects"] == 0, finished
        assert finished["unmap_confirmed"], finished
        assert until("released")["image_bytes"] == 0
        fixture.wait(timeout=5)
        assert fixture.returncode == 0
        result = {"vertical": args.vertical, "scales": scales, "gestures": results,
                  "single_region": True, "unmap_confirmed": True}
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
        shutil.rmtree(runtime)


if __name__ == "__main__":
    main()
