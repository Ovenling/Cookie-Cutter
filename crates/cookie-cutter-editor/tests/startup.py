#!/usr/bin/env python3
"""Compare generated full-screen textures on a private Sway compositor only."""
import argparse
import array
import fcntl
import socket
import json
import os
from pathlib import Path
import re
import selectors
import signal
import shutil
import statistics
import subprocess
import tempfile
import threading
import time


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--editor', required=True)
    baseline = parser.add_mutually_exclusive_group(required=True)
    baseline.add_argument('--gtk-editor')
    baseline.add_argument('--baseline-editor', help='Previous egui helper for like-for-like comparison')
    parser.add_argument('--capture-delay-ms', type=float, default=0., help='Synthetic delay before supplying session data')
    parser.add_argument('--sway', required=True)
    parser.add_argument('--grim', required=True)
    parser.add_argument('--wtype', required=True)
    parser.add_argument('--output', required=True)
    parser.add_argument('--runs', type=int, default=5)
    parser.add_argument('--width', type=int, default=2560)
    parser.add_argument('--height', type=int, default=1440)
    parser.add_argument('--render-node', help='Use this GPU render node with the private headless compositor')
    parser.add_argument('--known-opaque',action='store_true',help='Mark guaranteed opaque generated frames in the transport header')
    args = parser.parse_args()
    if not 1 <= args.runs <= 20 or not 640 <= args.width <= 4096 or not 480 <= args.height <= 2160:
        parser.error('runs 1..20, width 640..4096, height 480..2160 required')
    if not 0 <= args.capture_delay_ms <= 1000:
        parser.error('capture delay must be 0..1000 ms')
    previous_kind = 'baseline' if args.baseline_editor else 'gtk'
    previous_editor = args.baseline_editor or args.gtk_editor
    report = Path(args.output).resolve()
    report.mkdir(parents=True, exist_ok=True)
    runtime = Path(tempfile.mkdtemp(prefix='cookie-cutter-egui-private-'))
    runtime.chmod(0o700)
    names = [f'HEADLESS-{i}' for i in range(1, 4)]
    colors = [bytes((32,80,120,255)), bytes((150,50,30,255)), bytes((40,120,70,255))]
    width, height = args.width, args.height
    frames = runtime/'frames'
    frames.mkdir()
    # Distinct quadrants expose missing textures, output swaps, and reflection.
    for name, color in zip(names, colors):
        row = color*(width//2) + bytes((color[2],color[0],color[1],255))*(width-width//2)
        lower = bytes((color[1],color[2],color[0],255))*width
        (frames/f'{name}.rgba').write_bytes(row*(height//2) + lower*(height-height//2))
    config = runtime/'sway.conf'
    config.write_text('xwayland disable\nseat seat0 fallback true\n' + ''.join(
        f'output {name} mode {width}x{height} position {i*width} 0 scale 1\n' for i,name in enumerate(names)))
    env = os.environ.copy()
    for key in ('DISPLAY','WAYLAND_DISPLAY','WAYLAND_SOCKET','SWAYSOCK','DBUS_SESSION_BUS_ADDRESS','COOKIE_CUTTER_GTK_EDITOR_SHARED_FRAMES','COOKIE_CUTTER_GTK_EDITOR_BOOTSTRAP','COOKIE_CUTTER_GTK_EDITOR_PREWARM','GDK_DEBUG'):
        env.pop(key, None)
    env.update(XDG_CONFIG_HOME=str(runtime/'config'), XDG_CACHE_HOME=str(runtime/'cache'), GTK_THEME='Adwaita:dark', XDG_RUNTIME_DIR=str(runtime), WLR_BACKENDS='headless', WLR_HEADLESS_OUTPUTS='3',
               WLR_RENDERER='pixman', WLR_LIBINPUT_NO_DEVICES='1', COOKIE_CUTTER_PRIVATE_COMPOSITOR_TEST='1',
               GDK_BACKEND='wayland', GSK_RENDERER='gl', GDK_DISABLE='dmabuf',
               LIBGL_ALWAYS_SOFTWARE='1', GALLIUM_DRIVER='llvmpipe')
    if args.render_node:
        if not re.fullmatch(r'/dev/dri/renderD[0-9]+', args.render_node):
            parser.error('--render-node must name a DRM render node')
        env.pop('LIBGL_ALWAYS_SOFTWARE', None)
        env.pop('GALLIUM_DRIVER', None)
        env.update(WLR_RENDERER='gles2', WLR_RENDER_DRM_DEVICE=args.render_node)
    processes, logs, rows = [], [], []
    frame_fds = []
    for name in names:
        fd = os.memfd_create('cookie-cutter-generated-fixture', os.MFD_CLOEXEC | os.MFD_ALLOW_SEALING)
        data = memoryview((frames/f'{name}.rgba').read_bytes())
        while data:
            data = data[os.write(fd, data):]
        fcntl.fcntl(fd, fcntl.F_ADD_SEALS, fcntl.F_SEAL_WRITE | fcntl.F_SEAL_GROW | fcntl.F_SEAL_SHRINK | fcntl.F_SEAL_SEAL)
        frame_fds.append(fd)

    def launch(command, tag, **kw):
        log = (report/f'{tag}.stderr').open('wb'); logs.append(log)
        p = subprocess.Popen(command, env=env, stderr=log, start_new_session=True, **kw)
        processes.append(p)
        return p
    def screenshot(name, tag):
        path = report/f'{tag}-{name}.ppm'
        subprocess.run([args.grim,'-t','ppm','-o',name,str(path)],env=env,check=True,timeout=10)
        with path.open('rb') as stream:
            assert stream.readline().strip() == b'P6'
            w,h = map(int,stream.readline().split())
            assert stream.readline().strip() == b'255'
            pixels = stream.read()
        assert (w,h,len(pixels)) == (width,height,width*height*3)
        return pixels
    def pixel(pixels,x,y):
        i=(y*width+x)*3
        return pixels[i:i+3]
    def check_pixels(tag):
        for name,color in zip(names,colors):
            pixels=screenshot(name,tag)
            for x,y,want in [(width//4,height//3,color[:3]),(width*3//4,height//3,bytes((color[2],color[0],color[1]))),
                             (width//4,height*3//4,bytes((color[1],color[2],color[0])))]:
                got=pixel(pixels,x,y)
                assert all(abs(a-b)<=1 for a,b in zip(got,want)), (tag,name,x,y,got,want)
    def memory(pid):
        s=Path(f'/proc/{pid}/smaps_rollup').read_text()
        result={}
        for key in ('Rss','Pss','Private_Clean','Private_Dirty'):
            result[key+'_KiB']=int(re.search(rf'^{key}:\s+(\d+)',s,re.M)[1])
        return result
    def rect(x,y,w,h):
        return {'min':{'x':x,'y':y},'max':{'x':x+w,'y':y+h}}
    try:
        log=(report/'sway.stdout').open('wb');logs.append(log)
        sway=launch([args.sway,'--unsupported-gpu','--config',str(config)],'sway',stdout=log)
        deadline=time.monotonic()+10
        while not list(runtime.glob('wayland-*.lock')):
            assert sway.poll() is None, 'Private compositor exited'
            if time.monotonic()>deadline: raise TimeoutError('Compositor startup')
            time.sleep(.02)
        env['WAYLAND_DISPLAY']=next(runtime.glob('wayland-*.lock')).name.removesuffix('.lock')
        env['SWAYSOCK']=str(next(runtime.glob('sway-ipc.*.sock')))
        # Keep a virtual keyboard capability alive, on this private connection only.
        launch([args.wtype,'-s','120000'],'keyboard',stdout=subprocess.DEVNULL)
        for run in range(args.runs):
            for kind in (('egui',previous_kind) if run%2==0 else (previous_kind,'egui')):
                tag=f'{run:02}-{kind}'
                command=[args.editor if kind=='egui' else previous_editor]
                parent_socket, child_socket = socket.socketpair()
                env['COOKIE_CUTTER_GTK_EDITOR_SHARED_FRAMES'] = '1'
                env['COOKIE_CUTTER_GTK_EDITOR_PREWARM'] = '1'
                start=time.monotonic()
                p=launch(command,tag,stdin=child_socket,stdout=subprocess.PIPE,bufsize=0)
                if child_socket:
                    child_socket.close()

                selector=selectors.DefaultSelector();selector.register(p.stdout,selectors.EVENT_READ)
                buffered=bytearray();lines=[]
                def read_line(timeout=20):
                    end=time.monotonic()+timeout
                    while b'\n' not in buffered:
                        if not selector.select(max(0,end-time.monotonic())): raise TimeoutError(f'{tag}: output timeout')
                        block=os.read(p.stdout.fileno(),65536)
                        if not block: raise RuntimeError(f'{tag}: exited unexpectedly; see stderr')
                        buffered.extend(block)
                    line,_,tail=buffered.partition(b'\n');buffered[:]=tail
                    decoded=line.decode();lines.append(decoded)
                    with (report/f'{tag}.stdout').open('a') as output_log:
                        output_log.write(decoded+'\n')
                    return decoded
                writer_error=[]
                def feed_session():
                    try:
                        time.sleep(max(0, start + args.capture_delay_ms / 1000 - time.monotonic()))
                        def send(obj, fd=None):
                            data=json.dumps(obj,separators=(',',':')).encode()+b'\n'
                            if fd is None:
                                parent_socket.sendall(data)
                            else:
                                sent=parent_socket.sendmsg([data],[(socket.SOL_SOCKET,socket.SCM_RIGHTS,array.array('i',[fd]))])
                                parent_socket.sendall(data[sent:])
                        outputs=[{'output_name':n,'logical_rect':rect(i*width,0,width,height),'document_rect':rect(i*width,0,width,height)} for i,n in enumerate(names)]
                        send({'kind':'begin-session','bootstrap':{'pantry':{},'rolling_pin':{},'region_targets':[],'profiles':[{} for _ in range(9)],'output_names':names,'canvas_outputs':outputs,'active_tool':'region','editor':{},'tool_defaults':{},'save_as':False,'maximum_frame_bytes':256*1024*1024}})
                        for name,fd in zip(names,frame_fds):
                            send({'kind':'canvas-shared-frame','output_name':name,'width':width,'height':height,'byte_len':width*height*4,'known_opaque':args.known_opaque},fd)
                        send({'kind':'canvas-state','state':{'dim_amount':0,'regions':[],'padded_regions':[],'export_scale_120':120,'rotating_objects':False,'undimmed_regions':[],'objects':[],'selected_regions':[],'selected_objects':[],'object_marquee':None}})
                    except Exception as error:
                        writer_error.append(str(error))
                writer=None
                writer=threading.Thread(target=feed_session,daemon=True);writer.start()
                while True:
                    line=read_line()
                    if json.loads(line)['kind']=='ready': break
                elapsed=(time.monotonic()-start)*1000
                time.sleep(.2)
                row={'run':run,'kind':kind,'spawn_to_ready_ms':elapsed,**memory(p.pid)}
                rows.append(row)
                print(json.dumps(row),flush=True)
                if run == 0: check_pixels(tag)
                writer.join(timeout=5)
                assert not writer.is_alive() and not writer_error, writer_error
                parent_socket.close()
                assert p.wait(timeout=5)==0, f'{tag}: abnormal exit'
                rest=p.stdout.read().decode()
                (report/f'{tag}.stdout').write_text('\n'.join(lines)+'\n'+rest)
                selector.close()
                # Verify every editor surface vanished after normal teardown.
                for name in names:
                    pixels=screenshot(name,f'{tag}-closed')
                    assert pixel(pixels,width//4,height//3)==bytes((0,0,0)), 'Surface remained after exit'
        summary={kind:{metric:statistics.median(row[metric] for row in rows if row['kind']==kind)
                      for metric in ('spawn_to_ready_ms','Rss_KiB','Pss_KiB')}
                 for kind in ('egui',previous_kind)}
        (report/'result.json').write_text(json.dumps({'rows':rows,'medians':summary,
            'egui_editor':args.editor,
            previous_kind+'_editor':previous_editor,
            'synthetic_capture_delay_ms':args.capture_delay_ms,
            'known_opaque_frames':args.known_opaque,
            'fixture':{'outputs':3,'width':width,'height':height,'scale':1,'renderer':args.render_node or 'llvmpipe'},
            'limitations':['Generated textures, no capture','Both production helpers receive the same empty scene and sealed source buffers',
                *(['egui callback and GTK after-paint readiness are different software milestones'] if args.gtk_editor else []),
                'Delay models capture overlap; no actual capture, daemon, physical keypress, or scanout measurement',
                'Helper process memory only; no GPU or whole-system memory comparison']},indent=2)+'\n')
        print('PASS',json.dumps(summary),flush=True)
    finally:
        for p in reversed(processes):
            # Nix wrappers can leave a compositor child after the wrapper exits.
            # Every launch owns its own session; clean the entire process group.
            try: os.killpg(p.pid, signal.SIGTERM)
            except ProcessLookupError: pass
            try: p.wait(timeout=3)
            except subprocess.TimeoutExpired: pass
            try: os.killpg(p.pid, signal.SIGKILL)
            except ProcessLookupError: pass
            p.wait()
        for fd in frame_fds:os.close(fd)
        for log in logs:log.close()
        shutil.rmtree(runtime)


if __name__=='__main__':
    main()
