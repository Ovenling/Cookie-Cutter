"""Native hidden-tool shortcuts and direct single-tool category acceptance."""
import json,subprocess,time
from geometry import center,widgets

def check(args,env,runtime,report,names,response,editor,pointer,snapshot,close):
    assert pointer is not None and args.wtype
    log=report/'editor.stderr'
    disabled=set(args.disabled_tools)
    groups=[('Pen',[('pencil','Pencil'),('brush','Brush')]),('Shapes',[(name,title)for name,title in [('rectangle','Rectangle'),('star','Star'),('heart','Heart'),('polygon','N-gon'),('triangle','Triangle'),('diamond','Diamond'),('hexagon','Hexagon'),('ellipse','Ellipse')]]),('Privacy',[(name,title)for name,title in [('blur','Blur'),('pixelate','Pixelate'),('smart-censor','Censor'),('strong-blur','Strong blur'),('strong-pixelate','Strong pixelate')]])]
    geometry=widgets(log,names[0])
    for title in ['Region','Select','Copy','Save','Pin']:assert title in geometry,(title,geometry)
    for name,title in [('qr','QR'),('arrow','Arrow'),('step','Step'),('text','Text'),('eraser','Eraser')]:assert(title in geometry)==(name not in disabled),(name,geometry)
    for category,tools in groups:
        enabled=[title for name,title in tools if name not in disabled]
        if len(enabled)==1:assert enabled[0] in geometry and category not in geometry,(category,geometry)
        elif not enabled:assert category not in geometry,(category,geometry)
        else:assert category in geometry,(category,geometry)
    snapshot('tools-filtered')
    # Disabled Q/P/Shift+S must not queue hidden QR/Pencil/Star activation.
    for name,command in [('qr',['q']),('pencil',['p']),('star',['-M','shift','s','-m','shift'])]:
        if name in disabled:subprocess.run([args.wtype,*command],env=env,check=True,timeout=5)
    time.sleep(.2)
    assert 'QR result' not in widgets(log,names[0])
    def click(title):
        x,y=center(log,names[0],title)
        for action in ['press','release']:
            pointer.stdin.write(f'{round(x)} {round(y)} {action}\n'.encode());pointer.stdin.flush();time.sleep(.08)
    def activate(title,tool,shape=None):
        click(title)
        while True:
            command=response()
            if command['kind']=='update-tool-defaults' and shape:assert command['tool_defaults']['rectangle']['shape']==shape,command
            if command['kind']=='activate-tool':assert command['tool']==tool,command;break
    if 'brush' not in disabled and 'pencil' in disabled:activate('Brush','brush')
    if 'triangle' not in disabled and all(name in disabled for name,_ in groups[1][1]if name!='triangle'):activate('Triangle','rectangle','triangle')
    if 'pixelate' not in disabled and all(name in disabled for name,_ in groups[2][1]if name!='pixelate'):activate('Pixelate','pixelate')
    activate('Region','region');activate('Select','pointer')
    assert not (runtime/'uri-requests.json').exists()
    snapshot('tools-protected-select')
    close();editor.wait(timeout=10);assert editor.returncode==0
    (report/'result.json').write_text(json.dumps({'disabled_tools':args.disabled_tools,'category_collapse':True,'disabled_shortcuts':True,'region_select_present':True},indent=2)+'\n')
