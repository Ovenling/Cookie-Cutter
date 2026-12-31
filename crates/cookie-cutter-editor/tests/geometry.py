"""Read opt-in, final-layout widget geometry emitted by the private helper."""
import json
import time


def widgets(log, output, required='panel'):
    deadline = time.monotonic() + 10
    while time.monotonic() < deadline:
        latest = None
        for line in log.read_text(errors='replace').splitlines():
            if line.startswith('Cookie Cutter test geometry: '):
                try:
                    event = json.loads(line.removeprefix('Cookie Cutter test geometry: '))
                except json.JSONDecodeError:
                    continue  # A concurrently written final line may be incomplete.
                if event['output'] == output:
                    latest = event['widgets']
        if latest is not None and required in latest:
            return latest
        time.sleep(.02)
    raise TimeoutError(f'geometry for {output}/{required} in {log}')


def center(log, output, label, offset_x=0):
    x1, y1, x2, y2 = widgets(log, output, label)[label]
    return round(offset_x + (x1 + x2) / 2), round((y1 + y2) / 2)
