import json
import subprocess
import sys
from pathlib import Path
from PIL import Image, ImageDraw, ImageFont

def font(name, size):
    path = subprocess.check_output(['fc-match','-f','%{file}',name],text=True)
    return ImageFont.truetype(path,size)

latin=font('DejaVu Sans Mono',18)
japanese=font('Noto Sans Mono CJK JP',18)
heading=font('Noto Sans CJK JP',16)
caption=font('Noto Sans CJK JP',11)
palette=['#111318','#ff6188','#a9dc76','#ffd866','#78a9ff','#ab9df2','#78dce8','#d4d4d4','#888f99','#ff6188','#a9dc76','#ffd866','#78a9ff','#ab9df2','#78dce8','#ffffff']
directory=Path(sys.argv[1])
output=Path(sys.argv[2]);output.mkdir(parents=True,exist_ok=True)
for source in sorted(directory.glob('*.json')):
    data=json.loads(source.read_text())
    cw,ch=11,26
    width=data['columns']*cw+64
    height=data['rows']*ch+116
    im=Image.new('RGB',(width,height),'#eef1f5')
    draw=ImageDraw.Draw(im)
    stage='改善前' if data['stage']=='before' else '改善後'
    draw.text((24,13),f"{stage} | {data['columns']}列 × {data['rows']}行 | PTY出力の再現",font=heading,fill='#25314a')
    draw.rounded_rectangle((16,48,width-16,height-52),radius=8,fill='#111318')
    for row,cells in enumerate(data['cells']):
        for column,cell in enumerate(cells):
            text=cell['text']
            if not text or not cell['width']:
                continue
            fill='#d4d4d4'
            if cell['palette']:
                fill=palette[cell['foreground']] if cell['foreground']<16 else '#d4d4d4'
            face=japanese if cell['width']==2 else latin
            draw.text((32+column*cw,61+row*ch),text,font=face,fill=fill)
    x,y=data['cursor']['x'],data['cursor']['y']
    draw.rectangle((32+x*cw,64+y*ch,33+x*cw,85+y*ch),fill='#f0f3f7')
    draw.text((22,height-42),'記録したANSIを固定フォント・配色で再生。Noa実機の画像ではありません。',font=caption,fill='#59647a')
    im.save(output/(source.stem+'.png'))
    print(output/(source.stem+'.png'))
