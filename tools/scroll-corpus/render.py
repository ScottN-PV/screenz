"""Render local layers with headless Edge. Run from the workspace root before edge_pages."""
import subprocess
import tempfile
import time
from pathlib import Path
from PIL import Image

edge = Path(r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe")
html = Path(__file__).with_name("pages.html").resolve()
out = Path("target/edge-pages").resolve()
out.mkdir(exist_ok=True)
groups = ["article,cards,code,log,chat", "files,table,files-hover,table-hover,fixed"]
with tempfile.TemporaryDirectory(dir=out, ignore_cleanup_errors=True) as profile:
    for dpi in [100, 125]:
        w, h = 900 * dpi // 100, 4800 * dpi // 100
        for index, group in enumerate(groups):
            png = Path(profile) / f"{dpi}-{index}.png"
            subprocess.run([
                str(edge), "--headless=new", "--no-first-run", "--disable-extensions",
                "--disable-background-networking", "--disable-sync", "--no-default-browser-check",
                "--disable-component-update", "--host-resolver-rules=MAP * ~NOTFOUND",
                "--no-proxy-server", "--disable-gpu", "--hide-scrollbars", "--mute-audio",
                f"--user-data-dir={profile}", f"--force-device-scale-factor={dpi/100}",
                "--window-size=4500,4800", f"--screenshot={png}", html.as_uri()+"?"+group,
            ], check=True, timeout=60, capture_output=True)
            for _ in range(300):
                if png.exists() and not (Path(profile)/"lockfile").exists():
                    break
                time.sleep(0.05)
            with Image.open(png) as image:
                assert image.size == (5*w,h),image.size
                for i, name in enumerate(group.split(",")):
                    layer = image.crop((i*w,0,(i+1)*w,h if name!="fixed" else 240*dpi//100))
                    assert layer.convert("L").getextrema()[0] != layer.convert("L").getextrema()[1]
                    (out / f"{name}-{dpi}.bgra").write_bytes(layer.convert("RGBA").tobytes("raw","BGRA"))
            print(dpi,group)
