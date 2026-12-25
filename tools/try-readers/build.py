"""Builds the try-it page: `python3 build.py <data> <keys> <out> [wasm-bindgen]`.

<out>/page/index.html is the page as published, with the sample files cut into 4 MiB pieces beside it;
<out>/rustgis-native-readers.html is the copy to download, which reads any address by HTTP range.
"""
import base64, datetime, json, pathlib, subprocess, sys

here = pathlib.Path(__file__).resolve().parent
data, keys, out = map(pathlib.Path, sys.argv[1:4])
bindgen = sys.argv[4] if len(sys.argv) > 4 else "wasm-bindgen"
wasm = here / "target/wasm32-unknown-unknown/release/try_readers.wasm"
glue = out / "glue"
subprocess.run([bindgen, "--target", "no-modules", "--no-typescript", "--out-dir", glue, wasm], check=True)
PIECE = 4 << 20
# A JPEG 2000 file's start is an image to the page's host, so it is carried in the page as one, labelled.
HEAD = 64 << 10
SAMPLES = [
    ("s1", "s2", data / "tci20.jp2", keys / "jp2.json", "Sentinel-2 true colour, 2 July 2024",
     "https://sentinel-s2-l2a.s3.eu-central-1.amazonaws.com/tiles/32/T/LQ/2024/7/2/0/R20m/TCI.jp2"),
    ("s2", "cmip6", data / "cmip6_tas.nc", keys / "nc.json", "GFDL-ESM4 monthly air temperature, 1950 to 2014",
     "https://esgf-world.s3.amazonaws.com/CMIP6/CMIP/NOAA-GFDL/GFDL-ESM4/historical/r1i1p1f1/Amon/tas/gr1/v20190726/"
     "tas_Amon_GFDL-ESM4_historical_r1i1p1f1_gr1_195001-201412.nc"),
]
page = out / "page"
page.mkdir(parents=True, exist_ok=True)
samples = []
for button, name, file, key, label, url in SAMPLES:
    raw = file.read_bytes()
    (page / name).mkdir(exist_ok=True)
    head = raw[:HEAD] if file.suffix == ".jp2" else b""
    rest = raw[len(head):]
    for i in range(0, len(rest), PIECE):
        (page / name / f"{i // PIECE:03}.bin").write_bytes(rest[i:i + PIECE])
    samples.append({"button": button, "parts": f"{name}/", "block": PIECE,
                    "head": f"data:image/jp2;base64,{base64.b64encode(head).decode()}" if head else "", "length": len(raw), "url": url, "label": label,
                    "refs": json.loads(key.read_text())})
text = lambda p: (here / "web" / p).read_text()
html = text("page.html")
rows = "".join(f"<div class=row><b>{g}</b><strong>{v}</strong><span>{n}</span></div>\n" for g, v, n in json.loads((here / "board.json").read_text()))
board = text("board.html").replace("%ROWS%", rows).replace("%DATE%", f"{datetime.datetime.now(datetime.UTC):%-d %B %Y, %H:%M} UTC")
parts = {
    "%WASM%": base64.b64encode((glue / "try_readers_bg.wasm").read_bytes()).decode(),
    "%GLUE%": (glue / "try_readers.js").read_text(),
    "%WORKER%": text("worker.js"), "%SAMPLES%": json.dumps(samples), "%VIEWER%": text("viewer.js"),
}
assert not any("</script" in v for v in parts.values())
for mode, body, target in [("page", board, page / "index.html"), ("copy", "", out / "rustgis-native-readers.html")]:
    h = html.replace("%MODE%", mode).replace("%BODY%", body)
    for k, v in parts.items():
        h = h.replace(k, v)
    target.write_text(h)
    print(target, len(h))
