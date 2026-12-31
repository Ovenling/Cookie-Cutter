"""Enter must stay with the overlay until release, including keypad and Ctrl+Enter."""
import json
import re
import subprocess
import time


def check(args, env, report, pointer, selector, buffer, response, editor):
    assert args.wtype and pointer, 'copy-key-release requires keyboard and pointer helpers'
    while buffer or selector.select(.05):
        response()
    # The screenshot overlay must own Enter even before the first pointer click.
    subprocess.run([args.wtype, '-k', 'Return'], env=env, check=True, timeout=3)
    assert buffer or selector.select(2), 'overlay did not acquire keyboard focus on opening'
    first = response()
    assert first['kind'] == 'key-pressed' and first['keysym'] == 65293, first
    # Focus the canvas for the held-key regression independently of startup focus.
    pointer.stdin.write(b'2200 650 press\n2200 650 release\n')
    pointer.stdin.flush()
    time.sleep(.15)
    while buffer or selector.select(.05):
        response()
    cases = [('Return', False, 65293, 28), ('KP_Enter', False, 65421, 96),
             ('Return', True, 65293, 28), ('KP_Enter', True, 65421, 96),
             ('both', False, 65293, 96)]
    for name, control, keysym, release_code in cases:
        command = [args.wtype]
        if control:
            command += ['-M', 'ctrl']
        if name == 'both':
            command += ['-P', 'Return', '-P', 'KP_Enter', '-s', '180',
                        '-p', 'Return', '-s', '650', '-p', 'KP_Enter']
        else:
            command += ['-P', name, '-s', '650']
        if control:
            # Keep the modifiers from the press even if Ctrl is released first.
            command += ['-m', 'ctrl']
        if name != 'both':
            command += ['-p', name]
        trace = report/f'key-{name}-{control}.wayland'
        log = trace.open('wb')
        held = subprocess.Popen(command, env={**env, 'WAYLAND_DEBUG': 'client'}, stderr=log)
        try:
            # Neither an early copy nor a repeated copy may reach the daemon
            # while the key is still down.
            assert not buffer and not selector.select(.35), 'copy dispatched before Enter release'
            value = response()
            # Check the actual Wayland release request, not just an elapsed
            # interval: a dispatch late in the hold must still fail this test.
            assert re.search(r'\.key\(\d+, '+str(release_code)+r', 0\)', trace.read_text()), \
                'copy dispatched before the keyboard sent its final Enter release'
            assert value['kind'] == 'key-pressed' and value['keysym'] == keysym, value
            assert value['control'] == control, value
            held.wait(timeout=3)
            assert not buffer and not selector.select(.15), 'duplicate copy shortcut'
            assert editor.poll() is None
        finally:
            if held.poll() is None:
                held.kill()
                held.wait()
            log.close()
    (report/'copy-key-release.json').write_text(json.dumps({'held_enter': True,
        'keypad_enter': True, 'ctrl_enter': True, 'overlapping_enter': True,
        'startup_focus': True, 'copies': len(cases)}, indent=2)+'\n')
