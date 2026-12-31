"""data/manifest.json の画像を set/images/ に取り寄せる（リポジトリには入れない）。自作の図は diagrams.py が描く。"""

import concurrent.futures as cf
import hashlib
import io
import json
import pathlib
import subprocess
import sys

import requests
from PIL import Image

ROOT = pathlib.Path(__file__).parent
OUT = ROOT / "set" / "images"


def fetch(m: dict) -> str | None:
    if (OUT / m["file"]).exists():
        return None
    raw = requests.get(
        m["url"], timeout=60, headers={"User-Agent": "image-eval/1.0"}
    ).content
    if hashlib.sha256(raw).hexdigest() != m["sha256_original"]:
        return f"{m['file']}: 取り寄せ元の中身が変わっている"
    if m["resize"]:
        im = Image.open(io.BytesIO(raw)).convert("RGB")
        im.thumbnail((1280, 1280))
        im.save(OUT / m["file"], quality=88)
    else:
        (OUT / m["file"]).write_bytes(raw)
    return None


if __name__ == "__main__":
    OUT.mkdir(parents=True, exist_ok=True)
    manifest = json.loads((ROOT / "data" / "manifest.json").read_text())
    subprocess.run([sys.executable, str(ROOT / "diagrams.py"), str(OUT)], check=True)
    with cf.ThreadPoolExecutor(8) as ex:
        errors = [e for e in ex.map(fetch, [m for m in manifest if "url" in m]) if e]
    print("\n".join(errors) or f"{len(manifest)} 枚そろった")
    sys.exit(bool(errors))
