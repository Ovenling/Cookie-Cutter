#!/usr/bin/env python3
"""Click real panel actions through cookie-cutterd on an isolated, blank headless desktop."""
import argparse
import json
import os
from pathlib import Path
import signal
import subprocess
import tempfile
import time
import struct
import zlib
import socket
import threading
from geometry import center, widgets


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ['daemon', 'cli', 'sway', 'wtype', 'pointer', 'output']:
        parser.add_argument('--' + name, required=True)
    modes = parser.add_mutually_exclusive_group()
    modes.add_argument("--imports-only", action="store_true")
    modes.add_argument("--windows-only", action="store_true")
    parser.add_argument("--grim")
    args = parser.parse_args()
    report = Path(args.output).resolve()
    report.mkdir(parents=True, exist_ok=True)
    runtime = Path(tempfile.mkdtemp(prefix='cookie-cutter-panel-daemon-private-'))
    runtime.chmod(0o700)
    env = os.environ.copy()
    for key in ['DISPLAY', 'WAYLAND_DISPLAY', 'WAYLAND_SOCKET', 'SWAYSOCK', 'DBUS_SESSION_BUS_ADDRESS', 'NOTIFY_SOCKET']:
        env.pop(key, None)
    env.update(HOME=str(runtime), XDG_RUNTIME_DIR=str(runtime), XDG_CONFIG_HOME=str(runtime/'config'),
               XDG_CONFIG_DIRS=str(runtime/'system-config'), XDG_CACHE_HOME=str(runtime/'cache'),
               WLR_BACKENDS='headless', WLR_HEADLESS_OUTPUTS='3', WLR_RENDERER='pixman',
               WLR_LIBINPUT_NO_DEVICES='1', LIBGL_ALWAYS_SOFTWARE='1', GALLIUM_DRIVER='llvmpipe',
               COOKIE_CUTTER_PRIVATE_COMPOSITOR_TEST='1', COOKIE_CUTTER_TEST_UI_GEOMETRY='1')
    config = runtime/'sway.conf'
    config.write_text('xwayland disable\nseat seat0 fallback true\n' + ''.join(
        f'output HEADLESS-{i+1} mode 1280x720 position {i*1280} 0 scale 1 bg #285078 solid_color\n' for i in range(3)))
    saves = runtime/'Pictures/Screenshots'
    cookie_cutter_config = runtime/'config/ing.ovenl.cookie_cutter/config.toml'
    cookie_cutter_config.parent.mkdir(parents=True)
    cookie_cutter_config.write_text('schema_version = 1\n[save]\ndirectory = ' + json.dumps('xdg-pictures:Screenshots') + '\n[notifications]\nenabled = false\n')
    processes, logs = [], []
    fixture_socket = None
    fixture_queries = []
    if args.windows_only:
        # Fake only Hyprland metadata; capture/render/export still run through
        # the real daemon and helper on the generated, private Sway desktop.
        env['HYPRLAND_INSTANCE_SIGNATURE'] = 'cookie-cutter-fixture'
        socket_path = runtime/'hypr/cookie-cutter-fixture/.socket.sock'
        socket_path.parent.mkdir(parents=True)
        fixture_socket = socket.socket(socket.AF_UNIX)
        fixture_socket.bind(str(socket_path))
        fixture_socket.listen()
        monitors = [dict(name=f'HEADLESS-{i+1}', x=i*1280, y=0, width=1280,
                         height=720, scale=1, transform=0, activeWorkspace={'id':i+1},
                         specialWorkspace={'id':0}) for i in range(3)]
        def window(x, y, w, h, floating=False, workspace=1):
            return dict(at=[x,y], size=[w,h], workspace={'id':workspace}, mapped=True,
                        hidden=False, visible=True, floating=floating, pinned=False)
        clients = [window(200,220,640,300), window(320,300,240,140,True),
                   window(100,200,1000,400,True,99), window(1180,500,300,100,True)]
        def serve_fixture():
            while True:
                try:
                    connection, _ = fixture_socket.accept()
                except OSError:
                    return
                with connection:
                    command = connection.recv(64).decode()
                    fixture_queries.append(command)
                    reply = monitors if command == 'j/monitors' else clients
                    connection.sendall(json.dumps(reply).encode())
        threading.Thread(target=serve_fixture, daemon=True).start()

    def launch(command, tag, **kw):
        log = (report/f'{tag}.stderr').open('wb')
        logs.append(log)
        process = subprocess.Popen(command, env=env, stderr=log, start_new_session=True, **kw)
        processes.append(process)
        return process

    def cli(*command):
        return subprocess.run([args.cli, *command], env=env, capture_output=True, text=True, timeout=10, check=True)

    try:
        sway = launch([args.sway, '--unsupported-gpu', '--config', str(config)], 'sway', stdout=subprocess.DEVNULL)
        deadline = time.monotonic() + 10
        while not list(runtime.glob('wayland-*.lock')):
            assert sway.poll() is None, 'private compositor exited'
            if time.monotonic() > deadline:
                raise TimeoutError('compositor startup')
            time.sleep(.02)
        env['WAYLAND_DISPLAY'] = next(runtime.glob('wayland-*.lock')).name.removesuffix('.lock')
        # Seed a valid keymap before starting the editor. An empty
        # wtype keymap can suppress focus callbacks in subsequent captures.
        launch([args.wtype, 'x', '-s', '120000'], 'keyboard', stdout=subprocess.DEVNULL)
        pointer = launch([args.pointer, '3840', '720'], 'pointer', stdin=subprocess.PIPE, stdout=subprocess.DEVNULL)
        daemon = launch([args.daemon], 'daemon', stdout=subprocess.DEVNULL)
        deadline = time.monotonic() + 10
        while True:
            assert daemon.poll() is None, (report/'daemon.stderr').read_text()
            try:
                cli('status', '--json')
                break
            except subprocess.CalledProcessError:
                if time.monotonic() > deadline:
                    raise TimeoutError('daemon startup')
                time.sleep(.05)
        log = report/'daemon.stderr'

        if args.imports_only:
            # Entirely generated inputs; this mode never requests desktop capture.
            def png(width, height, rgba):
                def chunk(kind, data):
                    return struct.pack('!I', len(data)) + kind + data + struct.pack('!I', zlib.crc32(kind + data))
                pixels = b''.join(b'\0' + bytes(rgba)*width for _ in range(height))
                return b'\x89PNG\r\n\x1a\n' + chunk(b'IHDR', struct.pack('!2I5B', width, height, 8, 6, 0, 0, 0)) + chunk(b'IDAT', zlib.compress(pixels)) + chunk(b'IEND', b'')
            source = report/'input.png'
            pixels = png(128, 64, [220, 30, 40, 255])
            source.write_bytes(pixels)
            first = cli('--file', str(source))
            assert 'Editing' in first.stdout, first
            status = json.loads(cli('status', '--json').stdout)
            assert status['state'] == 'editing', status
            if args.grim:
                image = subprocess.check_output([args.grim, '-t', 'ppm', '-o', 'HEADLESS-1', '-'], env=env, timeout=5)
                _, rgb = image.split(b'\n255\n', 1)
                assert rgb[(360*1280+640)*3:(360*1280+640)*3+3] == bytes([220,30,40])
                (report/'file-import.ppm').write_bytes(image)

            def cancel_import():
                cli('cancel')
                deadline = time.monotonic() + 5
                while json.loads(cli('status', '--json').stdout)['state'] != 'idle':
                    if time.monotonic() >= deadline:
                        raise TimeoutError('image import cancellation')
                    time.sleep(.02)

            cancel_import()
            second = subprocess.run([args.cli], env=env, input=png(96, 48, [10, 180, 30, 128]), capture_output=True, timeout=10)
            assert second.returncode == 0 and b'Editing' in second.stdout, second
            assert json.loads(cli('status', '--json').stdout)['state'] == 'editing'
            assert not list((runtime/'cookie-cutter').glob('import-*.image')), 'stdin staging file leaked'
            cancel_import()
            for data in [b'broken image', b'']:
                failed = subprocess.run([args.cli], env=env, input=data, capture_output=True, timeout=10)
                assert failed.returncode != 0, failed
                assert json.loads(cli('status', '--json').stdout)['state'] == 'idle'
                assert not list((runtime/'cookie-cutter').glob('import-*.image')), 'failed stdin import leaked'
            assert source.read_bytes() == pixels, 'source image changed'
            assert daemon.poll() is None
            result = {'file_import_edits': True, 'stdin_import_edits': True,
                      'invalid_and_empty_stdin_failures': True, 'source_file_preserved': True,
                      'stdin_files_removed': True, 'cancellation_returns_to_idle': True,
                      'imported_pixels_preserved': bool(args.grim)}
            (report/'result.json').write_text(json.dumps(result, indent=2)+'\n')
            print(json.dumps(result))
            return

        def cursor(x, y, action='move'):
            pointer.stdin.write(f'{x} {y} {action}\n'.encode())
            pointer.stdin.flush()
            time.sleep(.08)

        def click(x, y):
            cursor(x, y, 'press')
            cursor(x, y, 'release')

        def button(label, output=0):
            click(*center(log, f'HEADLESS-{output+1}', label, 1280*output))

        def drag(x, y, ex, ey):
            cursor(x, y, 'press')
            cursor(ex, ey)
            cursor(ex, ey, 'release')

        if args.windows_only:
            checks = []
            for index, mode in enumerate(['window', 'desktop', 'drag', 'cross-monitor']):
                previous_ready = log.read_text().count('Cookie Cutter egui ready')
                capture = launch([args.cli, 'capture', '--wait'], f'window-{mode}', stdout=subprocess.PIPE)
                deadline = time.monotonic()+15
                while log.read_text().count('Cookie Cutter egui ready') <= previous_ready:
                    assert capture.poll() is None, log.read_text()
                    assert time.monotonic() < deadline, 'capture did not map'
                    time.sleep(.02)
                button('Region')
                before_queries = len(fixture_queries)
                assert before_queries == 2*(index+1), fixture_queries
                if mode == 'window':
                    cursor(400,350)
                    hover = widgets(log, 'HEADLESS-1', 'Region hover')['Region hover']
                    assert hover == [320,300,560,440], hover
                    if args.grim:
                        subprocess.run([args.grim, str(report/'window-hover.png')],env=env,check=True)
                    # Cached hover must not follow later geometry changes.
                    original = clients[1]['at']
                    clients[1]['at'] = [600,300]
                    cursor(410,350)
                    assert widgets(log, 'HEADLESS-1', 'Region hover')['Region hover'] == hover
                    clients[1]['at'] = original
                    animation_log_start = len(log.read_text())
                    cursor(250,260)  # Exposed part of the lower window.
                    time.sleep(.4)
                    frames = [json.loads(line.removeprefix('Cookie Cutter test geometry: '))
                              for line in log.read_text()[animation_log_start:].splitlines()
                              if line.startswith('Cookie Cutter test geometry: ')]
                    frames = [f['widgets'] for f in frames if f['output'] == 'HEADLESS-1']
                    assert frames and all('Region hover' in f for f in frames), frames
                    outlines = [f['Region hover'] for f in frames]
                    lower = [200,220,840,520]
                    assert outlines[-1] == lower, outlines
                    assert any(r != hover and r != lower for r in outlines), outlines
                    animation_log_start = len(log.read_text())
                    cursor(2200,600)
                    time.sleep(.4)
                    frames = [json.loads(line.removeprefix('Cookie Cutter test geometry: '))
                              for line in log.read_text()[animation_log_start:].splitlines()
                              if line.startswith('Cookie Cutter test geometry: ')]
                    outlines = [f['widgets']['Region hover'] for f in frames
                                if f['output'] == 'HEADLESS-2' and 'Region hover' in f['widgets']]
                    assert outlines and outlines[-1] == [0,0,1280,720], outlines
                    assert any(r != [0,0,1280,720] for r in outlines), outlines
                    cursor(410,350)
                    # Clicking during the transition still selects the actual target.
                    click(410,350)
                    expected_size = (240,140)
                elif mode == 'desktop':
                    cursor(2200,600)
                    hover = widgets(log, 'HEADLESS-2', 'Region hover')['Region hover']
                    assert hover == [0,0,1280,720], hover
                    click(2200,600)
                    expected_size = (1280,720)
                elif mode == 'cross-monitor':
                    cursor(1220,550)
                    assert widgets(log, 'HEADLESS-1', 'Region hover')['Region hover'] == [1180,500,1480,600]
                    assert widgets(log, 'HEADLESS-2', 'Region hover')['Region hover'] == [-100,500,200,600]
                    click(1220,550)
                    expected_size = (300,100)
                else:
                    drag(400,350,500,400)
                    expected_size = (100,50)
                assert len(fixture_queries) == before_queries, fixture_queries
                existing = set(saves.glob('*.png'))
                button('Save')
                out,_ = capture.communicate(timeout=5)
                assert capture.returncode == 0 and b'saved' in out, (out,log.read_text())
                saved, = set(saves.glob('*.png')) - existing
                data = saved.read_bytes()
                size = struct.unpack('>II',data[16:24])
                assert size == expected_size, (mode,size)
                # Every exported pixel must still be the generated background:
                # no hover border or editor chrome can leak into the result.
                offset, compressed = 8, bytearray()
                while offset < len(data):
                    length = int.from_bytes(data[offset:offset+4], 'big')
                    if data[offset+4:offset+8] == b'IDAT':
                        compressed.extend(data[offset+8:offset+8+length])
                    offset += length+12
                assert data[24:26] == bytes([8,6]), 'expected 8-bit RGBA PNG'
                raw, stride = zlib.decompress(compressed), size[0]*4
                previous = bytearray(stride)
                for y in range(size[1]):
                    base = y*(stride+1)
                    filt, row = raw[base], bytearray(raw[base+1:base+1+stride])
                    for x in range(stride):
                        a, b, c = row[x-4] if x>=4 else 0, previous[x], previous[x-4] if x>=4 else 0
                        p = a+b-c
                        pa,pb,pc = abs(p-a),abs(p-b),abs(p-c)
                        paeth = a if pa<=pb and pa<=pc else b if pb<=pc else c
                        predictor = [0,a,b,(a+b)//2,paeth][filt]
                        row[x] = (row[x]+predictor)&255
                    assert row == bytes([40,80,120,255])*size[0], (mode,y)
                    previous = row
                checks.append({'mode':mode,'size':size,'hover_queries':0})
            result = {'window_region_checks':checks,'private_runtime':str(runtime)}
            (report/'result.json').write_text(json.dumps(result,indent=2)+'\n')
            print(json.dumps(result))
            return

        timings = []
        for index, action in enumerate(['Save', 'Copy', 'Save', 'Copy', 'Close', 'Enter', 'Ctrl+S']):
            previous_ready = log.read_text().count('Cookie Cutter egui ready')
            capture = launch([args.cli, 'capture', '--wait'], f'capture-{index}', stdout=subprocess.PIPE)
            deadline = time.monotonic() + 15
            while log.read_text().count('Cookie Cutter egui ready') <= previous_ready:
                assert capture.poll() is None, (report/f'capture-{index}.stderr').read_text()
                if time.monotonic() > deadline:
                    raise TimeoutError('capture mapping')
                time.sleep(.02)
            time.sleep(.1)
            for output in range(3):
                r = widgets(log, f'HEADLESS-{output+1}')['panel']
                assert abs((r[0]+r[2])/2-640) < 2, r
            if index == 2:
                for x in [300, 440, 580, 720]:
                    button('Step');click(x, 300)
                    button('Select');click(x, 300)
                    drag(x, 300, x+100, 430)
                button('Region')
                drag(250, 250, 950, 500)
            elif index == 3:
                button('Region')
                drag(250, 250, 950, 500)
            start = time.monotonic()
            if action.startswith('Ctrl+'):
                # wtype replaces the seat keymap. Prime it before refocusing the
                # newly mapped helper; F24 has no editor binding.
                subprocess.run([args.wtype,'-k','F24'],env=env,check=True,timeout=5)
                button('Select', 0)
                button('Select', 1)
                subprocess.run([args.wtype,'-M','ctrl','-k',action[-1].lower(),'-m','ctrl'],env=env,check=True,timeout=5)
            elif action == 'Enter':
                cursor(2000, 500)
                subprocess.run([args.wtype, '-k', 'Return'], env=env, check=True, timeout=5)
            else:
                button(action, index % 3)
            # No status queries or further input may wake the daemon during this wait.
            out, _ = capture.communicate(timeout=5)
            assert capture.returncode == 0, (out, (report/f'capture-{index}.stderr').read_text())
            expected = {'Save':'saved', 'Copy':'copied', 'Close':'cancelled', 'Enter':'copied', 'Ctrl+S':'saved'}[action]
            assert expected in out.decode(), out
            timings.append({'action':action, 'elapsed_ms':round((time.monotonic()-start)*1000, 1)})
        pngs = list(saves.glob('*.png'))
        assert len(pngs) == 3, pngs
        sizes = [tuple(int.from_bytes(p.read_bytes()[i:i+4], 'big') for i in (16, 20)) for p in pngs]
        assert sorted(sizes) == [(700, 250), (3840, 720), (3840, 720)], sizes
        result = {'actions':timings, 'save_sizes':sizes, 'private_runtime':str(runtime)}
        (report/'result.json').write_text(json.dumps(result, indent=2)+'\n')
        print(json.dumps(result))
    finally:
        if fixture_socket is not None:
            fixture_socket.close()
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


if __name__ == '__main__':
    main()
