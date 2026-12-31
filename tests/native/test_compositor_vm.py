"""Small real-behavior checks for the owned virtual-GPU fixture."""
import ast
import os
from pathlib import Path
import tempfile
import signal
import sys
import time
import unittest


class VirtualGpuTests(unittest.TestCase):
    def test_guest_environment_keeps_only_guest_resources(self):
        from compositor_vm import guest_environment
        source = {'PATH': '/nix/store/tools/bin', 'LD_LIBRARY_PATH': '/nix/store/libs/lib',
                  'COOKIE_CUTTER_TEST_MESA': '/nix/store/mesa',
                  'COOKIE_CUTTER_TEST_FONTCONFIG_FILE': '/nix/store/fonts.conf',
                  'DBUS_SESSION_BUS_ADDRESS': 'unix:path=/host/bus',
                  'WAYLAND_DISPLAY': 'host-wayland', 'DISPLAY': ':0',
                  'HOME': '/host/home', 'GALLIUM_DRIVER': 'host-driver',
                  'FONTCONFIG_FILE': '/etc/fonts/fonts.conf', 'EGL_PLATFORM': 'x11'}
        env = guest_environment(source)
        self.assertEqual(env['FONTCONFIG_FILE'], '/nix/store/fonts.conf')
        self.assertFalse('EGL_PLATFORM' in env)
        for secret in ('DBUS_SESSION_BUS_ADDRESS', 'WAYLAND_DISPLAY', 'DISPLAY', 'HOME', 'GALLIUM_DRIVER'):
            self.assertNotIn(secret, env)
        self.assertEqual(env['PATH'], source['PATH'])
        self.assertEqual(env['LD_LIBRARY_PATH'], source['LD_LIBRARY_PATH'])

    def test_guest_clients_select_virtual_gpu_instead_of_guest_llvmpipe(self):
        from compositor_vm import GUEST
        from session import Session
        # Execute the actual generated guest class without its privileged boot.
        definition = next(node for node in ast.parse(GUEST).body
                          if isinstance(node, ast.ClassDef) and node.name == 'GuestSession')
        namespace = {'Session': Session}
        exec(compile(ast.Module(body=[definition], type_ignores=[]), '<guest-session>', 'exec'), namespace)
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            (root / 'runtime').mkdir()
            (root / 'report').mkdir()
            session = namespace['GuestSession'](root / 'runtime', root / 'report', Path('/unused'))
            try:
                self.assertFalse('LIBGL_ALWAYS_SOFTWARE' in session.env)
                self.assertFalse('GALLIUM_DRIVER' in session.env)
            finally:
                session.close()

    def test_guest_deadline_accounts_for_cold_virtual_machine_io(self):
        from compositor_vm import GUEST
        from session import Session
        class WithoutDesktop(Session):
            def start(self, name):
                return name
        definition = next(node for node in ast.parse(GUEST).body
                          if isinstance(node, ast.ClassDef) and node.name == 'GuestSession')
        namespace = {'Session': WithoutDesktop}
        exec(compile(ast.Module(body=[definition], type_ignores=[]), '<guest-session>', 'exec'), namespace)
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            (root / 'runtime').mkdir()
            (root / 'report').mkdir()
            session = namespace['GuestSession'](root / 'runtime', root / 'report', Path('/unused'))
            config = session.root / 'config/ing.ovenl.cookie_cutter/config.toml'
            config.parent.mkdir()
            config.write_text('[capture]\npreferred_backend = "auto"\n')
            try:
                session.start('mangowc')
                import tomllib
                parsed = tomllib.loads(config.read_text())
                self.assertEqual(parsed['capture'].get('capture_timeout_ms'), 10000)
                self.assertEqual(parsed['capture']['preferred_backend'], 'auto')
            finally:
                session.close()

    def test_binary_copy_omits_unrelated_files_and_retains_store_wrappers(self):
        from compositor_vm import copy_binaries
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            source, destination = root / 'source', root / 'guest'
            source.mkdir()
            for name in ('cookie-cutter', 'cookie-cutterd', 'cookie-cutter-editor', 'libcookie_cutter_gui.so'):
                (source / name).write_text(name)
                (source / name).chmod(0o755)
            (source / '.cookie-cutterd-wrapped').symlink_to('/nix/store/example/bin/daemon')
            (source / 'unrelated-secret').write_text('do not export')
            copy_binaries(source, destination)
            self.assertEqual((destination / 'cookie-cutter').read_text(), 'cookie-cutter')
            self.assertTrue((destination / 'libcookie_cutter_gui.so').is_file())
            self.assertTrue(os.access(destination / 'cookie-cutter', os.X_OK))
            self.assertTrue((destination / '.cookie-cutterd-wrapped').is_symlink())
            self.assertNotIn('unrelated-secret', [p.name for p in destination.iterdir()])

    def test_qemu_exports_only_store_read_only_and_owned_work(self):
        from compositor_vm import qemu_command
        command = qemu_command(Path('/tmp/private run'), Path('/tmp/private run/initrd'),
                               {'COOKIE_CUTTER_TEST_VM_QEMU': '/nix/store/qemu/bin/qemu',
                                'COOKIE_CUTTER_TEST_VM_KERNEL': '/nix/store/kernel'})
        self.assertEqual(command[command.index('-machine') + 1], 'q35,accel=tcg')
        self.assertEqual(command[command.index('-nic') + 1], 'none')
        exports = [command[i + 1] for i, item in enumerate(command) if item == '-virtfs']
        self.assertEqual(len(exports), 2)
        self.assertIn('path=/nix/store,mount_tag=store,security_model=none,readonly=on', exports[0])
        self.assertIn('path=/tmp/private run/work,mount_tag=work,security_model=none', exports[1])
        self.assertFalse(any('/dev/' in item or 'kvm' in item for item in command))
        with self.assertRaises(ValueError):
            qemu_command(Path('/tmp/comma,path'), Path('/tmp/initrd'), {})


