#!/usr/bin/env python3
"""Native highlight acceptance on an owned, generated three-output compositor."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import selectors
import shutil
import signal
import subprocess
import tempfile
import time

from geometry import center, widgets


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ['fixture', 'sway', 'wtype', 'pointer', 'output', 'grim', 'magick']:
        parser.add_argument('--' + name, required=True)
    parser.add_argument('--scale', type=float, default=1.)
    args = parser.parse_args()
    report = Path(args.output).resolve()
    report.mkdir(parents=True, exist_ok=True)
    for stale in ["result.json", "events.jsonl"]:
        (report/stale).unlink(missing_ok=True)
    runtime = Path(tempfile.mkdtemp(prefix='cookie-cutter-highlights-private-'))
    runtime.chmod(0o700)
    config = runtime / 'sway.conf'
    config.write_text('xwayland disable\nseat seat0 fallback true\n' + ''.join(
        f'output HEADLESS-{i+1} mode {round(1280*args.scale)}x{round(720*args.scale)} position {i*1280} 0 scale {args.scale}\n'
        for i in range(3)))
    env = os.environ.copy()
    for name in ['DISPLAY', 'WAYLAND_DISPLAY', 'WAYLAND_SOCKET', 'SWAYSOCK', 'DBUS_SESSION_BUS_ADDRESS']:
        env.pop(name, None)
    env.update(XDG_RUNTIME_DIR=str(runtime), XDG_CONFIG_HOME=str(runtime/'config'),
               XDG_CACHE_HOME=str(runtime/'cache'), WLR_BACKENDS='headless', WLR_HEADLESS_OUTPUTS='3',
               WLR_RENDERER='pixman', WLR_LIBINPUT_NO_DEVICES='1', LIBGL_ALWAYS_SOFTWARE='1',
               GALLIUM_DRIVER='llvmpipe', COOKIE_CUTTER_PRIVATE_COMPOSITOR_TEST='1',
               COOKIE_CUTTER_TEST_UI_GEOMETRY='1')
    processes, logs = [], []
    preview_failures = []

    def launch(command, tag, **kw):
        log = (report / f'{tag}.stderr').open('wb')
        logs.append(log)
        process = subprocess.Popen(command, env=env, stderr=log, start_new_session=True, **kw)
        processes.append(process)
        return process

    try:
        sway = launch([args.sway, '--unsupported-gpu', '--config', str(config)], 'sway', stdout=subprocess.DEVNULL)
        deadline = time.monotonic() + 10
        while not list(runtime.glob('wayland-*.lock')):
            assert sway.poll() is None, 'private compositor stopped'
            if time.monotonic() > deadline:
                raise TimeoutError('private compositor')
            time.sleep(.02)
        env['WAYLAND_DISPLAY'] = next(runtime.glob('wayland-*.lock')).name.removesuffix('.lock')
        launch([args.wtype, '-s', '240000'], 'keyboard', stdout=subprocess.DEVNULL)
        pointer = launch([args.pointer, '3840', '720'], 'pointer', stdin=subprocess.PIPE, stdout=subprocess.DEVNULL)
        time.sleep(.15)
        fixture = launch([args.fixture, str(report), '6'], 'fixture', stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, bufsize=0)
        selector = selectors.DefaultSelector()
        selector.register(fixture.stdout, selectors.EVENT_READ)
        buffer = bytearray()

        def until(kind):
            for _ in range(100):
                while b'\n' not in buffer:
                    if not selector.select(60):
                        raise TimeoutError('fixture event ' + kind)
                    data = os.read(fixture.stdout.fileno(), 65536)
                    if not data:
                        raise RuntimeError('fixture exited; see fixture.stderr')
                    buffer.extend(data)
                line, _, tail = buffer.partition(b'\n')
                buffer[:] = tail
                with (report/'events.jsonl').open('ab') as out:
                    out.write(line+b'\n')
                event = json.loads(line)
                if event['kind'] == kind:
                    return event
            raise AssertionError('expected ' + kind)

        def cursor(x, y, action='move', pause=.1):
            pointer.stdin.write(f'{x} {y} {action}\n'.encode())
            pointer.stdin.flush()
            if pause:
                time.sleep(pause)

        def click(x, y):
            cursor(x, y, 'press')
            cursor(x, y, 'release')

        def drag(x, y, ex, ey):
            cursor(x, y, 'press')
            cursor(ex, ey)
            cursor(ex, ey, 'release')
            time.sleep(.3)

        def button(label):
            click(*center(report/'fixture.stderr', 'HEADLESS-1', label))

        def wait_widget(label, present):
            deadline = time.monotonic() + 20
            while (label in widgets(report/'fixture.stderr', 'HEADLESS-1')) != present:
                if time.monotonic() > deadline:
                    raise TimeoutError('widget state ' + label + '=' + str(present))
                time.sleep(.05)

        def key(*tokens):
            subprocess.run([args.wtype, *tokens], env=env, check=True, timeout=5)
            time.sleep(.2)

        def shot(name):
            cursor(1250, 700)
            path = report / (name + '.png')
            subprocess.run([args.grim, '-o', 'HEADLESS-1', str(path)], env=env, check=True)
            return path

        def rgb(path):
            width, height = map(int, subprocess.check_output(
                [args.magick, str(path), '-format', '%w %h', 'info:']).split())
            data = subprocess.check_output([args.magick, str(path), '-depth', '8', 'rgb:-'])
            assert len(data) == width*height*3
            return width, height, data

        def ready_shot(name, check):
            deadline = time.monotonic() + 20
            while True:
                image = rgb(shot(name))
                try:
                    check(image)
                    return image
                except AssertionError:
                    if time.monotonic() >= deadline:
                        raise
                    time.sleep(.3)

        def pixel(image, x, y):
            width, _, data = image
            px, py = round(x*args.scale), round(y*args.scale)
            start = (py*width+px)*3
            return tuple(data[start:start+3])

        def verify(condition, detail, preview=False):
            if not condition and preview:
                preview_failures.append(detail)
            else:
                assert condition, detail

        def check_point(image, x, y, expected, tolerance=3, preview=False):
            actual = pixel(image, x, y)
            verify(all(abs(a-b) <= tolerance for a, b in zip(actual, expected)),
                   (x, y, actual, expected), preview)

        def export(action='Copy'):
            button(action)
            event = until('finalize')
            assert event['action'] == action, event
            assert (event['width'], event['height']) == (round(3840*args.scale), round(720*args.scale)), event
            if event['attempt'] < 6:
                until('failed')
            return report / f"export-{event['attempt']}.png"

        def tool(label, shortcut):
            button('Highlights')
            button(label)
            key('-k', shortcut)

        def corners(value):
            # A double-click activates DragValue's numeric entry.
            point = center(report/'fixture.stderr', 'HEADLESS-1', 'Corners')
            click(*point)
            click(*point)
            key('-M', 'ctrl', '-k', 'a', '-m', 'ctrl', str(value), '-k', 'Return')
            time.sleep(.2)

        assert until('mapped')['outputs'] == 3
        baseline = rgb(export())
        check_point(baseline, 400, 440, (255, 255, 255))
        tool('Highlight', 'i')
        drag(220, 270, 480, 470)
        drag(520, 270, 720, 470)
        button('Region')
        dim_preview = ready_shot('dim-union-preview', lambda image: [check_point(image, x, 400, color) for x, color in [(250, (255, 255, 255)), (550, (255, 255, 255)), (500, (102, 102, 102)), (100, (102, 102, 102))]])
        dim = rgb(export())
        for image in [dim_preview, dim]:
            check_point(image, 250, 400, (255, 255, 255))
            check_point(image, 550, 400, (255, 255, 255))
            check_point(image, 500, 400, (102, 102, 102), preview=image is dim_preview)
            check_point(image, 100, 400, (102, 102, 102), preview=image is dim_preview)
        check_point(dim, 1500, 400, (102, 102, 102))
        # Edit the selected second clear area's corners, then restore rounding.
        button('Select')
        click(600, 400)
        corners(0)
        button('Region')
        shot('zero-corners-control')
        square = ready_shot('dim-square-corner-preview', lambda image: check_point(image, 525, 273, (255, 255, 255)))
        check_point(square, 525, 273, (255, 255, 255))
        button('Select')
        click(600, 400)
        corners(16)
        shot('restored-corners-control')
        button('Region')
        rounded = ready_shot('dim-rounded-corner-preview', lambda image: check_point(image, 525, 273, (102, 102, 102), 5))
        check_point(rounded, 525, 273, (102, 102, 102), 5, preview=True)
        # Synchronize selected-object properties before sending Delete.
        button('Select')
        click(1250, 600)
        wait_widget('Corners', False)
        click(250, 400)
        wait_widget('Corners', True)
        key('-k', 'Delete')
        ready_shot('first-dim-area-deleted-preview', lambda image: check_point(image, 250, 400, (102, 102, 102)))
        wait_widget('Corners', False)
        click(600, 400)
        wait_widget('Corners', True)
        key('-k', 'Delete')
        ready_shot('dim-areas-deleted-preview', lambda image: check_point(image, 500, 400, (255, 255, 255)))
        button('Region')
        tool('Blur highlight', 'k')
        drag(780, 320, 880, 480)
        def first_blur_ready(image):
            samples = [pixel(image, 820+dx, 400)[0] for dx in range(12)]
            assert max(samples)-min(samples) > 220, 'first blur clear area is not ready'
            samples = [pixel(image, 1040+dx, 400)[0] for dx in range(12)]
            assert max(samples)-min(samples) < 25, 'blurred screenshot base is not ready'
        ready_shot('first-blur-cached-base-preview', first_blur_ready)
        cursor(1000, 320, 'press')
        drag_started = time.monotonic()
        cursor(1080, 460, pause=0)
        while True:
            ppm = subprocess.check_output([args.grim, '-t', 'ppm', '-o', 'HEADLESS-1', '-'], env=env)
            header, data = ppm.split(b'\n255\n', 1)
            width, height = map(int, header.split()[1:3])
            live = (width, height, data)
            samples = [pixel(live, 1040+dx, 400)[0] for dx in range(12)]
            if max(samples)-min(samples) > 220:
                break
            assert time.monotonic()-drag_started < 2., 'live blur clear area did not respond before release'
            time.sleep(.01)
        drag_response = time.monotonic()-drag_started
        subprocess.run([args.grim, '-o', 'HEADLESS-1', str(report/'live-blur-drag-preview.png')], env=env, check=True)
        cursor(1100, 480)
        cursor(1100, 480, 'release')
        time.sleep(.3)
        button('Region')
        def blur_ready(image):
            for x in [820, 1040]:
                samples = [pixel(image, x+dx, 400)[0] for dx in range(12)]
                assert max(samples)-min(samples) > 220, ('blur clear-area preview repaint did not finish', x, samples)
            samples = [pixel(image, 930+dx, 400)[0] for dx in range(12)]
            assert max(samples)-min(samples) < 25, ('blur preview repaint did not finish', samples)
        blur_preview = ready_shot('blur-union-preview', blur_ready)
        blur = rgb(export())
        for image in [blur_preview, blur]:
            for x in [820, 1040]:
                # Inside both clear areas the original high-frequency pattern survives.
                samples = [pixel(image, x+dx, 400)[0] for dx in range(12)]
                assert max(samples)-min(samples) > 220, ('blur union area was blurred', x, samples)
            samples = [pixel(image, 930+dx, 400)[0] for dx in range(12)]
            verify(max(samples)-min(samples) < 25, ('outside clear areas was not blurred', samples), preview=image is blur_preview)
        button('Undo')
        def second_area_blurred(image):
            samples = [pixel(image, 1040+dx, 400)[0] for dx in range(12)]
            assert max(samples)-min(samples) < 25, ('blur undo repaint did not finish', samples)
        ready_shot('blur-one-area-after-undo-preview', second_area_blurred)
        button('Redo')
        ready_shot('blur-two-areas-after-redo-preview', blur_ready)
        # Explicitly leave toolbar field focus before testing the canvas shortcut.
        button('Select')
        click(1250, 600)
        key('-k', 'i')
        widgets(report/'fixture.stderr', 'HEADLESS-1', 'Dim')
        drag(220, 270, 720, 500)
        button('Region')
        def combined_ready(image):
            check_point(image, 100, 400, (102, 102, 102))
            check_point(image, 400, 440, (255, 255, 255))
            check_point(image, 500, 400, (255, 255, 255))
            check_point(image, 700, 490, (255, 255, 255))
            for x in [820, 1040]:
                samples = [pixel(image, x+dx, 400)[0] for dx in range(12)]
                assert max(samples)-min(samples) > 220, ('shared clear union lost a blur area', x, samples)
        combined = ready_shot('combined-highlights-preview', combined_ready)
        check_point(combined, 400, 440, (255, 255, 255))
        samples = [pixel(combined, 820+dx, 400)[0] for dx in range(12)]
        assert max(samples)-min(samples) > 220, ('different effect classes did not share their clear-area union', samples)
        final_paths = [export(action) for action in ['Copy', 'Save', 'Pin']]
        hashes = [hashlib.sha256(path.read_bytes()).hexdigest() for path in final_paths]
        assert len(set(hashes)) == 1, 'Copy, Save and Pin exports differed across retries'
        final_image = rgb(final_paths[0])
        combined_ready(final_image)
        check_point(final_image, 400, 440, (255, 255, 255))
        samples = [pixel(final_image, 820+dx, 400)[0] for dx in range(12)]
        assert max(samples)-min(samples) > 220, ('export lost the shared clear-area union', samples)
        finished = until('finished')
        assert finished['objects'] == 3 and finished['unmap_confirmed'], finished
        assert until('released')['image_bytes'] == 0
        fixture.wait(timeout=5)
        assert fixture.returncode == 0
        result = {'fixture_sha256': hashlib.sha256(Path(args.fixture).read_bytes()).hexdigest(),
                  'editor_sha256': hashlib.sha256((Path(args.fixture).resolve().parents[1]/'cookie-cutter-editor').read_bytes()).hexdigest(),
                  'scale': args.scale, 'outputs': 3,
                  'live_blur_clear_area_updates_before_release': True,
                  'live_drag_response_upper_bound_seconds': drag_response,
                  'dim_clear_areas_union_preview_and_export': True, 'corner_edit_0_and_16': True,
                  'blur_clear_areas_union_preview_and_export': True, 'undo_redo': True, 'cross_effect_clear_area_union': True,
                  'copy_save_pin_same_png': True, 'failure_retry_preserved_edits': True,
                  'confirmed_unmap': True, 'retained_image_bytes': 0, 'preview_failures': preview_failures}
        (report/'result.json').write_text(json.dumps(result, indent=2)+'\n')
        print(json.dumps(result))
        assert not preview_failures, ("preview acceptance failures", preview_failures)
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


if __name__ == '__main__':
    main()
