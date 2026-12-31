#!/usr/bin/env python3
"""Exercise production editing/finalization against an owned synthetic compositor."""
import argparse,hashlib,json,os,selectors,signal,subprocess,tempfile,time
from pathlib import Path
from geometry import center, widgets

def main():
    parser=argparse.ArgumentParser(description=__doc__)
    for name in ['fixture','sway','wtype','pointer','output']:parser.add_argument('--'+name,required=True)
    parser.add_argument("--grim")
    parser.add_argument("--magick", help="ImageMagick executable for padding-preview pixel checks")
    parser.add_argument("--expanded-tools",action="store_true")
    parser.add_argument("--selection-rotation",action="store_true")
    parser.add_argument("--padding-preview",action="store_true")
    parser.add_argument("--scale",type=float,default=1.)
    args=parser.parse_args();report=Path(args.output).resolve();report.mkdir(parents=True,exist_ok=True)
    if args.padding_preview and not args.magick:
        parser.error('--padding-preview requires --magick')
    runtime=Path(tempfile.mkdtemp(prefix='cookie-cutter-egui-controller-private-'));runtime.chmod(0o700)
    config=runtime/'sway.conf';config.write_text('xwayland disable\nseat seat0 fallback true\n'+''.join(f'output HEADLESS-{i+1} mode {round(1280*args.scale)}x{round(720*args.scale)} position {i*1280} 0 scale {args.scale}\n' for i in range(3)))
    env=os.environ.copy()
    for key in ['DISPLAY','WAYLAND_DISPLAY','WAYLAND_SOCKET','SWAYSOCK','DBUS_SESSION_BUS_ADDRESS']:env.pop(key,None)
    env.update(XDG_RUNTIME_DIR=str(runtime),XDG_CONFIG_HOME=str(runtime/'config'),XDG_CACHE_HOME=str(runtime/'cache'),WLR_BACKENDS='headless',WLR_HEADLESS_OUTPUTS='3',WLR_RENDERER='pixman',WLR_LIBINPUT_NO_DEVICES='1',LIBGL_ALWAYS_SOFTWARE='1',GALLIUM_DRIVER='llvmpipe',COOKIE_CUTTER_PRIVATE_COMPOSITOR_TEST='1',COOKIE_CUTTER_TEST_UI_GEOMETRY='1')
    processes=[];logs=[]
    def launch(command,tag,**kw):
        log=(report/f'{tag}.stderr').open('wb');logs.append(log)
        process=subprocess.Popen(command,env=env,stderr=log,start_new_session=True,**kw);processes.append(process);return process
    try:
        sway=launch([args.sway,'--unsupported-gpu','--config',str(config)],'sway',stdout=subprocess.DEVNULL)
        deadline=time.monotonic()+10
        while not list(runtime.glob('wayland-*.lock')):
            assert sway.poll() is None,'compositor stopped'
            if time.monotonic()>deadline:raise TimeoutError('compositor')
            time.sleep(.02)
        env['WAYLAND_DISPLAY']=next(runtime.glob('wayland-*.lock')).name.removesuffix('.lock')
        launch([args.wtype,'-s','120000'],'keyboard',stdout=subprocess.DEVNULL)
        pointer=launch([args.pointer,'3840','720'],'pointer',stdin=subprocess.PIPE,stdout=subprocess.DEVNULL)
        time.sleep(.15)
        fixture=launch([args.fixture,str(report)],'fixture',stdin=subprocess.DEVNULL,stdout=subprocess.PIPE,bufsize=0)
        selector=selectors.DefaultSelector();selector.register(fixture.stdout,selectors.EVENT_READ);buffer=bytearray()
        def response():
            while b'\n' not in buffer:
                if not selector.select(30):raise TimeoutError('fixture response')
                data=os.read(fixture.stdout.fileno(),65536)
                if not data:raise RuntimeError('fixture exited; see stderr')
                buffer.extend(data)
            line,_,tail=buffer.partition(b'\n');buffer[:]=tail
            with (report/'events.jsonl').open('ab') as out:out.write(line+b'\n')
            return json.loads(line)
        def until(kind):
            for _ in range(100):
                event=response()
                if event['kind']==kind:return event
            raise AssertionError('expected '+kind)
        def cursor(x,y,action='move'):
            pointer.stdin.write(f'{x} {y} {action}\n'.encode());pointer.stdin.flush();time.sleep(.08)
        def click(x,y):cursor(x,y,'press');cursor(x,y,'release')
        def drag(x,y,end_x,end_y):cursor(x,y,'press');cursor(end_x,end_y);cursor(end_x,end_y,'release')
        assert until('mapped')['outputs']==3
        def button(label):click(*center(report/'fixture.stderr','HEADLESS-1',label))
        if args.selection_rotation:
            from selection_rotation import check
            check(args, env, report, button, cursor, drag)
            return
        if args.padding_preview:
            from padding import check
            check(args, env, report, button, cursor, drag, until)
            return
        for i in range(3):
            panel=widgets(report/'fixture.stderr',f'HEADLESS-{i+1}')['panel']
            assert abs((panel[0]+panel[2])/2-640)<2,panel
        button('Copy')
        first=until('finalize');assert (first['action'],first['width'],first['height'])==('Copy',3840,720),first
        until('failed')
        for group,tool in [('Pen','Brush'),('Shapes','Ellipse'),('Privacy','Strong blur')]:
            button(group);button(tool)
        if args.expanded_tools:
            # A clicked Text tool creates a natural-width box; trailing spaces
            # must not change any visible glyphs. Exercise the live controller.
            button('Text');click(300,350)
            subprocess.run([args.wtype,'0 -> 1 hello world'],env=env,check=True,timeout=5)
            time.sleep(.3)
            def text_pixels():
                pixels=subprocess.check_output([args.grim,'-t','ppm','-o','HEADLESS-1','-'],env=env)
                header,pixels=pixels.split(b'\n255\n',1)
                crop=b''.join(pixels[(y*1280+280)*3:(y*1280+800)*3] for y in range(340,410))
                # Selection's white box expands with trailing spaces. Compare
                # the red glyph pixels, excluding that editor-only chrome.
                return bytes(crop[i+c] if crop[i]>120 and crop[i]>crop[i+1]*1.5 and crop[i]>crop[i+2]*1.5 else 0 for i in range(0,len(crop),3) for c in range(3))
            natural=text_pixels() if args.grim else None
            subprocess.run([args.wtype,'                '],env=env,check=True,timeout=5)
            time.sleep(.3)
            if args.grim:
                assert natural==text_pixels(), "trailing spaces changed visible unboxed text"
            if args.grim:
                subprocess.run([args.grim,'-t','ppm','-o','HEADLESS-1',str(report/'natural-text.ppm')],env=env,check=True)
            button('Font family');time.sleep(.3)
            field=widgets(report/'fixture.stderr','HEADLESS-1')['Font family']
            assert field[3]-field[1]>=28,field
            results=[key for key in widgets(report/'fixture.stderr','HEADLESS-1') if key.startswith('Font result: ')]
            assert results,'font menu disappeared after anchor release with active text'
            if args.grim:
                subprocess.run([args.grim,'-t','ppm','-o','HEADLESS-1',str(report/'active-text-font-menu.ppm')],env=env,check=True)
            button(results[0]);button('Region')
            # Undo the text session as a single object creation.
            button('Undo')
            # Edit the selected new rectangle by wheel, then draw another one.
            # Both must use the edited width, with no intervening Select click.
            button('Shapes');button('Rectangle');drag(300,300,650,550)
            cursor(1100,600,'scroll-up');time.sleep(.2)
            drag(760,300,950,550);button('Region')
            if args.grim:
                image=subprocess.check_output([args.grim,'-t','ppm','-o','HEADLESS-1','-'],env=env)
                _,pixels=image.split(b'\n255\n',1)
                profiles=[pixels[(425*1280+x-10)*3:(425*1280+x+10)*3] for x in [300,760]]
                assert profiles[0]==profiles[1], 'selected width did not carry into the next rectangle'
                red=sum(profiles[0][i]>150 and profiles[0][i+1]<100 and profiles[0][i+2]<100 for i in range(0,len(profiles[0]),3))
                assert red==4, ('selected rectangle width did not change from 3 to 4',red)
                (report/'sticky-rectangle-width.ppm').write_bytes(image)
            button('Undo');button('Undo');button('Undo')
            for shape in ['Star','Heart','N-gon','Triangle','Diamond','Hexagon']:
                button('Shapes');button(shape);drag(300,300,650,550)
                if args.grim:
                    subprocess.run([args.grim,'-t','ppm','-o','HEADLESS-1',str(report/(shape.lower()+'.ppm'))],env=env,check=True)
                button('Undo');button('Region')
        if args.grim:
            def crop():
                time.sleep(.25)
                pixels=subprocess.check_output([args.grim,'-t','ppm','-o','HEADLESS-1','-'],env=env)
                header,pixels=pixels.split(b'\n255\n',1)
                assert b'1280 720' in header
                # Stay inside the stroke bounds, away from the newly selected
                # object's outline, handles, and cursor ring.
                return b''.join(pixels[(y*1280+320)*3:(y*1280+580)*3] for y in range(370,450))
            for tool in ['Pencil','Brush','Eraser']:
                if tool!='Eraser':
                    button('Pen');button(tool)
                else:button(tool)
                cursor(300,350,'press');cursor(430,470);cursor(600,350)
                during=crop()
                cursor(600,350,'release')
                after=crop()
                assert during==after,tool+' live stroke differs from committed rendering'
                button('Undo')
                button('Region')
        for x in [300,440,580,720]:
            button('Step');click(x,300)
            button('Select');click(x,300);drag(x,300,x+100,430)
        button('Region');drag(250,250,950,500)
        for action in ['Save','Pin','Copy']:
            button(action)
            event=until('finalize');assert (event['action'],event['width'],event['height'])==(action,700,250),event
            if action!='Copy':until('failed')
        finished=until('finished')
        assert (finished['objects'],finished['pointed_steps'],finished['regions'])==(4,4,1),finished
        assert finished['unmap_confirmed'],finished
        released=until('released');assert released['image_bytes']==0,released
        fixture.wait(timeout=5);assert fixture.returncode==0
        hashes=[hashlib.sha256((report/f'export-{i}.png').read_bytes()).hexdigest() for i in [2,3,4]]
        assert len(set(hashes))==1,'Copy, Save and Pin exports differed across retries'
        result={'live_stroke_pixels_match_committed':bool(args.grim),'whole_desktop_default':True,'four_pointed_steps_and_region':True,'copy_save_pin_same_png':True,'failure_retry_preserved_edits':True,'confirmed_unmap':True,'retained_image_bytes':0}
        (report/'result.json').write_text(json.dumps(result,indent=2)+'\n');print(json.dumps(result))
    finally:
        for process in reversed(processes):
            try:os.killpg(process.pid,signal.SIGTERM)
            except ProcessLookupError:pass
            try:process.wait(timeout=3)
            except subprocess.TimeoutExpired:
                try:os.killpg(process.pid,signal.SIGKILL)
                except ProcessLookupError:pass
                process.wait(timeout=3)
        for log in logs:log.close()

if __name__=='__main__':main()
