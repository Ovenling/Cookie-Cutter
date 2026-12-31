"""Native marker hit targets and decoded locations for supplied crowded fixtures."""
import json, subprocess, time
from geometry import center, widgets


def check(args, env, runtime, report, names, scene, send, response, fill, buffer, editor, pointer, snapshot, close):
    assert pointer is not None and args.wl_paste
    from pathlib import Path
    expected = json.loads(Path(args.qr_expected).read_text())
    log = report/'editor.stderr'
    def click(x,y):
        for action in ['press','release']:
            pointer.stdin.write(f'{round(x)} {round(y)} {action}\n'.encode())
            pointer.stdin.flush(); time.sleep(.08)
    def button(label): click(*center(log,names[0],label))
    def wait(label):
        deadline = time.monotonic()+20
        while label not in widgets(log,names[0]):
            assert editor.poll() is None,log.read_text()[-2000:]
            if time.monotonic()>deadline: raise TimeoutError(label)
            time.sleep(.03)
    def copy_action():
        deadline = time.monotonic()+20
        while True:
            geometry = widgets(log,names[0])
            for label in ['Copy link','Copy text']:
                if label in geometry:return label
            if time.monotonic()>deadline:raise TimeoutError('QR copy action')
            time.sleep(.03)
    button('QR')
    while response()['kind'] != 'activate-tool': pass
    time.sleep(.25)
    geometry = widgets(log,names[0])
    assert not any(label.startswith('QR code ') for label in geometry),geometry
    assert 'QR scope' not in geometry and 'Scan again' not in geometry
    assert 'QR result' not in geometry
    snapshot('qr-ready')
    for x,y,action in [(30,190,'press'),(1100,610,'move'),(1100,610,'release')]:
        pointer.stdin.write(f'{x} {y} {action}\n'.encode());pointer.stdin.flush();time.sleep(.08)
    wait(f'QR marker {len(expected)}');copy_action()
    time.sleep(.2)
    geometry = widgets(log,names[0])
    actual_count = sum(label.startswith('QR code ') for label in geometry)
    assert actual_count == len(expected), (actual_count,len(expected),geometry)
    snapshot('qr-crowded')
    for title in ['Next code','Previous code','Dismiss QR result']:
        rect = widgets(log,names[0])[title]
        assert rect[2]-rect[0]>=32 and rect[3]-rect[1]>=32,(title,rect)
    observed = []
    for index in range(1,len(expected)+1):
        wait(f'QR marker {index}')
        badge = widgets(log,names[0])[f'QR marker {index}']
        # The outer visible part of the circle used to fall outside the hit area.
        click(badge[0]+2,(badge[1]+badge[3])/2)
        wait(f'QR selected {index}')
        button(copy_action());time.sleep(.1)
        text = subprocess.check_output([args.wl_paste,'--no-newline'],env=env,timeout=5).decode()
        match = next((code for code in expected if code['text']==text),None)
        assert match is not None,text
        bounds = widgets(log,names[0])[f'QR code {index}']
        for actual,wanted in zip(bounds,match['bounds']):
            assert abs(actual-wanted)<6,(text,bounds,match['bounds'])
        popup = widgets(log,names[0])['QR result']
        panel = widgets(log,names[0])['panel']
        assert popup[1] >= panel[3] and popup[3] <=720, (popup,panel)
        assert popup[0] >=0 and popup[2] <=1280,popup
        assert popup[2] <= bounds[0] or bounds[2] <= popup[0] or popup[3] <= bounds[1] or bounds[3] <= popup[1], (popup,bounds,'popup covers selected code')
        observed.append(text)
        snapshot(f'qr-selected-{index}')
        if 'express.adobe.com' in text:snapshot('qr-mirrored-adobe')
    assert len(set(observed)) == len(expected),(observed,expected)
    assert not (runtime/'uri-requests.json').exists(), 'scan/copy opened a link'
    close();editor.wait(timeout=10);assert editor.returncode==0
    (report/'result.json').write_text(json.dumps({'codes':observed,'all_markers_clicked':True,'locations_verified':True,'selection_required':True,'popup_controls_at_least_32px':True},indent=2)+'\n')
