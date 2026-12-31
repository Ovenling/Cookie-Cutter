#!/usr/bin/env python3
"""Private native capture and desktop Screenshot portal matrix.

Run from `devenv --profile native-tests shell -- dev-test-compositors ...`.
Build the application binaries and GUI library first. No host display, bus, user
manager, clipboard, installed daemon or GNOME extension is used.
"""
import argparse
from datetime import datetime, timezone
import io
import hashlib
import json
from pathlib import Path
import shutil
import tempfile
import time
import traceback

from PIL import Image

from session import PROJECT, Session, WIDTH, HEIGHT

COMPOSITORS = ('sway', 'niri', 'plasma', 'gnome', 'mangowc', 'labwc', 'wayfire')


def capture_background(session, report):
    """Paint known native desktop pixels, independently of Cookie Cutter."""
    samples = [((WIDTH // 4, HEIGHT // 2), (220, 30, 40)),
               ((WIDTH * 3 // 4, HEIGHT // 2), (10, 180, 30)),
               ((WIDTH // 2, HEIGHT * 3 // 4), (40, 80, 120))]
    image = Image.new('RGB', (WIDTH, HEIGHT), samples[2][1])
    for (x, y), color in samples[:2]:
        image.paste(color, (x - 60, y - 60, x + 60, y + 60))
    path = session.root / 'capture-background.png'
    image.save(path)
    process = session.launch(['swaybg', '--image', str(path), '--mode', 'stretch'], 'capture-background')
    def painted():
        assert process.poll() is None, 'Native capture wallpaper exited'
        shown = session.screenshot('background-ready')
        return all(shown.getpixel(point) == color for point, color in samples)
    session.wait(painted, 'Native capture wallpaper did not present')
    return process, samples


class Application:
    def __init__(self, session, binaries):
        self.session, self.binaries = session, binaries
        self.log = session.report / 'daemon.log'
        self.serial = 0

    def cli(self, *arguments, check=True):
        return self.session.run([str(self.binaries / 'cookie-cutter'), *arguments], check=check)

    def status(self):
        response = self.cli('status', '--json', check=False)
        return json.loads(response.stdout) if response.returncode == 0 else None

    def idle(self):
        self.session.wait(lambda: (self.status() or {}).get('state') == 'idle', 'Daemon did not return to idle')

    def geometry(self, label):
        latest = None
        for line in self.log.read_text(errors='replace').splitlines():
            if line.startswith('Cookie Cutter test geometry: '):
                try:
                    latest = json.loads(line.removeprefix('Cookie Cutter test geometry: '))
                except json.JSONDecodeError:
                    pass
        return latest['widgets'].get(label) if latest else None

    def button(self, label):
        rect = self.session.wait(lambda: self.geometry(label), 'Editor button missing: ' + label)
        self.session.click(round((rect[0] + rect[2]) / 2), round((rect[1] + rect[3]) / 2))

    def ready(self, previous):
        self.session.wait(lambda: self.log.read_text(errors='replace').count('Cookie Cutter egui ready') > previous,
                          'Editor did not present', timeout=30)

    def begin(self, file=None):
        previous = self.log.read_text(errors='replace').count('Cookie Cutter egui ready')
        self.serial += 1
        arguments = ['--file', str(file)] if file else ['capture', '--wait']
        process = self.session.launch([str(self.binaries / 'cookie-cutter'), *arguments],
                                      f'request-{self.serial}')
        if file:
            self.ready(previous)
        else:
            # Desktop backends may show a consent window. Only the owned
            # desktop receives this key; there is no privileged bypass.
            deadline = time.monotonic() + 30
            consent_sent = False
            while self.log.read_text(errors='replace').count('Cookie Cutter egui ready') <= previous:
                assert process.poll() is None, 'Capture request failed; inspect request/portal logs'
                assert time.monotonic() < deadline, 'Capture or desktop consent did not finish'
                if self.session.name in ('gnome', 'plasma') and not consent_sent and time.monotonic() > deadline - 28:
                    self.session.screenshot('desktop-consent')
                    if self.session.name == 'gnome':
                        self.session.click(745, 525)
                    else:
                        self.session.key('Return')
                    consent_sent = True
                time.sleep(.05)
        return process


def qualify(name, report, binaries, driver, skip_copy=False, session_class=Session,
            client_egl_platform=None):
    report.mkdir(parents=True)
    result = {'compositor': name, 'status': 'failed', 'checks': [],
              'capture_transport': 'portal' if name in ('plasma', 'gnome') else 'native',
              'limitations': ['single software-rendered 1280x900 output',
                              'physical GPU, scale changes and interactive desktop acceptance are separate',
                              'Rolling Pin handoff and imported Save As chooser are not exercised']}
    with tempfile.TemporaryDirectory(prefix='cookie-cutter-native-comp-') as temporary:
        session = session_class(Path(temporary), report, driver)
        app = Application(session, binaries)
        try:
            config = session.root / 'config/ing.ovenl.cookie_cutter/config.toml'
            config.parent.mkdir()
            preferred = 'portal' if name in ('plasma', 'gnome') else 'auto'
            config.write_text('schema_version = 1\n[capture]\npreferred_backend = "' + preferred +
                              '"\n[save]\ndirectory = "xdg-pictures:Screenshots"\n[notifications]\nenabled = false\n')
            session.env['PATH'] = str(binaries) + ':' + session.env['PATH']
            session.start(name)
            if name == 'plasma':
                # Pinned KWin's --version can fault during Qt teardown; the
                # resolved Nix package identity also gives its exact version.
                result['compositor_package'] = str(Path(shutil.which('kwin_wayland')).resolve().parent.parent)
            else:
                version_command = {'sway': 'sway', 'niri': 'niri', 'gnome': 'gnome-shell',
                                   'mangowc': 'mango', 'labwc': 'labwc', 'wayfire': 'wayfire'}[name]
                version = session.run([version_command, '-v' if name == 'mangowc' else '--version'])
                result['compositor_version'] = (version.stdout + version.stderr).decode(errors='replace').strip()
                result['version_probe_exit_code'] = version.returncode
            info = session.run(['wayland-info'], check=True).stdout.decode()
            (report / 'wayland-info.txt').write_text(info)
            result['layer_shell'] = 'zwlr_layer_shell_v1' in info
            if preferred == 'portal':
                session.start_portal()
            client_env = session.env.copy()
            if client_egl_platform is not None:
                client_env['EGL_PLATFORM'] = client_egl_platform
            result['client_egl_platform'] = client_env.get('EGL_PLATFORM')
            session.critical.append(session.launch([str(binaries / 'cookie-cutterd')], 'daemon', env=client_env))
            session.wait(app.status, 'Daemon did not start')
            result['startup_status'] = app.status()
            # Import bypasses screenshot permissions and verifies presentation,
            # annotation tool interaction, Copy, and source preservation.
            source = session.root / 'source.png'
            Image.new('RGBA', (128, 64), (220, 30, 40, 255)).save(source)
            original = source.read_bytes()
            app.begin(source)
            image = session.screenshot('import')
            assert image.getpixel((WIDTH // 2, HEIGHT // 2)) == (220, 30, 40), 'Imported image did not render'
            app.button('Step')
            if name == 'gnome':
                # The first owned virtual-pointer click may activate the new
                # fullscreen client before its normal tool interaction.
                app.button('Step')
            session.click(WIDTH // 2, HEIGHT // 2)
            session.screenshot('annotation')
            app.button('Close' if skip_copy else 'Copy')
            app.idle()
            if not skip_copy:
                copied = session.run(['wl-paste', '--no-newline', '--type', 'image/png'], check=True).stdout
                (report / 'import-copy.png').write_bytes(copied)
                with Image.open(io.BytesIO(copied)) as exported:
                    assert exported.size == (128, 64), exported.size
                    assert exported.convert('RGBA').tobytes() != Image.open(source).convert('RGBA').tobytes(), 'Annotation missing from Copy'
            assert source.read_bytes() == original, 'Import source changed'
            result['checks'].append('file_import_render_annotation_' + ('close' if skip_copy else 'copy') + '_preserves_source')
            if skip_copy:
                result['limitations'].append('Copy explicitly skipped in this run')
            app.begin(source)
            app.cli('cancel')
            app.idle()
            result['checks'].append('import_cancel_returns_idle')
            background, samples = capture_background(session, report) if preferred != 'portal' else (None, [])
            capture = app.begin()
            if background is not None:
                # Remove the real wallpaper while the editor is open. The
                # capture must retain the earlier desktop pixels on screen.
                background.terminate()
                background.wait(timeout=5)
            frozen = session.screenshot('capture')
            for point, color in samples:
                assert frozen.getpixel(point) == color, 'Editor did not freeze the captured desktop pixels'
            if samples:
                # A disconnect can precede the compositor's next presentation.
                # Require stable frozen pixels across later screencopy frames,
                # then prove the live markers disappeared when the editor closes.
                for index in range(2):
                    time.sleep(.15)
                    frozen = session.screenshot(f'capture-stable-{index + 1}')
                    for point, color in samples:
                        assert frozen.getpixel(point) == color, 'Captured pixels changed after the live wallpaper exited'
                result['checks'].append('native_capture_freezes_known_background_pixels')
            status = app.status()
            result['capture_status'] = status
            selected = status['backend'].get('selected')
            assert (selected == 'portal') if preferred == 'portal' else selected in ('ext_image_copy', 'wlr_screencopy'), selected
            app.button('Save')
            app.idle()
            assert capture.wait(timeout=5) == 0
            saved = session.wait(lambda: list((session.root / 'Pictures/Screenshots').glob('*.png')), 'Saved screenshot missing')
            assert len(saved) == 1
            with Image.open(saved[0]) as image:
                assert image.size == (WIDTH, HEIGHT), image.size
                for point, color in samples:
                    assert image.convert('RGB').getpixel(point) == color, 'Saved capture changed known desktop pixels'
                image.save(report / 'saved-capture.png')
            result['checks'].append('real_' + result['capture_transport'] + '_capture_save_whole_output')
            if samples:
                def markers_removed():
                    desktop = session.screenshot('desktop-after-save')
                    return all(desktop.getpixel(point) != color for point, color in samples[:2])
                session.wait(markers_removed, 'Live wallpaper markers remained after editor teardown')
                result['checks'].append('live_background_markers_are_absent_after_editor_teardown')
            if name == 'gnome':
                config.write_text(config.read_text().replace('preferred_backend = "portal"', 'preferred_backend = "auto"'))
                app.cli('reload')
                assert app.status()['backend']['selected'] == 'portal', 'Auto did not fall back to portal without native protocols'
            app.begin()
            app.cli('cancel')
            app.idle()
            result['checks'].append('capture_cancel_returns_idle')
            if name == 'gnome':
                result['checks'].append('auto_fallback_real_portal_capture_without_native_protocols')
            if preferred == 'portal':
                pending = session.launch([str(binaries / 'cookie-cutter'), 'capture', '--wait'], 'pending-cancel')
                session.wait(lambda: (app.status() or {}).get('state') == 'capturing',
                             'Portal capture did not enter permission wait')
                time.sleep(.3)
                session.screenshot('pending-cancel')
                app.cli('cancel')
                app.idle()
                assert pending.wait(timeout=5) == 0
                session.wait(lambda: 'member=Close' in (report / 'portal-wire.log').read_text(errors='replace'),
                             'Cancellation did not close real portal request')
                result['checks'].append('cancel_pending_real_portal_request_returns_idle_and_sends_close')
            if preferred == 'portal':
                wire = (report / 'portal-wire.log').read_text(errors='replace')
                assert 'org.freedesktop.portal.Screenshot' in wire and 'org.freedesktop.impl.portal.Screenshot' in wire
                result['checks'].append('public_screenshot_portal_and_real_desktop_backend_observed')
            result['status'] = 'passed'
        except Exception as error:
            result['error'] = str(error)
            (report / 'failure.txt').write_text(traceback.format_exc())
            try:
                session.screenshot('failure')
            except Exception:
                pass
        finally:
            session.close()
            if name == 'plasma' and (report / 'kwin.log').exists():
                if 'eglInitialize failed' in (report / 'kwin.log').read_text(errors='replace'):
                    result['limitations'].append('KWin OpenGL scene cannot initialize in this GPU-free fixture; real Screenshot2 capture may return Cancelled')
            (report / 'result.json').write_text(json.dumps(result, indent=2) + '\n')
    return result


def qualify_gnome_multi(report, binaries, driver):
    report.mkdir(parents=True)
    result = {'compositor': 'gnome-two-output', 'status': 'failed', 'checks': [],
              'limitations': ['software rendering; two same-scale unrotated outputs',
                              'physical GPU, fractional scale and monitor reconnection are separate']}
    with tempfile.TemporaryDirectory(prefix='cookie-cutter-native-comp-') as temporary:
        session = Session(Path(temporary), report, driver)
        session.gnome_monitors = 2
        app = Application(session, binaries)
        try:
            config = session.root / 'config/ing.ovenl.cookie_cutter/config.toml'
            config.parent.mkdir()
            config.write_text('schema_version = 1\n[capture]\npreferred_backend = "portal"\n'
                              '[save]\ndirectory = "xdg-pictures:Screenshots"\n[notifications]\nenabled = false\n')
            session.env['PATH'] = str(binaries) + ':' + session.env['PATH']
            session.start('gnome')
            result['outputs'] = session.gnome("(await import('resource:///org/gnome/shell/ui/main.js')).layoutManager.monitors.map(m=>({x:m.x,y:m.y,width:m.width,height:m.height}))")
            assert len(result['outputs']) == 2, result['outputs']
            assert sorted((m['x'], m['y'], m['width'], m['height']) for m in result['outputs']) == [
                (0, 0, WIDTH, HEIGHT), (WIDTH, 0, WIDTH, HEIGHT)], result['outputs']
            session.gnome('''(async()=>{
                const Main=await import('resource:///org/gnome/shell/ui/main.js');
                const {default:St}=await import('gi://St');
                global._cookieCutterMarkers=[];
                for(const [x,color] of [[300,'rgb(220,30,40)'],[1580,'rgb(10,180,30)']]){
                    const actor=new St.Widget({x,y:350,width:200,height:200,style:'background-color:'+color+';'});
                    Main.layoutManager._backgroundGroup.add_child(actor);
                    global._cookieCutterMarkers.push(actor);
                }
                return true;
            })()''')
            session.screenshot('desktop-markers')
            session.start_portal()
            session.critical.append(session.launch([str(binaries / 'cookie-cutterd')], 'daemon'))
            session.wait(app.status, 'Daemon did not start')
            app.begin()
            assert 'outputs=2' in app.log.read_text(), 'Editor did not confirm both output frame callbacks'
            session.gnome('(global._cookieCutterMarkers.forEach(a=>a.destroy()),true)')
            frozen = session.screenshot('frozen-two-output')
            assert frozen.size == (2 * WIDTH, HEIGHT), frozen.size
            for point, color in [((350, 400), (220, 30, 40)), ((1630, 400), (10, 180, 30))]:
                assert frozen.getpixel(point) == color, (point, frozen.getpixel(point))
            app.button('Save')
            app.idle()
            saved = session.wait(lambda: list((session.root / 'Pictures/Screenshots').glob('*.png')), 'Two-output Save missing')
            assert len(saved) == 1
            with Image.open(saved[0]) as image:
                assert image.size == (2 * WIDTH, HEIGHT), image.size
                for point, color in [((350, 400), (220, 30, 40)), ((1630, 400), (10, 180, 30))]:
                    assert image.convert('RGB').getpixel(point) == color, (point, image.getpixel(point))
                image.save(report / 'saved-two-output.png')
            result['checks'].append('real_portal_composite_sliced_and_frozen_on_two_xdg_fullscreen_outputs')
            result['checks'].append('saved_composite_preserves_both_output_marker_pixels_and_2560x900_geometry')
            app.begin()
            app.cli('cancel')
            app.idle()
            result['checks'].append('two_output_capture_cancel_returns_idle')
            result['status'] = 'passed'
        except Exception as error:
            result['error'] = str(error)
            (report / 'failure.txt').write_text(traceback.format_exc())
            try:
                session.screenshot('failure')
            except Exception:
                pass
        finally:
            session.close()
            (report / 'result.json').write_text(json.dumps(result, indent=2) + '\n')
    return result


def qualify_gnome_clipboard(report, binaries, driver):
    report.mkdir(parents=True)
    result = {'compositor': 'gnome-clipboard-lifecycle', 'status': 'failed', 'checks': []}
    with tempfile.TemporaryDirectory(prefix='cookie-cutter-native-comp-') as temporary:
        session = Session(Path(temporary), report, driver)
        app = Application(session, binaries)
        try:
            config = session.root / 'config/ing.ovenl.cookie_cutter/config.toml'
            config.parent.mkdir()
            config.write_text('schema_version = 1\n[notifications]\nenabled = false\n')
            session.env['PATH'] = str(binaries) + ':' + session.env['PATH']
            session.start('gnome')
            daemon = session.launch([str(binaries / 'cookie-cutterd')], 'daemon')
            session.critical.append(daemon)
            session.wait(app.status, 'Daemon did not start')

            def helper_pids():
                children = Path(f'/proc/{daemon.pid}/task/{daemon.pid}/children').read_text().split()
                return {int(pid) for pid in children if Path('/proc/' + pid + '/exe').exists() and
                        Path('/proc/' + pid + '/exe').resolve().name == 'cookie-cutter-editor'}

            def copy(index, color, size):
                source = session.root / f'clipboard-source-{index}.png'
                Image.new('RGBA', size, (*color, 255)).save(source)
                app.begin(source)
                app.button('Select')  # Activate the newly mapped fullscreen client.
                app.button('Select')
                rect = app.geometry('Copy')
                session.point('move', (rect[0] + rect[2]) / 2, (rect[1] + rect[3]) / 2)
                # Queue keys behind the Copy pointer event in one Shell tick.
                # The editor must ignore queued input after unmapping canvases.
                session.gnome('''(async()=>{
                    const {default:C}=await import('gi://Clutter');const t=GLib.get_monotonic_time();
                    global._cookieCutterPointer.notify_button(t,1,C.ButtonState.PRESSED);
                    global._cookieCutterPointer.notify_button(t+1000,1,C.ButtonState.RELEASED);
                    for(let i=0;i<16;i++){
                        global._cookieCutterKeyboard.notify_keyval(t+2000+i*2000,99,C.KeyState.PRESSED);
                        global._cookieCutterKeyboard.notify_keyval(t+3000+i*2000,99,C.KeyState.RELEASED);
                    }
                    return true;
                })()''')
                app.idle()
                session.wait(lambda: session.gnome("global.display.list_all_windows().filter(w=>w.get_wm_class()==='cookie-cutter').length===0"),
                             'Editor surfaces remained mapped after Copy')
                pids = session.wait(helper_pids, 'Focused clipboard helper did not remain alive')
                assert len(pids) == 1, pids
                data = session.run(['wl-paste', '--no-newline', '--type', 'image/png'], check=True).stdout
                (report / f'clipboard-{index}.png').write_bytes(data)
                with Image.open(io.BytesIO(data)) as image:
                    assert image.size == size
                    assert image.convert('RGBA').tobytes() == Image.open(source).convert('RGBA').tobytes()
                return next(iter(pids))

            first = copy(1, (220, 30, 40), (128, 64))
            result['checks'].append('copy_survives_queued_keyboard_unmaps_surfaces_and_serves_focused_receiver')
            second = copy(2, (10, 180, 30), (96, 60))
            assert second != first
            session.wait(lambda: not Path(f'/proc/{first}').exists(), 'Replaced clipboard helper survived')
            result['checks'].append('replacement_serves_new_png_and_releases_old_helper')
            session.logind.stdin.write('lock\n')
            session.logind.stdin.flush()
            assert session.line(session.logind.stdout) == 'ok'
            time.sleep(.2)
            blocked = app.cli('capture', check=False)
            assert blocked.returncode != 0, 'Capture was accepted while private logind session was locked'
            assert Path(f'/proc/{second}').exists(), 'Completed clipboard owner was unexpectedly removed on lock'
            assert session.gnome("global.display.list_all_windows().filter(w=>w.get_wm_class()==='cookie-cutter').length===0")
            session.logind.stdin.write('unlock\n')
            session.logind.stdin.flush()
            assert session.line(session.logind.stdout) == 'ok'
            time.sleep(.2)
            after_unlock = session.run(['wl-paste', '--no-newline', '--type', 'image/png'], check=True).stdout
            assert after_unlock == (report / 'clipboard-2.png').read_bytes(), 'Completed clipboard changed through lock/unlock'
            result['checks'].append('private_logind_lock_blocks_capture_keeps_completed_clipboard_unmapped_through_unlock')
            third = copy(3, (40, 80, 120), (80, 40))
            daemon.terminate()
            daemon.wait(timeout=5)
            session.critical.remove(daemon)
            session.wait(lambda: not Path(f'/proc/{third}').exists(), 'Daemon exit left retained helper alive')
            result['checks'].append('daemon_shutdown_releases_retained_helper')
            result['status'] = 'passed'
        except Exception as error:
            result['error'] = str(error)
            (report / 'failure.txt').write_text(traceback.format_exc())
        finally:
            session.close()
            (report / 'result.json').write_text(json.dumps(result, indent=2) + '\n')
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--bin-dir', default='target/debug')
    parser.add_argument('--input-driver', default='target/native-input/native-input')
    parser.add_argument('--output', required=True)
    parser.add_argument('--skip-copy', action='store_true', help='Record capture/presentation evidence while clipboard work is separate')
    parser.add_argument('--client-egl-platform', choices=('x11', 'wayland', 'surfaceless'),
                        help='Set a client-only EGL_PLATFORM override to test explicit Wayland selection')
    parser.add_argument('--gnome-two-output', action='store_true', help='Also run a two-monitor GNOME portal capture/render/Save/cancel case')
    parser.add_argument('--gnome-clipboard-lifecycle', action='store_true', help='Also test focused Copy retention, replacement, lock policy, shutdown and queued input')
    parser.add_argument('--compositor', choices=COMPOSITORS, nargs='+', default=list(COMPOSITORS))
    args = parser.parse_args()
    binaries, driver, output = (Path(value).resolve() for value in (args.bin_dir, args.input_driver, args.output))
    for file in [driver, *(binaries / name for name in ('cookie-cutter', 'cookie-cutterd', 'cookie-cutter-editor', 'libcookie_cutter_gui.so'))]:
        assert file.is_file(), 'Build required fixture/application binary first: ' + str(file)
    output.mkdir(parents=True, exist_ok=False)
    def fingerprints():
        snapshot = {}
        for name in ('cookie-cutter', 'cookie-cutterd', 'cookie-cutter-editor', 'libcookie_cutter_gui.so'):
            path = binaries / name
            with path.open('rb') as stream:
                digest = hashlib.file_digest(stream, 'sha256').hexdigest()
            snapshot[name] = {'sha256': digest, 'mtime_ns': path.stat().st_mtime_ns,
                              'size_bytes': path.stat().st_size}
        return snapshot
    binary_snapshot = fingerprints()
    (output / 'binaries.json').write_text(json.dumps(binary_snapshot, indent=2) + '\n')
    results = []
    for name in args.compositor:
        if name == 'mangowc':
            from compositor_vm import qualify_mangowc_vm
            result = qualify_mangowc_vm(output / name, binaries, driver, skip_copy=args.skip_copy,
                                       client_egl_platform=args.client_egl_platform)
        else:
            result = qualify(name, output / name, binaries, driver, skip_copy=args.skip_copy,
                             client_egl_platform=args.client_egl_platform)
        results.append(result)
        print(json.dumps({key: result[key] for key in ('compositor', 'status', 'checks', 'error') if key in result}), flush=True)
    if args.gnome_two_output:
        result = qualify_gnome_multi(output / 'gnome-two-output', binaries, driver)
        results.append(result)
        print(json.dumps(result), flush=True)
    if args.gnome_clipboard_lifecycle:
        result = qualify_gnome_clipboard(output / 'gnome-clipboard-lifecycle', binaries, driver)
        results.append(result)
        print(json.dumps(result), flush=True)
    binaries_unchanged = fingerprints() == binary_snapshot
    (output / 'results.json').write_text(json.dumps({'time_utc': datetime.now(timezone.utc).isoformat(),
                                                  'binaries_unchanged': binaries_unchanged,
                                                  'results': results}, indent=2) + '\n')
    raise SystemExit(0 if binaries_unchanged and all(result['status'] == 'passed' for result in results) else 1)


if __name__ == '__main__':
    main()
