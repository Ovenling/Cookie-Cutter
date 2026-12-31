"""Owned native desktop sessions; no installed desktop services are used."""
from contextlib import suppress
import json
import os
from pathlib import Path
import select
import shutil
import signal
import subprocess
import time

from PIL import Image

PROJECT = Path(__file__).resolve().parents[2]
WIDTH, HEIGHT = 1280, 900


def isolated_environment(source, root):
    env = dict(source)
    for key in tuple(env):
        if key.startswith(('DBUS_', 'WLR_', 'HYPRLAND_', 'SWAY', 'NIRI_', 'QT_')) or key in (
            'DISPLAY', 'WAYLAND_DISPLAY', 'WAYLAND_SOCKET', 'XAUTHORITY',
            'XDG_SESSION_ID', 'XDG_SEAT', 'XDG_VTNR', 'XDG_ACTIVATION_TOKEN',
            'SESSION_MANAGER', 'NOTIFY_SOCKET', 'AT_SPI_BUS_ADDRESS', 'GBM_BACKEND',
            'DESKTOP_SESSION', 'GDK_BACKEND', 'GDK_SCALE', 'GDK_DPI_SCALE',
            'WAYLAND_DEBUG', 'EGL_PLATFORM', 'COOKIE_CUTTER_RENDERER',
            'MANGO_INSTANCE_SIGNATURE', 'WAYFIRE_SOCKET', '_WAYFIRE_SOCKET',
        ):
            env.pop(key, None)
    env.update(
        HOME=str(root), XDG_RUNTIME_DIR=str(root), XDG_CONFIG_HOME=str(root / 'config'),
        XDG_CONFIG_DIRS=str(root / 'system-config'), XDG_CACHE_HOME=str(root / 'cache'),
        XDG_DATA_HOME=str(root / 'data'), XDG_STATE_HOME=str(root / 'state'),
        XDG_SESSION_TYPE='wayland', XDG_CURRENT_DESKTOP='', GSETTINGS_BACKEND='memory',
        GTK_USE_PORTAL='0', GIO_USE_VFS='local', GIO_USE_VOLUME_MONITOR='unix',
        QT_QPA_PLATFORM='wayland', QT_FORCE_STDERR_LOGGING='1',
        LIBGL_ALWAYS_SOFTWARE='1', GALLIUM_DRIVER='llvmpipe', LP_NUM_THREADS='2',
        LIBSEAT_BACKEND='none', COOKIE_CUTTER_PRIVATE_COMPOSITOR_TEST='1',
        COOKIE_CUTTER_TEST_UI_GEOMETRY='1',
    )
    if mesa := env.get('COOKIE_CUTTER_TEST_MESA'):
        env['__EGL_VENDOR_LIBRARY_FILENAMES'] = str(Path(mesa) / 'share/glvnd/egl_vendor.d/50_mesa.json')
        env['LIBGL_DRIVERS_PATH'] = str(Path(mesa) / 'lib/dri')
    if fonts := env.get('COOKIE_CUTTER_TEST_FONTCONFIG_FILE'):
        env['FONTCONFIG_FILE'] = fonts
    return env