class ProcessGroupCleanupTests(unittest.TestCase):
    def test_cleanup_kills_term_resistant_descendant_after_leader_exits(self):
        from session import Session
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            (root / 'runtime').mkdir()
            (root / 'report').mkdir()
            session = Session(root / 'runtime', root / 'report', Path('/unused'))
            child_file = root / 'descendant.pid'
            child = "import os,signal,time;signal.signal(signal.SIGTERM,signal.SIG_IGN);open(" + repr(str(child_file)) + ", 'w').write(str(os.getpid()));time.sleep(60)"
            leader = "import subprocess,sys;subprocess.Popen([sys.executable,'-c'," + repr(child) + "])"
            process = session.launch([sys.executable, '-c', leader], 'owned-leader')
            descendant = None
            try:
                deadline = time.monotonic() + 5
                while not child_file.exists() and time.monotonic() < deadline:
                    time.sleep(.01)
                self.assertTrue(child_file.exists(), 'Owned descendant did not start')
                descendant = int(child_file.read_text())
                self.assertEqual(os.getpgid(descendant), process.pid)
                self.assertEqual(process.wait(timeout=5), 0)
                self.assertIsNotNone(process.poll(), 'Leader must exit before cleanup')
                session.close(grace=.05)
                deadline = time.monotonic() + 5
                while time.monotonic() < deadline:
                    try:
                        state = Path(f'/proc/{descendant}/stat').read_text().split(') ')[1][0]
                    except FileNotFoundError:
                        break
                    if state == 'Z':
                        break
                    time.sleep(.01)
                else:
                    self.fail('Term-resistant descendant survived owned group cleanup')
                self.assertEqual(session.processes, [])
                self.assertEqual(session.logs, [])
                self.assertTrue(process.stdout is None or process.stdout.closed)
            finally:
                session.close(grace=.05)
                if descendant is not None:
                    try:
                        os.kill(descendant, signal.SIGKILL)
                    except ProcessLookupError:
                        pass


if __name__ == '__main__':
    unittest.main()
