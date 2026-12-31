"""Owned MangoWC virtio/virgl fixture independent of active host GPU drivers."""
import gzip
import json
import lzma
import os
from pathlib import Path
import platform
import re
import shutil
import stat
import subprocess
import sys
import tempfile
import traceback

from session import PROJECT, Session


GUEST = r'''
from pathlib import Path
import json, os, shutil, signal, sys, traceback
os.environ.clear()
os.environ.update(json.loads(Path('/work/env.json').read_text()))
os.environ.update(HOME='/tmp', XDG_RUNTIME_DIR='/tmp', PYTHONUNBUFFERED='1')
print('GUEST_DRI', os.listdir('/dev/dri'), flush=True)
Path('/dev/shm').mkdir(mode=0o1777, exist_ok=True)
Path('/dev/shm').chmod(0o1777)
for device in Path('/dev/dri').iterdir(): device.chmod(0o666)
owner = os.stat('/work')
os.setgroups([])
os.setgid(owner.st_gid)
os.setuid(owner.st_uid)
sys.path.insert(0, '/work/project/tests/native')
from session import Session
from compositors import qualify

class GuestSession(Session):
    def __init__(self, *args, **kwargs):
        super().__init__(*args, **kwargs)
        # Software LLVM runs on the host behind virgl. Guest EGL clients must
        # select virtio_gpu rather than compiling/rendering with guest LLVM.
        for key in ('LIBGL_ALWAYS_SOFTWARE', 'GALLIUM_DRIVER'):
            self.env.pop(key, None)

    def start(self, name):
        # TCG and cold read-only-store page faults need a virtual-machine budget.
        # 10s remains within the native capture API's supported timeout range.
        config = self.root / 'config/ing.ovenl.cookie_cutter/config.toml'
        if config.exists():
            config.write_text(config.read_text().replace('[capture]\n',
                '[capture]\ncapture_timeout_ms = 10000\n'))
        return super().start(name)

    def launch(self, command, tag, **kwargs):
        if tag in ('sway', 'mangowc'):
            env = kwargs.get('env', self.env).copy()
            for key in ('WLR_RENDERER_FORCE_SOFTWARE', 'LIBGL_ALWAYS_SOFTWARE', 'GALLIUM_DRIVER'):
                env.pop(key, None)
            env.update(WLR_RENDER_DRM_DEVICE='/dev/dri/renderD128',
                WLR_RENDERER_ALLOW_SOFTWARE='1', WLR_RENDERER='gles2',
                GBM_BACKENDS_PATH=env['COOKIE_CUTTER_TEST_MESA'] + '/lib/gbm')
            kwargs['env'] = env
            command = command + ['-d']
        return super().launch(command, tag, **kwargs)

result = {'compositor':'mangowc', 'status':'failed', 'checks':[]}
native_report = Path('/tmp/native')
try:
    binaries = Path('/work/bin')
    result = qualify('mangowc', native_report, binaries,
                     Path('/work/project/target/native-input/native-input'),
                     skip_copy=bool(os.environ.pop('COOKIE_CUTTER_VM_SKIP_COPY', '')),
                     session_class=GuestSession,
                     client_egl_platform=os.environ.pop('COOKIE_CUTTER_VM_CLIENT_EGL_PLATFORM', None))
except BaseException as error:
    result['error'] = str(error)
    traceback.print_exc()
finally:
    # Active logs are local: concurrent 9p reads/writes can return ENODATA and
    # high-volume protocol traces would otherwise contend with virtual graphics.
    if native_report.exists():
        shutil.copytree(native_report, Path('/work/native'))
    result['runtime'] = 'virtual-gpu-vm'
    result.setdefault('limitations', []).append('VM uses a 10000ms capture and mapping timeout for TCG and cold store I/O')
    Path('/work/result.json').write_text(json.dumps(result, indent=2) + '\n')
    print('GUEST_RESULT', json.dumps(result), flush=True)
    os.sync()
    Path('/work/finished').write_text('yes\n')
    os.sync()
    while True: signal.pause()
'''


