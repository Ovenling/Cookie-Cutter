"""Pixel and key-sequence regression on controller.py's private Wayland fixture."""
import json
import math
import subprocess
import time

from geometry import widgets


def check(args, env, report, button, cursor, drag):
    assert args.grim, '--selection-rotation requires --grim'
    assert 'DISPLAY' not in env

    def snapshot(name):
        subprocess.run([args.grim, '-o', 'HEADLESS-1', str(report / (name + '.png'))],
                       env=env, check=True, timeout=5)

    def angle():
        image = subprocess.check_output([args.grim, '-t', 'ppm', '-o', 'HEADLESS-1', '-'],
                                        env=env, timeout=5)
        _, pixels = image.split(b'\n255\n', 1)
        points = []
        for y in range(250, 620):
            for x in range(220, 600):
                i = (y * 1280 + x) * 3
                # The animated white selection outline blends into aligned
                # red edges. Keep those lighter reds while excluding chrome
                # and the synthetic blue background.
                if pixels[i] > 100 and pixels[i] > pixels[i + 1] + 20 and pixels[i] > pixels[i + 2] + 20:
                    points.append((x, y))
        assert len(points) > 100, ('missing rectangle', len(points))
        count = len(points)
        mx = sum(x for x, _ in points) / count
        my = sum(y for _, y in points) / count
        xx = sum((x - mx) ** 2 for x, _ in points)
        yy = sum((y - my) ** 2 for _, y in points)
        xy = sum((x - mx) * (y - my) for x, y in points)
        return math.degrees(math.atan2(2 * xy, xx - yy)) / 2

    def expect_angle(expected):
        actual = angle()
        assert abs(actual - expected) < 1.0, (actual, expected)
        return actual

    def key(*arguments):
        subprocess.run([args.wtype, *arguments], env=env, check=True, timeout=5)
        time.sleep(.15)

    def rotation_cursor():
        widgets(report / 'fixture.stderr', 'HEADLESS-1', 'Rotation cursor')

    button('Shapes')
    button('Rectangle')
    drag(300, 400, 500, 480)
    cursor(288, 388)
    rotation_cursor()
    snapshot('new-selection-rotation-cursor')
    cursor(288, 388, 'press')
    cursor(329, 339)  # Approximately 30 degrees around (400, 440).
    free = expect_angle(30.0)
    snapshot('free-rotation')

    held = subprocess.Popen([args.wtype, '-M', 'shift', '-s', '1000', '-m', 'shift'], env=env)
    try:
        time.sleep(.25)
        snapped = expect_angle(45.0)
        snapshot('shift-snapped-rotation')
    finally:
        held.wait(timeout=3)
    time.sleep(.15)
    expect_angle(free)  # Releasing Shift updates a stationary pointer.
    cursor(329, 339, 'release')
    expect_angle(free)
    snapshot('committed-rotation')
    key('-M', 'ctrl', '-k', 'z', '-m', 'ctrl')
    expect_angle(0.0)
    key('-M', 'ctrl', '-M', 'shift', '-k', 'z', '-m', 'shift', '-m', 'ctrl')
    expect_angle(free)
    key('-M', 'ctrl', '-k', 'z', '-m', 'ctrl')

    # Explicitly reactivate Rectangle to clear selection, then select by a
    # marquee while V is held. The following corner drag must still rotate.
    button('Rectangle')
    button('Rectangle')
    held = subprocess.Popen([args.wtype, '-P', 'v', '-s', '1200', '-p', 'v'], env=env)
    try:
        time.sleep(.2)
        drag(250, 350, 550, 530)
    finally:
        held.wait(timeout=3)
    time.sleep(.15)
    cursor(288, 388)
    rotation_cursor()
    snapshot('selection-after-v-release')
    drag(288, 388, 329, 339)
    expect_angle(free)

    result = {'native_wayland': True, 'newly_drawn_rotation_cursor': True,
              'free_rotation_degrees': free, 'shift_snapped_degrees': snapped,
              'stationary_shift_toggle': True, 'undo_redo': True,
              'held_v_marquee_selection_preserved': True}
    (report / 'result.json').write_text(json.dumps(result, indent=2) + '\n')
    print(json.dumps(result))
