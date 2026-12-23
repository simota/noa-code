import sys, re, subprocess, unicodedata
from PIL import Image, ImageDraw, ImageFont
def font(n,s): return ImageFont.truetype(subprocess.check_output(['fc-match','-f','%{file}',n],text=True),s)
lat=font('DejaVu Sans Mono',18); latb=font('DejaVu Sans Mono:bold',18); jp=font('Noto Sans Mono CJK JP',18); cap=font('Noto Sans CJK JP',14)
BASE=['#111318','#ff6188','#a9dc76','#ffd866','#78a9ff','#ab9df2','#78dce8','#d4d4d4','#6b7280','#ff6188','#a9dc76','#ffd866','#78a9ff','#ab9df2','#78dce8','#ffffff']
def c256(n):
    if n<16: return BASE[n]
    if n<232:
        n-=16; v=[0,95,135,175,215,255]; return '#%02x%02x%02x'%(v[n//36],v[(n//6)%6],v[n%6])
    g=8+10*(n-232); return '#%02x%02x%02x'%(g,g,g)
def parse(text, cols):
    rows=[]
    st={'fg':None,'bg':None,'b':False,'dim':False,'rev':False,'ul':False,'it':False}
    for line in text.split('\n'):
        cells=[]; i=0
        while i<len(line):
            m=re.match(r'\x1b\[([0-9;:]*)m',line[i:])
            if m:
                ps=[int(p) if p else 0 for p in re.split('[;:]',m.group(1))] if m.group(1) else [0]
                j=0
                while j<len(ps):
                    p=ps[j]
                    if p==0: st={'fg':None,'bg':None,'b':False,'dim':False,'rev':False,'ul':False,'it':False}
                    elif p==1: st['b']=True
                    elif p==2: st['dim']=True
                    elif p==3: st['it']=True
                    elif p==4: st['ul']=True
                    elif p==7: st['rev']=True
                    elif p==22: st['b']=st['dim']=False
                    elif p==23: st['it']=False
                    elif p==24: st['ul']=False
                    elif p==27: st['rev']=False
                    elif 30<=p<=37: st['fg']=BASE[p-30]
                    elif 90<=p<=97: st['fg']=BASE[p-90+8]
                    elif p==39: st['fg']=None
                    elif 40<=p<=47: st['bg']=BASE[p-40]
                    elif 100<=p<=107: st['bg']=BASE[p-100+8]
                    elif p==49: st['bg']=None
                    elif p in (38,48) and j+1<len(ps):
                        if ps[j+1]==5: col=c256(ps[j+2]); j+=2
                        else: col='#%02x%02x%02x'%tuple(ps[j+2:j+5]); j+=4
                        st['fg' if p==38 else 'bg']=col
                    j+=1
                i+=m.end(); continue
            if line[i]=='\x1b':
                m=re.match(r'\x1b\][^\x07]*\x07|\x1b.',line[i:]); i+=m.end(); continue
            ch=line[i]; w=2 if unicodedata.east_asian_width(ch) in 'WF' else 1
            cells.append((ch,w,dict(st)))
            if w==2: cells.append(('',0,dict(st)))
            i+=1
        rows.append(cells)
    return rows
def render(ansi, out, cols, rows_n, title, cursor=None):
    cw,ch=11,26
    rows=parse(open(ansi).read(),cols)[:rows_n]
    W=cols*cw+48; H=rows_n*ch+90
    im=Image.new('RGB',(W,H),'#e9ecf1'); d=ImageDraw.Draw(im)
    d.text((16,10),title,font=cap,fill='#25314a')
    d.rectangle((12,40,W-12,H-12),fill='#111318')
    ox,oy=24,48
    for y,cells in enumerate(rows):
        x=0
        for c,w,s in cells:
            fg=s['fg'] or '#d4d4d4'; bg=s['bg']
            if s['rev']: fg,bg=(bg or '#111318'),(s['fg'] or '#d4d4d4')
            if s['dim']: 
                r,g,b=[int(fg[k:k+2],16) for k in (1,3,5)]; fg='#%02x%02x%02x'%(int(r*.6+17*.4),int(g*.6+19*.4),int(b*.6+24*.4))
            if w==0: continue
            if bg: d.rectangle((ox+x*cw,oy+y*ch,ox+(x+w)*cw-1,oy+(y+1)*ch-1),fill=bg)
            f=jp if w==2 or ord(c)>0x2fff else (latb if s['b'] else lat)
            if c.strip(): d.text((ox+x*cw,oy+y*ch+3),c,font=f,fill=fg)
            if s['ul']: d.line((ox+x*cw,oy+(y+1)*ch-3,ox+(x+w)*cw,oy+(y+1)*ch-3),fill=fg)
            x+=w
    if cursor:
        cx,cy=cursor; d.rectangle((ox+cx*cw,oy+cy*ch+2,ox+cx*cw+1,oy+(cy+1)*ch-2),fill='#f0f3f7')
    im.save(out)
if __name__=='__main__':
    a,o,c,r,t=sys.argv[1:6]; cur=None
    if len(sys.argv)>6: cur=tuple(map(int,sys.argv[6].split(',')))
    render(a,o,int(c),int(r),t,cur)