def initramfs(report):
    """Make a small boot archive from pinned tools and queried kernel modules."""
    env = os.environ
    kernel = Path(env['COOKIE_CUTTER_TEST_VM_KERNEL'])
    module_root = Path(env['COOKIE_CUTTER_TEST_VM_MODULES'])
    files, directories = {}, {'dev', 'proc', 'sys', 'tmp', 'work', 'nix', 'nix/store', 'bin', 'modules', 'etc'}

    def add(path, destination=None):
        path = Path(path)
        name = (destination or str(path)).lstrip('/')
        files[name] = (path.read_bytes(), stat.S_IFREG | (path.stat().st_mode & 0o777))
        directories.update(str(p) for p in Path(name).parents if str(p) != '.')

    for name in ('MOUNT', 'INSMOD'):
        tool = env['COOKIE_CUTTER_TEST_VM_' + name]
        add(tool, '/bin/' + name.lower())
        dependencies = subprocess.run(['ldd', tool], check=True, capture_output=True, text=True).stdout
        for dependency in set(re.findall(r'/[^\s()]+', dependencies)):
            add(dependency)
    add(env['COOKIE_CUTTER_TEST_VM_SHELL'], '/bin/sh')
    modules = []
    for module in ('virtio_pci', 'virtio_gpu', '9pnet_virtio', '9p'):
        query = subprocess.run([env['COOKIE_CUTTER_TEST_VM_MODPROBE'], '--show-depends',
            '-d', str(module_root), '-S', env['COOKIE_CUTTER_TEST_VM_KERNEL_VERSION'], module],
            capture_output=True, text=True)
        if query.returncode:
            raise RuntimeError(f'Cannot query VM module {module}: {query.stderr}')
        for line in query.stdout.splitlines():
            if line.startswith('insmod ') and line.split()[1] not in modules:
                modules.append(line.split()[1])
    for index, source in enumerate(modules):
        data = Path(source).read_bytes()
        if source.endswith('.xz'): data = lzma.decompress(data)
        elif source.endswith('.gz'): data = gzip.decompress(data)
        elif source.endswith('.zst'):
            from compression import zstd
            data = zstd.decompress(data)
        files[f'modules/{index}.ko'] = (data, stat.S_IFREG | 0o644)
    commands = ['#!/bin/sh', 'export PATH=/bin', '/bin/mount -t proc proc /proc',
                '/bin/mount -t sysfs sysfs /sys', '/bin/mount -t devtmpfs devtmpfs /dev']
    commands += [f'/bin/insmod /modules/{i}.ko' for i in range(len(modules))]
    commands += ['/bin/mount -t 9p -o trans=virtio,version=9p2000.L,msize=1048576,ro store /nix/store',
                 '/bin/mount -t 9p -o trans=virtio,version=9p2000.L,msize=1048576 work /work',
                 'exec ' + sys.executable + ' -u /work/guest.py']
    files['init'] = (('\n'.join(commands) + '\n').encode(), stat.S_IFREG | 0o755)
    files['etc/passwd'] = ((f'root:x:0:0:root:/tmp:/bin/sh\ntest:x:{os.getuid()}:{os.getgid()}:test:/tmp:/bin/sh\n').encode(), stat.S_IFREG | 0o644)
    files['etc/group'] = ((f'root:x:0:\nusers:x:{os.getgid()}:test\n').encode(), stat.S_IFREG | 0o644)
    files['etc/machine-id'] = (b'1234567890abcdef1234567890abcdef\n', stat.S_IFREG | 0o644)
    archive = bytearray()

    def entry(name, data, mode, index):
        encoded = name.encode() + b'\0'
        fields = [index, mode, 0, 0, 2 if stat.S_ISDIR(mode) else 1, 0, len(data), 0, 0, 0, 0, len(encoded), 0]
        archive.extend(b'070701' + b''.join(f'{n:08x}'.encode() for n in fields))
        archive.extend(encoded)
        archive.extend(b'\0' * (-len(archive) % 4))
        archive.extend(data)
        archive.extend(b'\0' * (-len(archive) % 4))
    for index, directory in enumerate(sorted(directories, key=lambda p: (p.count('/'), p)), 1):
        entry(directory, b'', stat.S_IFDIR | (0o1777 if directory == 'tmp' else 0o755), index)
    for index, (name, (data, mode)) in enumerate(files.items(), len(directories) + 1):
        entry(name, data, mode, index)
    entry('TRAILER!!!', b'', 0, len(directories) + len(files) + 1)
    path = report / 'initrd'
    path.write_bytes(archive)
    (report / 'vm-inputs.json').write_text(json.dumps({
        'kernel': str(kernel), 'version': env['COOKIE_CUTTER_TEST_VM_KERNEL_VERSION'],
        'qemu': env['COOKIE_CUTTER_TEST_VM_QEMU'], 'module_root': str(module_root), 'modules': modules,
    }, indent=2) + '\n')
    return path


