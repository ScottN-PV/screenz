"""Generate headless Edge viewports and a second, Gaussian-blurred control. No network."""
from pathlib import Path
from playwright.sync_api import sync_playwright
from PIL import Image, ImageDraw, ImageFilter, ImageFont, ImageChops
from io import BytesIO
import struct

folder = Path("target/glass")
folder.mkdir(exist_ok=True)
page = Path(__file__).with_suffix(".html").resolve().as_uri()
paths = []
for seed in range(6):
    path = [0]
    for step in [12, 28, 84, 180, 32, 248, 16, 112, 264, 48, 152, 220]:
        path.append(path[-1] + step + seed * 4)
    paths.append(path)
positions = sorted({y for path in paths for y in path} | {3100})
(folder/"paths").write_text("\n".join(" ".join(map(str, p)) for p in paths))

def synthetic(image, dark, scale):
    def d(n): return round(n*scale)
    bg, ink = ((31,35,41), (234,237,245)) if dark else ((255,255,255), (29,32,36))
    patch = image.crop((d(268),d(608),d(452),d(720)))
    blur = patch.filter(ImageFilter.GaussianBlur(d(16)))
    glass = Image.blend(blur, Image.new("RGB", blur.size, bg), .8)
    r = (d(40),d(68),d(145)-1,d(92)-1)
    mask = Image.new("L", patch.size)
    ImageDraw.Draw(mask).rounded_rectangle(r, d(12), fill=255)
    shadow = ImageChops.offset(mask, 0, d(2)).filter(ImageFilter.GaussianBlur(d(2)))
    patch.paste((0,0,0),mask=shadow.point(lambda v:v//7))
    patch.paste(glass,mask=mask)
    draw = ImageDraw.Draw(patch, "RGBA")
    draw.rounded_rectangle(r,d(12),outline=(116,125,140,153),width=d(1))
    draw.text((d(62),d(79)), "Scroll to end", fill=ink, anchor="lm",
              font=ImageFont.truetype("segoeui.ttf", d(12)))
    draw.line([(d(49),d(78)),(d(53),d(82)),(d(57),d(78))],fill=ink,width=d(2))
    out = image.copy()
    out.paste(patch,(d(268),d(608)))
    return out

def write_delta(file, base, img):
    rect = ImageChops.difference(base,img).getbbox()
    assert rect and rect[1] >= img.height * .78, rect
    file.write(struct.pack("<4I", *rect))
    file.write(img.crop(rect).convert("RGBA").tobytes("raw","BGRA"))

with sync_playwright() as pw:
    edge = pw.chromium.launch(channel="msedge", headless=True, args=[
        "--disable-background-networking","--disable-sync","--disable-component-update",
        "--host-resolver-rules=MAP * ~NOTFOUND","--no-proxy-server","--mute-audio",
        "--disable-extensions","--hide-scrollbars","--disable-gpu"])
    for pct in (100,125,150):
        scale = pct/100
        size = int(720*scale)
        tab = edge.new_page(viewport={"width":2160,"height":4320}, device_scale_factor=scale, offline=True)
        for theme in ("light","dark"):
            prefix = folder/f"{theme}-{pct}"
            # Rasterize the document once to avoid unrelated subpixel glyph changes across compositor tiles.
            tab.goto(f"{page}?theme={theme}&source")
            png = prefix.with_suffix(".png").resolve()
            tab.screenshot(path=png,clip={"x":0,"y":0,"width":720,"height":3820})
            clean = Image.open(png).convert("RGB")

            for first in range(0,len(positions),6):
                group = positions[first:first+6]
                tab.goto(f"{page}?theme={theme}&doc={png.as_uri()}&positions="+",".join(map(str,group)))
                raw = tab.screenshot(clip={"x":0,"y":0,"width":2160,"height":720*len(group)})
                sheet = Image.open(BytesIO(raw)).convert("RGB")
                for i,y in enumerate(group):
                    frames = [sheet.crop((n*size,i*size,(n+1)*size,(i+1)*size)) for n in range(3)]
                    base = frames[0]
                    offset = int(y*scale)
                    assert not ImageChops.difference(base,clean.crop((0,offset,size,offset+size))).getbbox(), (pct,theme,y)
                    with open(f"{prefix}-{y}","wb") as file:
                        for img in [synthetic(base,theme=="dark",scale),*frames[1:]]:
                            write_delta(file,base,img)
            Path(f"{prefix}-doc").write_bytes(clean.convert("RGBA").tobytes("raw","BGRA"))
            print(pct,theme,len(positions),flush=True)
        tab.close()
    edge.close()
