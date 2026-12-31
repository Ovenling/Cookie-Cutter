"""Verify the production controller's padding preview on a private compositor."""
import hashlib
import json
import math
import subprocess
import time
from geometry import widgets


def check(args, env, report, button, cursor, drag, until):
    assert args.grim, '--grim is required for padding pixel checks'
    scale = args.scale

    def snapshot(name):
        time.sleep(.15)
        path = report / (name + '.png')
        subprocess.run([args.grim, '-o', 'HEADLESS-1', str(path)], env=env, check=True, timeout=10)
        # Keep the visual evidence and pixel assertions on the same capture.
        pixels = subprocess.check_output([args.magick, str(path), '-depth', '8', 'rgb:-'], env=env, timeout=10)
        width, height = round(1280 * scale), round(720 * scale)
        assert len(pixels) == width * height * 3

        def pixel(x, y):
            offset = (round(y * scale) * width + round(x * scale)) * 3
            return tuple(pixels[offset:offset + 3])
        return pixel

    def padding(value):
        x1, y1, x2, y2 = widgets(report / 'fixture.stderr', 'HEADLESS-1', 'Padding')['Padding']
        values = [0, 4, 8, 16, 32, 48, 64, 128]
        stop = values.index(value)
        # egui's circular handle centers travel between these inset endpoints.
        radius = (y2 - y1) / 2.5
        x = round(x1 + radius + (x2 - x1 - 2 * radius) * stop / (len(values) - 1))
        y = round((y1 + y2) / 2)
        cursor(x, y, 'press')
        cursor(x, y, 'release')
        cursor(1200, 650)

    source = (40, 80, 120)
    button('Region')
    drag(100, 230, 560, 550)
    drag(730, 300, 1130, 600)
    for _ in range(4):
        cursor(1200, 650, 'scroll-up')
    button('Select')
    cursor(300, 450, 'press')
    cursor(300, 450, 'release')
    cursor(1200, 650, 'scroll-up')
    pixels = snapshot('padding-32')
    assert pixels(300, 450) == source, ('region interior was tinted', pixels(300, 450))
    margin = pixels(90, 450)
    outside = pixels(50, 450)
    assert margin[0] < source[0] and margin[1] > source[1] and margin[2] > source[2], margin
    assert all(outside[i] < source[i] for i in range(3)), outside

    # Copy, Save and Pin use identical content; no cyan tint, boundaries,
    # badge, handles or legend may leak into any destination.
    padding(128)
    expected_width = min(round(1280 * scale), math.ceil(1130 * scale) + 128) - max(0, math.floor(100 * scale) - 128)
    expected_height = min(round(720 * scale), math.ceil(600 * scale) + 128) - max(0, math.floor(230 * scale) - 128)
    for action in ['Copy', 'Save', 'Pin']:
        button(action)
        event = until('finalize')
        assert (event['action'], event['width'], event['height']) == (action, expected_width, expected_height), event
        until('failed')
    payloads = [(report / ('export-' + str(i) + '.png')).read_bytes() for i in [1, 2, 3]]
    assert payloads[0] == payloads[1] == payloads[2], 'destination pixels differ'

    padding(0)
    pixels = snapshot('padding-0')
    assert pixels(90, 450) == outside, 'zero padding left a highlighted margin'
    button('Region')
    for _ in range(6):
        cursor(1200, 650, 'scroll-up')
    pixels = snapshot('padding-64')
    assert pixels(100 - 48 / scale, 450) == margin, 'padding did not grow in export pixels'
    for _ in range(3):
        cursor(1200, 650, 'scroll-up')
    pixels = snapshot('padding-128')
    assert pixels(100 - 96 / scale, 450) == margin, '128 px padding was not applied'
    for _ in range(9):
        cursor(1200, 650, 'scroll-down')
    pixels = snapshot('padding-wheel-0')
    assert pixels(90, 450) == outside, 'wheel did not stop at zero padding'

    button('Select')
    padding(32)
    cursor(900, 430, 'press')
    cursor(900, 430, 'release')
    drag(900, 430, 750, 430)
    pixels = snapshot('padding-overlap')
    assert pixels(570, 440) == margin, ('overlap tint accumulated', pixels(570, 440), margin)
    assert pixels(550, 440) == source, 'neighbor padding tinted an original region'
    assert pixels(560 + 32 / scale, 440) == source, 'internal padding border appeared in the merged union'

    # The padded band has no move/resize hit target: dragging it adds a region.
    button('Region')
    drag(80, 400, 60, 430)
    button('Undo')
    pixels = snapshot('padding-after-margin-drag-undo')
    assert pixels(300, 450) == source, 'dragging padding moved the original region'

    # Clip at the real captured monitor edge rather than enlarging the source.
    button('Select')
    padding(128)
    cursor(300, 450, 'press')
    cursor(300, 450, 'release')
    drag(300, 450, 210, 450)
    pixels = snapshot('padding-clipped')
    assert pixels(3, 440) == margin, 'clipped padding failed to reveal source'
    button('Copy')
    until('finalize')
    finished = until('finished')
    assert finished['regions'] == 2 and finished['unmap_confirmed'], finished
    released = until('released')
    assert released['image_bytes'] == 0, released
    result = {
        'native_wayland': True, 'scale': scale,
        'region_wheel_padding_and_limits': True,
        'non_region_wheel_preserves_padding': True,
        'padding_0_32_64_128': True, 'overlap_tinted_once': True,
        'original_interiors_untinted': True, 'no_internal_union_borders': True,
        'padding_is_not_a_transform_target': True, 'monitor_edge_clipping': True,
        'copy_save_pin_identical': True,
        'export_sha256': hashlib.sha256(payloads[0]).hexdigest(),
        'export_dimensions': [expected_width, expected_height],
        'unmap_confirmed': True, 'released_image_bytes': 0,
    }
    (report / 'result.json').write_text(json.dumps(result, indent=2) + '\n')
    print(json.dumps(result))