def guest_environment(source):
    """Whitelist immutable resources; no desktop socket, bus or home is exported."""
    keep = ('PATH', 'LD_LIBRARY_PATH', 'GDK_PIXBUF_MODULE_FILE',
            'COOKIE_CUTTER_TEST_MESA', 'LOCALE_ARCHIVE', 'LANG')
    env = {name: source[name] for name in keep if name in source}
    if fontconfig := source.get('COOKIE_CUTTER_TEST_FONTCONFIG_FILE'):
        env['FONTCONFIG_FILE'] = fontconfig
    return env


def copy_binaries(source, destination):
    names = {'cookie-cutter', 'cookie-cutterd', 'cookie-cutter-editor', 'libcookie_cutter_gui.so'}
    wrappers = {'.' + name + '-wrapped' for name in names}
    shutil.copytree(source, destination, symlinks=True,
                    ignore=lambda directory, entries: [name for name in entries
                        if name not in names | wrappers])
    for name in names:
        if not (destination / name).is_file():
            raise FileNotFoundError('Application binary missing: ' + name)


def qemu_command(report, archive, env):
    if ',' in str(report):
        raise ValueError('The VM report path cannot contain a comma')
    return [env['COOKIE_CUTTER_TEST_VM_QEMU'], '-machine', 'q35,accel=tcg',
            '-cpu', 'max', '-smp', '2', '-m', '2048', '-nodefaults', '-no-reboot', '-nic', 'none',
            '-vga', 'none', '-device', 'virtio-gpu-gl-pci', '-display', 'gtk,gl=on,show-menubar=off',
            '-monitor', 'none', '-serial', 'file:' + str(report / 'serial.log'),
            '-kernel', str(Path(env['COOKIE_CUTTER_TEST_VM_KERNEL']) / 'bzImage'),
            '-initrd', str(archive), '-append', 'console=ttyS0 panic=-1 loglevel=5',
            '-virtfs', 'local,path=/nix/store,mount_tag=store,security_model=none,readonly=on',
            '-virtfs', 'local,path=' + str(report / 'work') + ',mount_tag=work,security_model=none']


def qualify_mangowc_vm(report, binaries, driver, skip_copy=False, client_egl_platform=None):
    result = {'compositor': 'mangowc', 'runtime': 'virtual-gpu-vm', 'status': 'failed', 'checks': []}
    report = report.resolve()
    report.mkdir(parents=True, exist_ok=False)
    try:
        if platform.machine() != 'x86_64' or os.getuid() == 0:
            raise RuntimeError('The MangoWC virtual-GPU fixture requires an unprivileged x86_64 host')
        if ',' in str(report):
            raise ValueError('The VM report path cannot contain a comma')
        work = report / 'work'
        work.mkdir()
        project = work / 'project'
        shutil.copytree(PROJECT / 'tests/native', project / 'tests/native', ignore=shutil.ignore_patterns('__pycache__'))
        guest_driver = project / 'target/native-input/native-input'
        guest_driver.parent.mkdir(parents=True)
        shutil.copy2(driver, guest_driver)
        # Store wrappers remain usable via the guest's read-only store export.
        copy_binaries(binaries, work / 'bin')
        env = guest_environment(os.environ)
        if skip_copy:
            env['COOKIE_CUTTER_VM_SKIP_COPY'] = '1'
        if client_egl_platform is not None:
            env['COOKIE_CUTTER_VM_CLIENT_EGL_PLATFORM'] = client_egl_platform
        (work / 'env.json').write_text(json.dumps(env))
        (work / 'guest.py').write_text(GUEST)
        archive = initramfs(report)
        # The private logind fixture accepts only this owned-session prefix.
        with tempfile.TemporaryDirectory(prefix='cookie-cutter-native-comp-') as temporary:
            session = Session(Path(temporary), report, driver)
            try:
                session.start('sway')
                command = qemu_command(report, archive, os.environ)
                (report / 'qemu-command.json').write_text(json.dumps(command, indent=2) + '\n')
                process = session.launch(command, 'qemu', env=session.env | {'GDK_BACKEND': 'wayland'})
                session.critical.append(process)
                session.wait(lambda: (work / 'finished').exists(), 'MangoWC guest did not finish', timeout=300)
                result = json.loads((work / 'result.json').read_text())
                session.screenshot('virtual-gpu')
            finally:
                session.close()
    except Exception as error:
        result.update(status='failed', error=str(error))
        (report / 'failure.txt').write_text(traceback.format_exc())
    (report / 'result.json').write_text(json.dumps(result, indent=2) + '\n')
    return result
