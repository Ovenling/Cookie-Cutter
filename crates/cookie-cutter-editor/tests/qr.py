"""Native QR selection, clipboard and export isolation acceptance checks."""
import json, os, subprocess, time, uuid
from geometry import center, widgets

def check(args, env, runtime, report, names, scene, send, response, fill, buffer, editor, pointer, snapshot, close):
    assert pointer is not None
    log=report/'editor.stderr'
    def cursor(x,y,action='move'):
        pointer.stdin.write(f'{round(x)} {round(y)} {action}\n'.encode());pointer.stdin.flush();time.sleep(.08)
    def click(x,y):cursor(x,y,'press');cursor(x,y,'release')
    def button(label):click(*center(log,names[0],label))
    def wait(label,present=True):
        deadline=time.monotonic()+8
        while (label in widgets(log,names[0])) != present:
            assert editor.poll() is None,log.read_text()[-2000:]
            if time.monotonic()>deadline:raise TimeoutError(label+' '+str(present))
            time.sleep(.03)
    def until(kind):
        for _ in range(100):
            command=response()
            if command['kind']==kind:return command
        raise AssertionError(kind)
    def export(request_id):
        pw,ph=round(1280*args.scale),round(720*args.scale)
        send({'kind':'render-export','request':{'request_id':request_id,'width':pw*3,'height':ph,'origin':{'x':float(args.origin_x),'y':0.},'scale':args.scale,'output_names':names,'objects':[]}})
        result=until('export-ready');assert result['request_id']==request_id,result
        length=pw*3*ph*4
        while len(buffer)<length:fill()
        result=bytes(buffer[:length]);del buffer[:length]
        return result
    # The full captured source is the same before and during QR mode.
    box=widgets(log,names[0])['Padding']
    radius=(box[3]-box[1])/2.5
    click(box[0]+radius+(box[2]-box[0]-2*radius)*4/7,(box[1]+box[3])/2)
    assert until('set-export-padding')['pixels']==32
    baseline=export(20)
    # Q must not interrupt an owned Region drag or suppress its release.
    cursor(40,600,'press');until('canvas-pointer-press')
    subprocess.run([args.wtype,'q'],env=env,check=True,timeout=5)
    time.sleep(.15)
    assert 'Copy link' not in widgets(log,names[0])
    cursor(80,620,'release');until('canvas-pointer-release')
    before_qr=len((report/'commands.jsonl').read_text())
    button('QR');assert until('activate-tool')['tool']=='pointer'
    time.sleep(.25)
    geometry=widgets(log,names[0]);assert 'Copy link' not in geometry and 'QR code 1' not in geometry
    assert 'QR scope' not in geometry and 'Scan again' not in geometry
    cursor(180,250,'press');cursor(1140,600);cursor(1140,600,'release')
    wait('Copy link');wait('QR code 2')
    assert export(21)==baseline,'QR guides/result leaked into export'
    snapshot('qr-multiple')
    first=widgets(log,names[0])['QR code 1']
    assert abs(first[0]-(220+round(6*args.scale)*4/args.scale-6))<2,first
    popup_before=widgets(log,names[0])['QR result']
    copied_at=time.monotonic()
    button('Copy link');wait('Copied');wait('Copy link',False)
    assert widgets(log,names[0])['QR result']==popup_before,'copy feedback grew or moved popup'
    assert widgets(log,names[0])['Copied'][3]-widgets(log,names[0])['Copied'][1]>=32
    snapshot('qr-copied')
    wait('Copy link');wait('Copied',False)
    assert time.monotonic()-copied_at>=2.8,'copy feedback expired before three seconds'
    snapshot('qr-copy-restored')
    # Copy publishes text without terminating the screenshot editor. Read from
    # the compositor's isolated data-control selection if wl-paste is available.
    if args.wl_paste:
        text=subprocess.check_output([args.wl_paste,'--no-newline'],env=env,timeout=5)
        assert text==b'https://example.com/menu',text
    # Keyboard navigation selects another code without forwarding arrow keys
    # to the daemon's region/annotation movement handler.
    cursor(650,650)
    subprocess.run([args.wtype,'-k','Right'],env=env,check=True,timeout=5)
    wait('Copy text');wait('Open link',False)
    button('Copy text')
    if args.wl_paste:
        assert subprocess.check_output([args.wl_paste,'--no-newline'],env=env,timeout=5).decode()=='Hello, QR! Привет'
    snapshot('qr-text')
    # Blank drawn area: no backend canvas press/release and no document mutation.
    cursor(40,220,'press');cursor(150,260);cursor(150,260,'release')
    wait('QR code 1',False);time.sleep(.2);snapshot('qr-empty')
    assert export(22)==baseline
    # A crop of the second code scans just that code, independent of regions.
    cursor(835,285,'press');cursor(1125,560);cursor(1125,560,'release')
    wait('Copy text');wait('QR code 2',False)
    single=widgets(log,names[0]);assert 'QR heading' not in single
    assert single['QR type'][1]-single['QR result'][1]<32
    snapshot('qr-drawn')
    assert export(23)==baseline
    # Existing screenshot-region changes never initiate a QR scan.
    region={'id':str(uuid.uuid4()),'rect':{'min':{'x':200+args.origin_x,'y':280},'max':{'x':520+args.origin_x,'y':570}}}
    scene['regions']=[region];scene['selected_regions']=[region['id']]
    send({'kind':'canvas-state','state':scene});time.sleep(.25)
    wait('Copy text');wait('QR code 2',False)
    snapshot('qr-region-change-does-not-scan')
    cursor(200,280,'press');cursor(520,570);cursor(520,570,'release')
    wait('Copy link');wait('QR code 2',False);snapshot('qr-drawn-link')
    cursor(180,250,'press');cursor(1140,600);cursor(1140,600,'release')
    wait('QR code 2');snapshot('qr-drawn-multiple')
    # Discard routing during QR mode must not leak a scan drag to the daemon.
    assert 'canvas-pointer-press' not in (report/'commands.jsonl').read_text()[before_qr:]
    # Escape leaves QR mode, preserves the screenshot session and other controls.
    cursor(650,650)
    subprocess.run([args.wtype,'-k','Escape'],env=env,check=True,timeout=5)
    wait('Copy link',False)
    assert editor.poll() is None
    button('Save menu');time.sleep(.2);wait('Save as...');snapshot('qr-save-menu')
    cursor(650,650);click(650,650)
    button('Save');assert until('finalize')['action']=='save'
    # The desktop portal is on its own session bus: cancel, error, then success.
    button('QR');assert until('activate-tool')['tool']=='pointer'
    cursor(200,280,'press');cursor(520,570);cursor(520,570,'release')
    wait('Copy link')
    assert not (runtime/'uri-requests.json').exists(), 'a scan opened a link automatically'
    for attempt in range(3):
        button('QR link' if attempt == 0 else 'Open link')
        deadline=time.monotonic()+5
        while not (runtime/'uri-requests.json').exists() or len(json.loads((runtime/'uri-requests.json').read_text()))!=attempt+1:
            if time.monotonic()>deadline:raise TimeoutError('OpenURI request')
            time.sleep(.02)
        time.sleep(.5)
        assert editor.poll() is None
        if attempt==1:snapshot('qr-open-error')
    assert until('closed')['kind']=='closed'
    (report/'uri-requests.json').write_bytes((runtime/'uri-requests.json').read_bytes())
    close();editor.wait(timeout=5);assert editor.returncode==0
    (report/'result.json').write_text(json.dumps({'qr':'passed','scale':args.scale,'origin_x':args.origin_x,'clipboard':bool(args.wl_paste),'checks':['multiple','link/text','draw','empty','selection required','region changes do not rescan','export isolation','escape','Save menu','OpenURI cancel/error/success','compact single result','three-second copy button feedback']},indent=2)+'\n')
