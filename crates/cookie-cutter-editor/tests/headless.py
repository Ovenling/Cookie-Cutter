#!/usr/bin/env python3
"""Synthetic editor protocol and export checks on an owned headless compositor."""
import argparse, array, fcntl, json, os, re, selectors, signal, socket, subprocess, tempfile, time, uuid
from pathlib import Path
from geometry import center, widgets


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--editor', required=True)
    parser.add_argument('--wl-paste')
    parser.add_argument('--disabled-tools',nargs='*',default=[],help='Optional tools disabled in the bootstrap editor configuration')
    parser.add_argument('--qr-fixture', help='Real QR RGBA fixture for QR acceptance checks')
    parser.add_argument('--qr-expected', help='JSON payloads and logical bounds for crowded-fixture checks')
    parser.add_argument('--sway', required=True)
    parser.add_argument('--grim', required=True)
    parser.add_argument('--wtype')
    parser.add_argument('--pointer')
    parser.add_argument('--render-node')
    parser.add_argument('--transparent',action='store_true')
    parser.add_argument('--extended',action='store_true')
    parser.add_argument('--early-graphics',action='store_true')
    parser.add_argument('--copy-key-release',action='store_true')
    parser.add_argument('--save-as',action='store_true')
    parser.add_argument('--portal-executable')
    parser.add_argument('--portal-gtk-executable')
    parser.add_argument('--ribbon-preview',action='store_true')
    parser.add_argument('--brush-tools',action='store_true')
    parser.add_argument('--scale',type=float,default=1.0)
    parser.add_argument('--origin-x',type=int,default=0)
    parser.add_argument('--output', required=True)
    parser.add_argument('--known-opaque',action='store_true',help='Mark guaranteed opaque generated frames in the transport header')
    args = parser.parse_args()
    if args.qr_expected and not (args.qr_fixture and args.wl_paste):
        parser.error('--qr-expected requires --qr-fixture and --wl-paste')
    report = Path(args.output).resolve(); report.mkdir(parents=True, exist_ok=True)
    runtime = Path(tempfile.mkdtemp(prefix='cc-editor-')); runtime.chmod(0o700)
    width, height = 1280, 720
    scale=args.scale
    if scale not in (1.,1.25,1.5,2.):parser.error('scale must be 1, 1.25, 1.5 or 2')
    pw,ph=round(width*scale),round(height*scale)
    ox=args.origin_x
    names = ['HEADLESS-1','HEADLESS-2','HEADLESS-3']
    config = runtime/'sway.conf'
    config.write_text('xwayland disable\nseat seat0 fallback true\n' + ''.join(
        f'output {name} mode {pw}x{ph} position {i*width+ox} 0 scale {scale}\n' for i,name in enumerate(names)))
    env = os.environ.copy()
    for key in ['DISPLAY','WAYLAND_DISPLAY','WAYLAND_SOCKET','SWAYSOCK','DBUS_SESSION_BUS_ADDRESS']:
        env.pop(key,None)
    env.update(HOME=str(runtime),XDG_RUNTIME_DIR=str(runtime), XDG_CONFIG_HOME=str(runtime/'config'),XDG_CACHE_HOME=str(runtime/'cache'),
        WLR_BACKENDS='headless',WLR_HEADLESS_OUTPUTS='3',WLR_RENDERER='pixman',WLR_LIBINPUT_NO_DEVICES='1',
        LIBGL_ALWAYS_SOFTWARE='1',GALLIUM_DRIVER='llvmpipe',COOKIE_CUTTER_PRIVATE_COMPOSITOR_TEST='1',COOKIE_CUTTER_TEST_UI_GEOMETRY='1')
    if args.render_node:
        if not re.fullmatch(r'/dev/dri/renderD[0-9]+',args.render_node):parser.error('expected DRM render node')
        env.pop('LIBGL_ALWAYS_SOFTWARE',None);env.pop('GALLIUM_DRIVER',None)
        env.update(WLR_RENDERER='gles2',WLR_RENDER_DRM_DEVICE=args.render_node)
    processes=[]; files=[]; descriptors=[]; sockets=[]
    def launch(command,tag,**kwargs):
        log=(report/f'{tag}.stderr').open('wb');files.append(log)
        child=subprocess.Popen(command,env=env,stderr=log,start_new_session=True,**kwargs);processes.append(child);return child
    def rect(x,y,w,h): return {'min':{'x':x,'y':y},'max':{'x':x+w,'y':y+h}}
    def obj(x,y,w,h,payload): return {'id':str(uuid.uuid4()),'transform':{'xx':1.,'yx':0.,'xy':0.,'yy':1.,'tx':x+ox,'ty':y},'local_bounds':rect(0,0,w,h),'visible':True,'locked':False,'payload':payload}
    def color(r,g,b,a=1.): return {'red':r,'green':g,'blue':b,'alpha':a}
    try:
        if args.save_as or args.qr_fixture:
            bus = launch(['dbus-daemon', '--session', '--nofork', '--print-address=1'], 'dbus', stdout=subprocess.PIPE)
            env['DBUS_SESSION_BUS_ADDRESS'] = bus.stdout.readline().decode().strip()
            assert env['DBUS_SESSION_BUS_ADDRESS'].startswith('unix:')
            if not args.portal_executable:
                launch(['python3', str(Path(__file__).with_name('portal.py')), str(runtime)], 'portal', stdout=subprocess.DEVNULL)
                deadline = time.monotonic() + 5
                while not (runtime/'portal-ready').exists():
                    if time.monotonic() > deadline: raise TimeoutError('private portal startup')
                    time.sleep(.02)
        out=(report/'sway.stdout').open('wb');files.append(out)
        sway=launch([args.sway,'--unsupported-gpu','--config',str(config)],'sway',stdout=out)
        deadline=time.monotonic()+10
        while not list(runtime.glob('wayland-*.lock')):
            assert sway.poll() is None,'private compositor exited'
            if time.monotonic()>deadline: raise TimeoutError('private compositor startup')
            time.sleep(.02)
        env['WAYLAND_DISPLAY']=next(runtime.glob('wayland-*.lock')).name.removesuffix('.lock')
        if args.portal_executable:
            assert args.save_as and args.portal_gtk_executable
            portal_config=runtime/'config/xdg-desktop-portal/portals.conf'
            portal_config.parent.mkdir(parents=True, exist_ok=True)
            portal_config.write_text('[preferred]\ndefault=gtk\n')
            env.update(XDG_CURRENT_DESKTOP='sway', XDG_CONFIG_DIRS=str(runtime/'system-config'), XDG_DESKTOP_PORTAL_CONFIG_DIR=str(portal_config.parent), GDK_BACKEND='wayland')
            launch([args.portal_gtk_executable], 'native-portal-gtk', stdout=subprocess.DEVNULL)
            deadline = time.monotonic() + 10
            while True:
                owner = subprocess.run(['dbus-send','--session','--print-reply','--dest=org.freedesktop.DBus','/org/freedesktop/DBus','org.freedesktop.DBus.NameHasOwner','string:org.freedesktop.impl.portal.desktop.gtk'],env=env,capture_output=True,text=True,check=True)
                if 'boolean true' in owner.stdout: break
                if time.monotonic() > deadline: raise TimeoutError('native GTK portal startup')
                time.sleep(.05)
            launch([args.portal_executable], 'native-portal', stdout=subprocess.DEVNULL)
            time.sleep(2)
        pointer=None
        if args.wtype and args.pointer:
            # Seed a valid keymap before starting the editor. An empty
            # wtype keymap can suppress focus callbacks in subsequent captures.
            launch([args.wtype,'x','-s','120000'],'keyboard',stdout=subprocess.DEVNULL)
            pointer=launch([args.pointer,str(width*3),str(height)],'pointer',stdin=subprocess.PIPE,stdout=subprocess.DEVNULL)
            time.sleep(.15)
        def snapshot(tag):
            images=[]
            for name in names:
                path=report/f'{tag}-{name}.ppm'
                subprocess.run([args.grim,'-t','ppm','-o',name,str(path)],env=env,check=True,timeout=10)
                images.append(path.read_bytes())
            return images
        def prepared(process,tag):
            deadline=time.monotonic()+20
            while 'Cookie Cutter egui graphics prepared' not in (report/f'{tag}.stderr').read_text():
                assert process.poll() is None, 'editor exited during graphics preparation'
                if time.monotonic()>deadline: raise TimeoutError('offscreen graphics preparation')
                time.sleep(.01)
        if args.early_graphics:
            baseline=snapshot('baseline')
            # Cancellation before any session data must release early EGL/painters.
            cancel_parent,cancel_child=socket.socketpair();sockets.extend([cancel_parent,cancel_child])
            cancelled=launch([args.editor],'cancel-before-bootstrap',stdin=cancel_child,stdout=subprocess.DEVNULL)
            cancel_child.close();prepared(cancelled,'cancel-before-bootstrap')
            assert snapshot('prepared-cancel')==baseline,'offscreen initialization mapped a window'
            cancel_parent.close();cancelled.wait(timeout=10)
            assert cancelled.returncode==1
            cancel_log=(report/'cancel-before-bootstrap.stderr').read_text()
            assert 'missing editor bootstrap' in cancel_log and 'panicked' not in cancel_log,cancel_log
        parent,child=socket.socketpair();sockets.extend([parent,child])
        editor=launch([args.editor],'editor',stdin=child,stdout=subprocess.PIPE,bufsize=0);child.close()
        if args.early_graphics:
            prepared(editor,'editor')
            assert snapshot('prepared')==baseline,'graphics preparation changed the display'
        selector=selectors.DefaultSelector();selector.register(editor.stdout,selectors.EVENT_READ)
        buffer=bytearray()
        def fill():
            if not selector.select(20): raise TimeoutError('editor response')
            chunk=os.read(editor.stdout.fileno(),65536)
            if not chunk: raise RuntimeError('editor exited; inspect stderr')
            buffer.extend(chunk)
        def response():
            while b'\n' not in buffer: fill()
            line,_,tail=buffer.partition(b'\n');buffer[:]=tail
            value=json.loads(line)
            with (report/'commands.jsonl').open('a') as out: out.write(line.decode()+'\n')
            return value
        def send(value,fd=None):
            data=json.dumps(value,separators=(',',':')).encode()+b'\n'
            if fd is None: parent.sendall(data)
            else:
                sent=parent.sendmsg([data],[(socket.SOL_SOCKET,socket.SCM_RIGHTS,array.array('i',[fd]))]);parent.sendall(data[sent:])
        outputs=[{'output_name':name,'logical_rect':rect(i*width+ox,0,width,height),'document_rect':rect(i*width+ox,0,width,height)} for i,name in enumerate(names)]
        send({'kind':'begin-session','bootstrap':{'pantry':{},'rolling_pin':{},'region_targets':[],'profiles':[{} for _ in range(9)],'output_names':names,'canvas_outputs':outputs,'active_tool':'step' if args.ribbon_preview else 'region','editor':{'disabled_tools':args.disabled_tools},'tool_defaults':{},'save_as':args.save_as,'maximum_frame_bytes':512*1024*1024}})
        colors=[(32,80,120,255),(150,50,30,255),(40,120,70,255)]
        for name,pixel in zip(names,colors):
            if args.early_graphics and name==names[-1]:
                assert snapshot('missing-last-frame')==baseline,'partial screenshots were presented'
            fd=os.memfd_create('cookie-cutter-synthetic-frame',os.MFD_CLOEXEC|os.MFD_ALLOW_SEALING);descriptors.append(fd)
            pixels=bytes(pixel)*(pw*ph)
            if args.transparent and name==names[2]:
                pixels=(bytes((*pixel[:3],128))*(pw//2)+bytes((*pixel[:3],0))*(pw-pw//2))*ph
            if args.qr_fixture and name==names[0]:
                pixels=Path(args.qr_fixture).read_bytes()
                assert len(pixels)==pw*ph*4
            data=memoryview(pixels)
            while data: data=data[os.write(fd,data):]
            fcntl.fcntl(fd,fcntl.F_ADD_SEALS,fcntl.F_SEAL_WRITE|fcntl.F_SEAL_GROW|fcntl.F_SEAL_SHRINK|fcntl.F_SEAL_SEAL)
            send({'kind':'canvas-shared-frame','output_name':name,'width':pw,'height':ph,'byte_len':pw*ph*4,'known_opaque':args.known_opaque and not (args.transparent and name==names[2])},fd)
        objects=[]
        for i in range(4):
            objects.append(obj(300+i*140,300,44,44,{'kind':'step','profile':0,'label':i+1,'fill_color':color(1.,0.,0.),'text_color':color(1.,1.,1.),'start':{'x':100.,'y':130.}}))
        objects.append(obj(1500,300,250,200,{'kind':'rectangle','shape':'rectangle','sides':5.,'stroke_color':color(0.,1.,0.),'fill_color':color(0.,1.,0.,.5),'stroke_width':4.,'corner_radius':20.}))
        objects.append(obj(2700,300,320,120,{'kind':'text','vertical_alignment':'top','text':'Cookie Cutter\nUnicode: Привет','font_family':'Sans','resolved_faces':[],'font_size':24.,'wrap_width':300.,'alignment':'left','weight':'normal','color':color(1.,1.,1.)}))
        if args.extended:
            samples=[{'position':{'x':x,'y':y},'pressure':1.,'opacity':1.} for x,y in [(5.,10.),(80.,90.),(155.,10.)]]
            payloads=[
                {'kind':'pencil','samples':samples,'width':9.,'color':color(1.,1.,0.),'smoothing':0.,'cap':'round'},
                {'kind':'brush','samples':samples,'size':28.,'hardness':.35,'color':color(1.,0.,1.,.8)},
                {'kind':'ellipse','shape':'rectangle','sides':5.,'stroke_color':color(0.,1.,1.),'fill_color':color(1.,1.,0.,.4),'stroke_width':5.,'corner_radius':0.},
                {'kind':'arrow','start':{'x':5.,'y':10.},'end':{'x':145.,'y':85.},'stroke_color':color(1.,1.,1.),'stroke_width':6.,'head_size':30.,'end_stroke_width':6.,'start_head':'none','end_head':'filled'},
                {'kind':'smart-censor'},
                {'kind':'blur','radius':12.},
                {'kind':'pixelate','block_size':15.,'phase_x':3.,'phase_y':7.},
                {'kind':'strong-blur','radius':12.,'seed':1},
                {'kind':'strong-pixelate','block_size':24.,'seed':1},
                {'kind':'eraser','samples':samples,'width':22.,'hardness':.4},
            ]
            for i,shape in enumerate(['star','heart','polygon','triangle','diamond','hexagon']):
                objects.append(obj(40+i*180,400,140,100,{'kind':'rectangle','shape':shape,'sides':7.,'stroke_color':color(1.,1.,1.),'fill_color':color(1.,0.,0.,.4),'stroke_width':3.,'corner_radius':0.}))
            for i,head in enumerate(['none','filled','open','circle','diamond','bar']):
                objects.append(obj(1450+i*180,400,140,100,{'kind':'arrow','start':{'x':10.,'y':40.},'end':{'x':130.,'y':40.},'stroke_color':color(1.,1.,1.,.6),'stroke_width':2.,'end_stroke_width':16.,'end_color':color(0.,.4,1.,.9),'end_head_size':42.,'head_size':24.,'start_head':head,'end_head':head}))
            objects.append(obj(2900,300,220,200,{'kind':'text','text':'Bottom aligned','font_family':'sans-serif','resolved_faces':[],'font_size':22.,'wrap_width':220.,'box_height':200.,'alignment':'left','vertical_alignment':'bottom','weight':'normal','color':color(1.,1.,1.)}))
            for i,payload in enumerate(payloads):
                objects.append(obj(40+i*360 if i<9 else 40,530,160,110,payload))
        scene={'dim_amount':0.,'regions':[],'padded_regions':[],'export_scale_120':120,'rotating_objects':False,'undimmed_regions':[],'objects':objects,'selected_regions':[],'selected_objects':[],'object_marquee':None}
        if args.qr_fixture:
            scene['objects']=[]; objects=[]
            scene['regions']=[] if args.qr_expected else [{'id':str(uuid.uuid4()),'rect':rect(x+ox,250,300,330)} for x in [185,815]]
            scene['selected_regions']=[r['id'] for r in scene['regions']]
            scene['undimmed_regions']=[r['rect'] for r in scene['regions']]
            scene['dim_amount']=.4
            scene['export_scale_120']=round(scale*120)
        if args.early_graphics:
            assert snapshot('missing-scene')==baseline,'screenshots appeared before the initial scene'
        send({'kind':'canvas-state','state':scene})
        while response()['kind']!='ready': pass
        time.sleep(.2)
        if args.copy_key_release:
            from copy_key_release import check
            check(args, env, report, pointer, selector, buffer, response, editor)
            return
        if args.disabled_tools:
            from tool_visibility import check
            check(args,env,runtime,report,names,response,editor,pointer,snapshot,parent.close)
            return
        if args.qr_fixture:
            if args.qr_expected:
                from qr_results import check
            else:
                from qr import check
            check(args, env, runtime, report, names, scene, send, response, fill, buffer, editor, pointer, snapshot, parent.close)
            return
        previews=[]
        for name in names:
            path=report/f'preview-{name}.ppm'
            subprocess.run([args.grim,'-t','ppm','-o',name,str(path)],env=env,check=True,timeout=10)
            with path.open('rb') as stream:
                assert stream.readline().strip()==b'P6'
                assert tuple(map(int,stream.readline().split()))==(pw,ph)
                assert stream.readline().strip()==b'255';previews.append(stream.read())
        send({'kind':'render-export','request':{'request_id':0,'width':0,'height':ph,'origin':{'x':float(ox),'y':0.},'scale':scale,'output_names':names,'objects':objects}})
        while True:
            invalid=response()
            if invalid['kind']=='export-failed':break
        assert invalid['request_id']==0,invalid
        send({'kind':'render-export','request':{'request_id':1,'width':pw*3,'height':ph,'origin':{'x':float(ox),'y':0.},'scale':scale,'output_names':names,'objects':objects}})
        reply=response()
        while reply['kind'] not in ('export-ready','export-failed'):reply=response()
        assert reply['kind']=='export-ready',reply
        length=pw*3*ph*4
        while len(buffer)<length: fill()
        exported=bytes(buffer[:length]);del buffer[:length]
        (report/'export.rgba').write_bytes(exported)
        maximum=0; changed=0
        for i,preview in enumerate(previews):
            panel_bottom=widgets(report/"editor.stderr",names[i])["panel"][3]
            for y in range(round((panel_bottom+20)*scale),ph):
                for x in range(pw):
                    offset=(y*pw+x)*3;out=(y*pw*3+i*pw+x)*4
                    alpha=exported[out+3]
                    expected=[(exported[out+c]*alpha + (24,24,28)[c]*(255-alpha)+127)//255 for c in range(3)]
                    error=max(abs(preview[offset+c]-expected[c]) for c in range(3))
                    maximum=max(maximum,error)
                    if error>1: changed+=1
        assert changed==0,(maximum,changed,'preview/export pixels differ below toolbar')
        # Content is present, rather than two equally empty render paths.
        def exported_pixel(x,y): return tuple(exported[(round(y*scale)*pw*3+round(x*scale))*4:][:4])
        assert exported_pixel(305,322)[:3]==(255,0,0),'numbered step missing'
        assert exported_pixel(1650,450)[1]>120,'translucent rectangle missing'
        if args.transparent:
            assert exported_pixel(3500,650)==(0,0,0,0),'transparent source pixels must export without hidden RGB'
            assert exported_pixel(2600,650)[3]==128,'source alpha lost'
        if pointer:
            def cursor(x,y,action='move'):
                pointer.stdin.write(f'{round(x)} {round(y)} {action}\n'.encode());pointer.stdin.flush();time.sleep(.05)
            def until(kind):
                for _ in range(100):
                    command=response()
                    if command['kind']==kind:return command
                raise AssertionError('expected '+kind)
            cursor(width+900,550,'press');cursor(width+1000,600);cursor(width+1000,600,'release')
            press=until('canvas-pointer-press');release=until('canvas-pointer-release')
            assert press['output_name']=='HEADLESS-2' and abs(press['x']-900)<2,press
            assert release['output_name']=='HEADLESS-2' and abs(release['x']-1000)<2,release
            def button(label):
                x,y=center(report/'editor.stderr','HEADLESS-2',label,width)
                cursor(x,y,'press');cursor(x,y,'release')
            for name in names:
                panel=widgets(report/'editor.stderr',name)['panel']
                assert abs((panel[0]+panel[2])/2-width/2)<2,panel
            for letter, tool in [('r','region'),('v','pointer'),('p','pencil'),('b','brush'),('u','rectangle'),('o','ellipse'),('a','arrow'),('s','step'),('t','text'),('l','blur'),('x','pixelate'),('c','smart-censor'),('h','strong-blur'),('j','strong-pixelate'),('e','eraser')]:
                subprocess.run([args.wtype,letter],env=env,check=True,timeout=5)
                assert until('activate-tool')['tool']==tool,tool
                if letter=='a':
                    time.sleep(.15)
                    geometry=widgets(report/'editor.stderr','HEADLESS-2')
                    assert geometry['Arrow Start row'][3]<geometry['Arrow End row'][1]
                    snapshot('arrow-rows')
                    button('Start color');time.sleep(.15);snapshot('arrow-rgb-picker')
                    button('Arrow');assert until('activate-tool')['tool']=='arrow'
                if letter=='u':
                    button('Rectangle');time.sleep(.15);snapshot('shape-menu')
                    button('Heart')
                    assert until('activate-tool')['tool']=='rectangle'
                    time.sleep(.15);snapshot('heart-icon')
                    button('Heart');button('Rectangle')
                    assert until('activate-tool')['tool']=='rectangle'
                if letter in ['h','j']:
                    label={'h':'Strong blur','j':'Strong pixelate'}[letter]
                    time.sleep(.15)
                    geometry=widgets(report/'editor.stderr','HEADLESS-2')
                    box=geometry[label];text=geometry[label+' label']
                    assert box[2]-box[0]<105,box
                    assert box[0]<=text[0]<=text[2]<=box[2] and box[1]<=text[1]<=text[3]<=box[3],(box,text)
                    snapshot(tool+'-panel')
                if letter=='v':
                    subprocess.run([args.wtype,'r'],env=env,check=True,timeout=5)
                    assert until('activate-tool')['tool']=='region'
                    subprocess.run([args.wtype,'-P','v','-s','350','-p','v'],env=env,check=True,timeout=5)
                    assert until('activate-tool')['tool']=='pointer'
                    assert until('activate-tool')['tool']=='region'
            if args.brush_tools:
                for letter, tool, field in [('p','pencil','width'),('b','brush','size'),('e','eraser','width'),('s','step','diameter')]:
                    cursor(width+950,600)
                    subprocess.run([args.wtype,letter],env=env,check=True,timeout=5)
                    assert until('activate-tool')['tool']==tool
                    time.sleep(.15)
                    before=widgets(report/'editor.stderr','HEADLESS-2')['Brush cursor']
                    old_size=before[2]-before[0]
                    cursor(width+950,600,'scroll-up')
                    defaults=until('update-tool-defaults')['tool_defaults']
                    new_size=defaults[tool][field]
                    assert abs(new_size-(old_size+1))<.001,(tool,old_size,new_size)
                    time.sleep(.15)
                    ring=widgets(report/'editor.stderr','HEADLESS-2')['Brush cursor']
                    assert abs(ring[2]-ring[0]-new_size)<.001,ring
                    snapshot('brush-'+tool)
                    if tool == 'pencil':
                        # The brush outline is editor chrome and must never be exported.
                        send({'kind':'render-export','request':{'request_id':2,'width':pw*3,'height':ph,'origin':{'x':float(ox),'y':0.},'scale':scale,'output_names':names,'objects':objects}})
                        reply=until('export-ready');assert reply['request_id']==2,reply
                        while len(buffer)<length: fill()
                        assert bytes(buffer[:length])==exported,'brush cursor leaked into exported pixels'
                        del buffer[:length]

                    cursor(width+950,600,'scroll-down')
                    defaults=until('update-tool-defaults')['tool_defaults']
                    assert abs(defaults[tool][field]-old_size)<.001,defaults
                    x,y=center(report/'editor.stderr','HEADLESS-2','Region',width)
                    cursor(x,y)
                    time.sleep(.15)
                    assert 'Brush cursor' not in widgets(report/'editor.stderr','HEADLESS-2')
                subprocess.run([args.wtype,'u'],env=env,check=True,timeout=5)
                assert until('activate-tool')['tool']=='rectangle'
                for modifier, field, percent in [(None,'stroke_width',False),('shift','corner_radius',False),('alt','stroke_opacity',True),('ctrl','fill_opacity',True)]:
                    old=defaults['rectangle'][field]
                    down=percent and old>=1.
                    held=None
                    if modifier:
                        held=subprocess.Popen([args.wtype,'-M',modifier,'-s','1000','-m',modifier],env=env)
                        time.sleep(.15)
                    cursor(width+950,600,'scroll-down' if down else 'scroll-up')
                    defaults=until('update-tool-defaults')['tool_defaults']
                    expected=old+(-1 if down else 1)*(0.01 if percent else 1)
                    assert abs(defaults['rectangle'][field]-expected)<.0001,(modifier,field,defaults['rectangle'])
                    if held:held.wait(timeout=3)
                for action, keysym in [('back',0x7a),('forward',0x79)]:
                    cursor(width+950,600,action)
                    key=until('key-pressed')
                    assert key['keysym']==keysym and key['control'],key
                subprocess.run([args.wtype,'t'],env=env,check=True,timeout=5)
                assert until('activate-tool')['tool']=='text'
                time.sleep(.15)
                button('Font family')
                time.sleep(.2)
                subprocess.run([args.wtype,'-M','ctrl','-k','a','-m','ctrl','DejaVu Sans'],env=env,check=True,timeout=5)
                time.sleep(.2)
                matches=[key for key in widgets(report/'editor.stderr','HEADLESS-2') if key.startswith('Font result: ')]
                assert matches and all('dejavu sans' in key.lower() for key in matches),matches
                snapshot('font-menu')
                button('Font result: DejaVu Sans')
                assert until('update-tool-defaults')['tool_defaults']['text']['font_family']=='DejaVu Sans'
                button('Font family')
                subprocess.run([args.wtype,'-M','ctrl','-k','a','-m','ctrl','DejaVu Sans'],env=env,check=True,timeout=5)
                time.sleep(.2)
                subprocess.run([args.wtype,'-k','Down','-k','Return'],env=env,check=True,timeout=5)
                assert until('update-tool-defaults')['tool_defaults']['text']['font_family']=='DejaVu Sans Mono'
                button('Region')
                assert until('activate-tool')['tool']=='region'
            for letter in (['c','p'] if args.save_as else ['c','s','p']):
                # Ctrl+C remains the annotation clipboard, not a Finalize command.
                subprocess.run([args.wtype,'-M','ctrl','-k',letter,'-m','ctrl'],env=env,check=True,timeout=5)
                if letter == 's' and args.save_as:
                    continue  # Imported-image Save intentionally opens the picker.
                if letter == 'c':
                    key=until('key-pressed');assert key['keysym']==ord(letter) and key['control'],key
                else:
                    action=until('finalize');assert action['action']=={'s':'save','p':'pin'}[letter],action
            button('Step')
            assert until('activate-tool')['tool']=='step'
            send({'kind':'text-editor','active':True,'output_name':'HEADLESS-2','text':'','cursor_byte':0})
            time.sleep(.2)
            subprocess.run([args.wtype,'héllo'],env=env,check=True,timeout=5)
            text=until('text-edited')
            while text['text']!='héllo':text=until('text-edited')
            assert text['cursor_byte']==len('héllo'.encode()),text
            # External canvas caret positioning must apply to an already active edit.
            send({'kind':'text-editor','active':True,'output_name':'HEADLESS-2','text':'héllo','cursor_byte':1})
            time.sleep(.15)
            subprocess.run([args.wtype,'X'],env=env,check=True,timeout=5)
            text=until('text-edited');assert text['text']=='hXéllo',text
            # Copy and paste through real core data-device selection ownership.
            subprocess.run([args.wtype,'-M','ctrl','-k','a','-k','c','-m','ctrl'],env=env,check=True,timeout=5)
            time.sleep(.15)
            subprocess.run([args.wtype,'-k','End','-M','ctrl','-k','v','-m','ctrl'],env=env,check=True,timeout=5)
            text=until('text-edited');assert text['text']=='hXéllohXéllo',text
            subprocess.run([args.wtype,'-M','ctrl','-k','Return','-m','ctrl'],env=env,check=True,timeout=5)
            command=until('key-pressed');assert command['keysym']==65293 and command['control'] and command['text_editor'],command
            if args.save_as:
                send({'kind':'text-editor','active':False,'output_name':'HEADLESS-2','text':'','cursor_byte':0})
                time.sleep(.1)
                button('Save as...')
                if args.portal_executable:
                    time.sleep(1)
                    snapshot('system-save-dialog')
                    # The chooser may open on another output; focus its name entry.
                    tree=json.loads(subprocess.check_output(['swaymsg','-s',str(next(runtime.glob('sway-ipc.*.sock'))),'-t','get_tree'],env=env,text=True))
                    (report/'dialog-tree.json').write_text(json.dumps(tree,indent=2))
                    def find_dialog(node):
                        if node.get('name')=='Save screenshot as': return node['rect']
                        for child in node.get('nodes',[])+node.get('floating_nodes',[]):
                            found=find_dialog(child)
                            if found: return found
                    dialog_rect=find_dialog(tree);assert dialog_rect,tree
                    cursor(dialog_rect['x']-ox+dialog_rect['width']/2,dialog_rect['y']+48,'press')
                    cursor(dialog_rect['x']-ox+dialog_rect['width']/2,dialog_rect['y']+48,'release')
                    cursor(dialog_rect['x']-ox+45,dialog_rect['y']+23,'press')
                    cursor(dialog_rect['x']-ox+45,dialog_rect['y']+23,'release')
                    time.sleep(.3)
                    snapshot('system-dialog-after-cancel')
                    cursor(width+1000,550,'press');cursor(width+1000,550,'release')
                    until('canvas-pointer-release')
                    subprocess.run([args.wtype,'-M','ctrl','-M','shift','-k','s','-m','shift','-m','ctrl'],env=env,check=True,timeout=5)
                    time.sleep(.6)
                    tree=json.loads(subprocess.check_output(['swaymsg','-s',str(next(runtime.glob('sway-ipc.*.sock'))),'-t','get_tree'],env=env,text=True))
                    dialog_rect=find_dialog(tree);assert dialog_rect,tree
                    cursor(dialog_rect['x']-ox+dialog_rect['width']/2,dialog_rect['y']+23,'press')
                    cursor(dialog_rect['x']-ox+dialog_rect['width']/2,dialog_rect['y']+23,'release')
                    destination=str(runtime/'native destination.png')
                    subprocess.run([args.wtype,'-M','ctrl','-k','a','-m','ctrl',destination,'-k','Return'],env=env,check=True,timeout=5)
                    time.sleep(.2)
                    cursor(dialog_rect['x']-ox+dialog_rect['width']-48,dialog_rect['y']+23,'press')
                    cursor(dialog_rect['x']-ox+dialog_rect['width']-48,dialog_rect['y']+23,'release')
                    time.sleep(.5)
                    snapshot('system-dialog-after-save')
                    action=until('finalize')
                    assert action['action']=='save' and action['save_path']==destination,action
                    assert not Path(destination).exists()
                else:
                    time.sleep(.6)  # The private portal cancels the first request.
                    assert editor.poll() is None
                    cursor(width+1000,550,'press');cursor(width+1000,550,'release')
                    until('canvas-pointer-release')
                    subprocess.run([args.wtype,'-M','ctrl','-M','shift','-k','s','-m','shift','-m','ctrl'],env=env,check=True,timeout=5)
                    time.sleep(.6)  # The second request fails; a retry must still work.
                    cursor(width+1000,550,'press');cursor(width+1000,550,'release')
                    until('canvas-pointer-release')
                    subprocess.run([args.wtype,'-M','ctrl','-M','shift','-k','s','-m','shift','-m','ctrl'],env=env,check=True,timeout=5)
                    action=until('finalize')
                    destination=str(runtime/'explicit destination.png')
                    assert action['action']=='save' and action['save_path']==destination,action
                    assert not Path(destination).exists(),'helper must not publish files itself'
                    requests=json.loads((runtime/'portal-requests.json').read_text())
                    assert len(requests)==3,requests
                    (report/'portal-requests.json').write_text(json.dumps(requests,indent=2)+'\n')
        parent.close();editor.wait(timeout=10);assert editor.returncode==0
        result={'known_opaque_frames':args.known_opaque,'early_graphics_gating_and_cancellation':args.early_graphics,'outputs':3,'scale':scale,'origin_x':ox,'preview_export_max_channel_difference':maximum,'mismatched_pixels':changed,'clean_eof_exit':True,'pointer_and_text_commands':bool(pointer),'extended_tools':args.extended,'save_as_portal_cancel_failure_retry_and_explicit_path':args.save_as and not bool(args.portal_executable),'native_system_dialog_cancel_and_path':bool(args.portal_executable),'tool_and_action_shortcuts':bool(pointer),'brush_cursor_and_wheel':args.brush_tools,'transparent_source':args.transparent,'render_node':args.render_node or 'llvmpipe','invalid_export_recovery':True}
        (report/'result.json').write_text(json.dumps(result,indent=2)+'\n');print(json.dumps(result))
    finally:
        for sock in sockets: sock.close()
        for fd in descriptors: os.close(fd)
        for process in reversed(processes):
            try: os.killpg(process.pid,signal.SIGTERM)
            except ProcessLookupError: pass
            try: process.wait(timeout=3)
            except subprocess.TimeoutExpired:
                try: os.killpg(process.pid,signal.SIGKILL)
                except ProcessLookupError: pass
                process.wait(timeout=3)
        for stream in files: stream.close()
        # Keep private logs/fixtures for inspection; no user desktop was captured.

if __name__=='__main__': main()
