import sys, math, glob, os
from PIL import Image, ImageDraw
def lin(c): c/=255; return c/12.92 if c<=.04045 else ((c+.055)/1.055)**2.4
def unlin(c): c=max(0,min(1,c)); return round(255*(12.92*c if c<=.0031308 else 1.055*c**(1/2.4)-.055))
def oklab(r,g,b):
    r,g,b=lin(r),lin(g),lin(b)
    l=(.4122214708*r+.5363325363*g+.0514459929*b)**(1/3); m=(.2119034982*r+.6806995451*g+.1073969566*b)**(1/3); s=(.0883024619*r+.2817188376*g+.6299787005*b)**(1/3)
    return .2104542553*l+.793617785*m-.0040720468*s, 1.9779984951*l-2.428592205*m+.4505937099*s, .0259040371*l+.7827717662*m-.808675766*s
def rgb(L,C,h):
    a,b=C*math.cos(h),C*math.sin(h)
    l=(L+.3963377774*a+.2158037573*b)**3; m=(L-.1055613458*a-.0638541728*b)**3; s=(L-.0894841775*a-1.291485548*b)**3
    return tuple(map(unlin,(4.0767416621*l-3.3077115913*m+.2309699292*s,-1.2684380046*l+2.6097574011*m-.3413193965*s,-.0041960863*l-.7034186147*m+1.707614701*s)))
def lum(c): r,g,b=map(lin,c); return .2126*r+.7152*g+.0722*b
def ratio(a,b): a,b=lum(a),lum(b); return (max(a,b)+.05)/(min(a,b)+.05)
def accent(img):
    # same square crop the app shows, so letterbox bars above and below still count but near-black is skipped
    w,h=img.size; s=min(w,h); img=img.crop(((w-s)//2,(h-s)//2,(w+s)//2,(h+s)//2)).resize((32,32),Image.BOX)
    bins=[[0,0,0,0] for _ in range(24)]; colored=0
    for p in img.getdata():
        L,a,b=oklab(*p); C=math.hypot(a,b)
        if L<.18 or L>.97 or C<.035: continue
        w=C*(1-abs(L-.62)); k=int((math.atan2(b,a)%math.tau)/math.tau*24)%24
        e=bins[k]; e[0]+=w; e[1]+=a*w; e[2]+=b*w; e[3]+=1; colored+=1
    if colored<1024*.04: return None
    score=[bins[i-1][0]*.5+bins[i][0]+bins[(i+1)%24][0]*.5 for i in range(24)]
    i=max(range(24),key=lambda i:score[i]); g=[bins[i-1],bins[i],bins[(i+1)%24]]
    t=sum(e[0] for e in g); a=sum(e[1] for e in g)/t; b=sum(e[2] for e in g)/t
    return math.hypot(a,b), math.atan2(b,a)
if __name__=='__main__':
    files=sorted(glob.glob(sys.argv[1]+'/*.img')); W=8; cell=150; rows=(len(files)+W-1)//W
    sheet=Image.new('RGB',(W*cell,rows*(cell+70)),(15,15,14)); d=ImageDraw.Draw(sheet); worst=99
    for n,f in enumerate(files):
        try: im=Image.open(f).convert('RGB')
        except Exception as e: print('skip',f); continue
        x,y=(n%W)*cell,(n//W)*(cell+70); w,h=im.size; s=min(w,h)
        sheet.paste(im.crop(((w-s)//2,(h-s)//2,(w+s)//2,(h+s)//2)).resize((cell-10,cell-10)),(x+5,y+5))
        r=accent(im)
        if r is None: dk,lt,room=(237,236,233),(23,23,21),(24,24,23); tag='mono'
        else:
            C,h2=r; c=min(max(C,.06),.13); dk,lt,room=rgb(.80,c,h2),rgb(.50,c,h2),rgb(.23,min(c,.05),h2); tag=f'{math.degrees(h2)%360:.0f}'
        k1,k2,k3=ratio(dk,(15,15,14)),ratio(lt,(251,251,249)),ratio((237,236,233),room); worst=min(worst,k1,k2,k3)
        for j,c in enumerate((dk,lt,room)): d.rectangle((x+5+j*47,y+cell,x+5+j*47+45,y+cell+40),fill=c)
        d.text((x+6,y+cell+46),tag,fill=(200,200,200)); print(os.path.basename(f),im.size,tag,f'dark {k1:.1f} light {k2:.1f} room {k3:.1f}')
    print('worst contrast',round(worst,2)); sheet.save(sys.argv[2])