class Session:
    def __init__(self, root, report, driver):
        self.root, self.report, self.driver = root, report, driver
        self.env = isolated_environment(os.environ, root)
        self.processes, self.logs, self.critical = [], [], []
        self.name = None
        self.inputs = None
        self.gnome_monitors = 1
        for name in ('config', 'data', 'cache', 'state', 'system-config', 'Pictures'):
            (root / name).mkdir(exist_ok=True)

    def launch(self, command, tag, **kwargs):
        log = (self.report / (tag + '.log')).open('wb')
        self.logs.append(log)
        process = subprocess.Popen(command, env=kwargs.pop('env', self.env),
                                   stdout=kwargs.pop('stdout', log), stderr=log,
                                   start_new_session=True, **kwargs)
        self.processes.append(process)
        return process

    @staticmethod
    def line(stream):
        # A readable pipe can contain only half a line. Keep the same deadline
        # through newline/EOF rather than blocking indefinitely in readline().
        deadline = time.monotonic() + 10
        line = bytearray()
        while True:
            remaining = deadline - time.monotonic()
            assert remaining > 0 and select.select([stream], [], [], remaining)[0], 'Native helper response timed out'
            byte = os.read(stream.fileno(), 1)
            assert byte, 'Native helper closed its response stream'
            if byte == b'\n':
                break
            line.extend(byte)
            assert len(line) <= 65536, 'Native helper response exceeds limit'
        result = line.decode().strip()
        assert result, 'Native helper returned an empty response'
        return result

    def run(self, command, **kwargs):
        return subprocess.run(command, env=kwargs.pop('env', self.env),
                              capture_output=True, timeout=15, **kwargs)

    def wait(self, predicate, message, timeout=20):
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            for process in self.critical:
                assert process.poll() is None, f'Owned critical process exited ({process.returncode}): {message}'
            value = predicate()
            if value:
                return value
            time.sleep(.05)
        raise AssertionError(message)

    def start_bus(self):
        bus_config = self.root / 'session-bus.conf'
        bus_config.write_text(
            '<busconfig><type>session</type><listen>unix:path=' + str(self.root / 'session-bus') +
            '</listen><auth>EXTERNAL</auth><policy context="default">'
            '<allow send_destination="*"/><allow receive_sender="*"/>'
            '<allow own="*"/></policy></busconfig>')
        bus = self.launch(['dbus-daemon', '--config-file=' + str(bus_config), '--nofork', '--print-address=1'],
                          'session-bus', stdout=subprocess.PIPE, text=True)
        self.env['DBUS_SESSION_BUS_ADDRESS'] = self.line(bus.stdout)
        assert self.env['DBUS_SESSION_BUS_ADDRESS'].startswith('unix:path=' + str(self.root))
        # Unprovided system services fail privately rather than reaching the host.
        self.env['DBUS_SYSTEM_BUS_ADDRESS'] = self.env['DBUS_SESSION_BUS_ADDRESS']
        self.logind = self.launch(['python3', str(PROJECT / 'tests/native/logind.py')], 'logind',
                                  stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True)
        assert self.line(self.logind.stdout) == 'ready'

    def start(self, name):
        self.name = name
        self.start_bus()
        if name == 'gnome':
            self.start_gnome()
            return
        if name == 'plasma':
            self.start_plasma()
            return

        config = self.root / 'sway.conf'
        config.write_text(
            'xwayland disable\nseat seat0 fallback true\ndefault_border none\n'
            'focus_follows_mouse no\n'
            f'output HEADLESS-1 mode {WIDTH}x{HEIGHT} position 0 0 bg #285078 solid_color\n' +
            ('for_window [app_id=".*"] fullscreen enable\n' if name != 'sway' else ''))
        parent_env = self.env | dict(WLR_BACKENDS='headless', WLR_HEADLESS_OUTPUTS='1',
                                     WLR_RENDERER='pixman', WLR_LIBINPUT_NO_DEVICES='1')
        parent = self.launch(['sway', '--unsupported-gpu', '--config', str(config)], 'sway', env=parent_env)
        self.critical.append(parent)
        self.wait(lambda: list(self.root.glob('wayland-*.lock')) and list(self.root.glob('sway-ipc.*.sock')),
                  'Private Sway socket missing')
        self.env['WAYLAND_DISPLAY'] = next(self.root.glob('wayland-*.lock')).name.removesuffix('.lock')
        self.env['SWAYSOCK'] = str(next(self.root.glob('sway-ipc.*.sock')))
        self.parent_env = self.env.copy()
        self.inputs = self.launch([str(self.driver)], 'input', env=self.parent_env,
                                  stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True)
        assert self.line(self.inputs.stdout) == 'ready'
        if name == 'sway':
            self.env['XDG_CURRENT_DESKTOP'] = 'sway'
            return

        # Never expose the outer Sway's IPC to Cookie Cutter in a nested desktop.
        self.env.pop('SWAYSOCK')
        if name == 'niri':
            self.env['XDG_CURRENT_DESKTOP'] = 'niri'
            config = self.root / 'niri.kdl'
            config.write_text('animations { off; }\nhotkey-overlay { skip-at-startup; }\n'
                              'output "winit" { scale 1; }\n')
            before = set(self.root.glob('wayland-*.lock'))
            process = self.launch(['niri', '--config', str(config)], 'niri')
            self.critical.append(process)
            display = self.wait(lambda: next(iter(set(self.root.glob('wayland-*.lock')) - before), None),
                                'Private Niri socket missing')
            self.env['WAYLAND_DISPLAY'] = display.name.removesuffix('.lock')
            self.env['NIRI_SOCKET'] = str(self.wait(lambda: next(self.root.glob('niri.*.sock'), None),
                                                  'Niri IPC socket missing'))
        elif name in ('mangowc', 'labwc', 'wayfire'):
            self.env.update(WLR_BACKENDS='wayland', WLR_WL_OUTPUTS='1',
                            WLR_RENDERER_FORCE_SOFTWARE='1',
                            WLR_RENDERER='gles2' if name == 'mangowc' else 'pixman')
            compositor_env = self.env
            if name == 'mangowc':
                self.env['XDG_CURRENT_DESKTOP'] = 'mango'
                config = self.root / 'mango.conf'
                config.write_text(
                    'animations=1\nlayer_animations=1\nblur=0\nblur_layer=0\n'
                    'shadows=0\nlayer_shadows=0\nborder_radius=0\n'
                    'layerrule=noanim:1,noblur:1,noshadow:1,layer_name:^cookie-cutter-egui-canvas$\n'
                    'layerrule=noanim:1,noblur:1,noshadow:1,layer_name:^cookie-cutter-editor$\n')
                command = ['mango', '-c', str(config)]
            elif name == 'labwc':
                self.env.update(XDG_CURRENT_DESKTOP='labwc', LABWC_UPDATE_ACTIVATION_ENV='0')
                config = self.root / 'config/labwc'
                config.mkdir()
                (config / 'rc.xml').write_text(
                    '<labwc_config><core><decoration>client</decoration></core></labwc_config>\n')
                # Empty scripts prevent fallback to a host desktop autostart.
                for script in ('autostart', 'shutdown', 'environment'):
                    (config / script).write_text('')
                command = ['labwc', '--config-dir', str(config)]
            else:
                self.env['XDG_CURRENT_DESKTOP'] = 'Wayfire'
                config = self.root / 'wayfire.ini'
                config.write_text(
                    '[core]\nplugins = ipc ipc-rules place\nxwayland = false\nvwidth = 1\nvheight = 1\n'
                    '[autostart]\nautostart_wf_shell = false\n')
                command = ['wayfire', '--config', str(config)]
                wayfire_socket = self.root / 'wayfire.ipc'
                compositor_env = self.env | {'_WAYFIRE_SOCKET': str(wayfire_socket)}
            before = set(self.root.glob('wayland-*.lock'))
            compositor = self.launch(command, name, env=compositor_env)
            self.critical.append(compositor)
            display = self.wait(lambda: next(iter(set(self.root.glob('wayland-*.lock')) - before), None),
                                name + ' Wayland socket missing')
            self.env['WAYLAND_DISPLAY'] = display.name.removesuffix('.lock')
            if name == 'mangowc':
                mango_socket = self.root / f'mango-{compositor.pid}.sock'
                self.wait(mango_socket.is_socket, 'Private MangoWC IPC socket missing')
                self.env['MANGO_INSTANCE_SIGNATURE'] = str(mango_socket)
            elif name == 'wayfire':
                self.wait(wayfire_socket.is_socket, 'Private Wayfire IPC socket missing')
                self.env['WAYFIRE_SOCKET'] = str(wayfire_socket)
            self.run(['wayland-info'], check=True)
        else:
            raise ValueError(name)

    def gnome(self, source, check=True):
        result = self.run(['gjs', '-m', str(PROJECT / 'tests/native/gnome-control.js'), 'eval',
                           '(async()=>(' + source + '))()'])
        if check:
            assert result.returncode == 0, result.stderr.decode()
            return json.loads(result.stdout)
        return result.returncode == 0

    def start_plasma(self):
        # An owned Xvfb gives KWin a private graphics/input host without a GPU;
        # Cookie Cutter still connects to KWin Wayland. If KWin falls back to
        # QPainter, the real Screenshot2 failure is retained in test evidence.
        server = self.launch(['Xvfb', '-displayfd', '1', '-screen', '0', f'{WIDTH}x{HEIGHT}x24',
                              '-nolisten', 'tcp', '-ac'], 'xvfb', stdout=subprocess.PIPE)
        self.critical.append(server)
        self.env['DISPLAY'] = ':' + self.line(server.stdout)
        self.env['XDG_CURRENT_DESKTOP'] = 'KDE'
        desktop = Path(self.env['COOKIE_CUTTER_TEST_PLASMA_DESKTOP'])
        self.env['XDG_DATA_DIRS'] = str(desktop / 'share') + ':' + self.env.get('XDG_DATA_DIRS', '')
        self.env['QML_IMPORT_PATH'] = str(desktop / 'lib/qt-6/qml')
        (self.root / 'config/kwinrc').write_text('[Compositing]\nAnimationSpeed=0\n')
        self.critical.append(self.launch(['kwin_wayland', '--x11-display', self.env['DISPLAY'],
                              '--socket', 'cookie-cutter-plasma', '--width', str(WIDTH), '--height', str(HEIGHT),
                              '--no-lockscreen', '--no-global-shortcuts', '--no-kactivities'], 'kwin'))
        self.wait(lambda: (self.root / 'cookie-cutter-plasma').is_socket(), 'KWin socket missing')
        self.env['WAYLAND_DISPLAY'] = 'cookie-cutter-plasma'
        self.run(['wayland-info'], check=True)
        self.env.update(KDE_FULL_SESSION='true', KDE_SESSION_VERSION='6')
        self.critical.append(self.launch([self.env['COOKIE_CUTTER_TEST_KACTIVITYMANAGERD']], 'kactivitymanagerd'))
        self.critical.append(self.launch(['plasmashell', '--no-respawn'], 'plasmashell'))

    def start_portal(self):
        backend = 'gnome' if self.name == 'gnome' else 'kde'
        prefix = 'COOKIE_CUTTER_TEST_PORTAL_' + backend.upper()
        directory = self.root / 'portals'
        directory.mkdir()
        for definition in (Path(self.env[prefix + '_DATA']) / 'xdg-desktop-portal/portals').glob('*.portal'):
            shutil.copyfile(definition, directory / definition.name)
        assert list(directory.glob('*.portal')), 'Pinned portal definitions missing'
        config = self.root / 'config/xdg-desktop-portal'
        config.mkdir()
        (config / 'portals.conf').write_text('[preferred]\ndefault=' + backend + '\n')
        self.env['XDG_DESKTOP_PORTAL_DIR'] = str(directory)
        self.env['XDG_DATA_DIRS'] = self.env[prefix + '_DATA'] + ':' + self.env.get('XDG_DATA_DIRS', '')
        self.launch(['dbus-monitor', '--session',
                     "interface='org.freedesktop.portal.Screenshot'",
                     "interface='org.freedesktop.impl.portal.Screenshot'",
                     "interface='org.freedesktop.portal.Request'"], 'portal-wire')
        self.critical.append(self.launch([self.env[prefix]], 'portal-' + backend))
        self.wait(lambda: self.run(['gdbus', 'introspect', '--session', '--dest',
                                   'org.freedesktop.impl.portal.desktop.' + backend,
                                   '--object-path', '/org/freedesktop/portal/desktop']).returncode == 0,
                  'Real desktop portal backend did not register')
        self.critical.append(self.launch([self.env['COOKIE_CUTTER_TEST_PORTAL'], '--verbose'], 'portal'))
        self.wait(lambda: self.run(['gdbus', 'introspect', '--session', '--dest',
                                   'org.freedesktop.portal.Desktop', '--object-path',
                                   '/org/freedesktop/portal/desktop']).returncode == 0,
                  'Real Screenshot portal did not register')

    def start_gnome(self):
        self.env['XDG_CURRENT_DESKTOP'] = 'GNOME'
        (self.root / 'background.ppm').write_bytes(b'P6\n1 1\n255\n' + bytes((40, 80, 120)))
        process = self.launch([
            'bwrap', '--die-with-parent', '--ro-bind', '/', '/', '--dev', '/dev', '--proc', '/proc',
            '--bind', str(self.root), str(self.root), 'gnome-shell', '--headless', '--wayland', '--no-x11',
            *[f'--virtual-monitor={WIDTH}x{HEIGHT}' for _ in range(self.gnome_monitors)],
            '--wayland-display=cookie-cutter-gnome', '--unsafe-mode'], 'gnome-shell')
        self.critical.append(process)
        self.wait(lambda: (self.root / 'cookie-cutter-gnome').is_socket(), 'GNOME socket missing')
        self.env['WAYLAND_DISPLAY'] = 'cookie-cutter-gnome'
        self.parent_env = self.env.copy()
        self.wait(lambda: self.gnome('true', check=False), 'Private GNOME Shell D-Bus missing', timeout=30)
        # Shell exports D-Bus before its startup overview animation completes.
        # Hiding it earlier can be undone by runStartupAnimation(), so wait for
        # the owned Shell's startup fence before changing its test appearance.
        self.wait(lambda: self.gnome("(await import('resource:///org/gnome/shell/ui/main.js')).layoutManager._startingUp===false"),
                  'Private GNOME Shell startup did not complete', timeout=30)
        self.gnome('''(async()=>{
            const {default:Clutter}=await import('gi://Clutter');
            const Main=await import('resource:///org/gnome/shell/ui/main.js');
            new Gio.Settings({schema_id:'org.gnome.desktop.interface'}).set_boolean('enable-animations',false);
            // A newly created virtual pointer begins at (0, 0). Its first
            // motion can activate Shell's hot corner and route later drag
            // events to the overview instead of the native client.
            new Gio.Settings({schema_id:'org.gnome.desktop.interface'}).set_boolean('enable-hot-corners',false);
            const bg=new Gio.Settings({schema_id:'org.gnome.desktop.background'});
            for(const key of ['picture-uri','picture-uri-dark'])
                bg.set_string(key,'file://'+GLib.getenv('HOME')+'/background.ppm');
            Main.overview.hide();
            const seat=global.stage.get_context().get_backend().get_default_seat();
            global._cookieCutterPointer=seat.create_virtual_device(Clutter.InputDeviceType.POINTER_DEVICE);
            global._cookieCutterKeyboard=seat.create_virtual_device(Clutter.InputDeviceType.KEYBOARD_DEVICE);
            global._cookieCutterPointer.notify_absolute_motion(GLib.get_monotonic_time(),700,500);
            return true;
        })()''')
        self.wait(lambda: self.gnome("!(await import('resource:///org/gnome/shell/ui/main.js')).overview.visible"),
                  'GNOME overview remained open')

    def key(self, key, ctrl=False, shift=False, alt=False):
        if self.name == 'plasma':
            self.run(['xdotool', 'key', '--clearmodifiers',
                      ('ctrl+' if ctrl else '') + ('shift+' if shift else '') + ('alt+' if alt else '') + key], check=True)
        elif self.name == 'gnome':
            codes = {'Home': 65360, 'Right': 65363, 'Escape': 65307, 'Delete': 65535,
                     'Return': 65293, 'Tab': 65289, 'F4': 65473}
            code = codes.get(key, ord(key) if len(key) == 1 else None)
            assert code is not None, key
            modifiers = ([65507] if ctrl else []) + ([65505] if shift else []) + ([65513] if alt else [])
            self.gnome('''(async()=>{const {default:C}=await import('gi://Clutter');const t=GLib.get_monotonic_time();''' +
                       ''.join(f'global._cookieCutterKeyboard.notify_keyval(t,{m},C.KeyState.PRESSED);' for m in modifiers) +
                       f'global._cookieCutterKeyboard.notify_keyval(t+1000,{code},C.KeyState.PRESSED);'
                       f'global._cookieCutterKeyboard.notify_keyval(t+2000,{code},C.KeyState.RELEASED);' +
                       ''.join(f'global._cookieCutterKeyboard.notify_keyval(t+3000,{m},C.KeyState.RELEASED);' for m in reversed(modifiers)) +
                       'return true;})()')
        else:
            codes = {'Home': 102, 'Right': 106, 'Escape': 1, 'Delete': 111, 'Return': 28,
                     'Tab': 15, 'F4': 62, 'c': 46, 'v': 47, 'z': 44, 'a': 30, 's': 31}
            command = f'key {codes[key]} {(4 if ctrl else 0) | (1 if shift else 0) | (8 if alt else 0)}'
            self.inputs.stdin.write(command + '\n')
            self.inputs.stdin.flush()
            assert self.line(self.inputs.stdout) == 'ok', command
        time.sleep(.12)

    def point(self, action, x=None, y=None):
        if self.name == 'plasma':
            command = ['mousemove', str(int(x)), str(int(y))] if action == 'move' else [
                'mousedown' if action == 'press' else 'mouseup', '1']
            self.run(['xdotool', *command], check=True)
        elif self.name == 'gnome':
            self.gnome('''(async()=>{const {default:C}=await import('gi://Clutter');const t=GLib.get_monotonic_time();''' +
                       (f'global._cookieCutterPointer.notify_absolute_motion(t,{x},{y});' if x is not None else '') +
                       (f'global._cookieCutterPointer.notify_button(t+1000,1,C.ButtonState.{"PRESSED" if action == "press" else "RELEASED"});' if action in ('press', 'release') else '') +
                       'return true;})()')
        else:
            command = f'move {int(x)} {int(y)} {WIDTH} {HEIGHT}' if action == 'move' else ('button 1' if action == 'press' else 'button 0')
            self.inputs.stdin.write(command + '\n')
            self.inputs.stdin.flush()
            assert self.line(self.inputs.stdout) == 'ok', command
        time.sleep(.12)

    def click(self, x, y):
        self.point('move', x, y)
        self.point('press')
        self.point('release')

    def screenshot(self, name):
        path = self.report / (name + '.png')
        if self.name == 'plasma':
            from Xlib import display, X
            connection = display.Display(self.env['DISPLAY'])
            try:
                root = connection.screen().root
                raw = root.get_image(0, 0, WIDTH, HEIGHT, X.ZPixmap, 0xffffffff)
                Image.frombytes('RGB', (WIDTH, HEIGHT), raw.data, 'raw', 'BGRX').save(path)
            finally:
                connection.close()
        elif self.name == 'gnome':
            temporary = self.root / 'screenshot.png'
            temporary.unlink(missing_ok=True)
            self.run(['gjs', '-m', str(PROJECT / 'tests/native/gnome-control.js'), 'screenshot', str(temporary)], check=True)
            shutil.copyfile(temporary, path)
        else:
            self.run(['grim', '-s', '1', str(path)], env=self.parent_env, check=True)
        with Image.open(path) as image:
            return image.convert('RGB')

    def close(self, grace=1):
        for process in reversed(self.processes):
            with suppress(ProcessLookupError):
                os.killpg(process.pid, signal.SIGTERM)
            try:
                process.wait(timeout=grace)
            except subprocess.TimeoutExpired:
                pass
            # The leader can exit first; its group may still contain descendants.
            with suppress(ProcessLookupError):
                os.killpg(process.pid, signal.SIGKILL)
            process.wait(timeout=5)
            for stream in (process.stdin, process.stdout):
                if stream is not None:
                    stream.close()
        self.processes.clear()
        for log in self.logs:
            log.close()
        self.logs.clear()
