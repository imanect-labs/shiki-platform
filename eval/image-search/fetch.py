"""data/manifest.json の画像を set/images/ にそろえ、366 枚すべての中身のハッシュを確かめる。

画像はリポジトリに入れない。写真とイラストは取り寄せ、自作の図は diagrams.py が描く。
既にある画像は取り寄せ直さないが、ハッシュは毎回確かめる。
"""

import concurrent.futures
import hashlib
import io
import subprocess
import sys

import requests
from PIL import Image

from common import IMAGES, ROOT, load_manifest


def sha256(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def download(entry: dict) -> None:
    response = requests.get(entry["url"], timeout=60, headers={"User-Agent": "image-eval/1.0"})
    response.raise_for_status()
    if sha256(response.content) != entry["sha256_original"]:
        raise ValueError("取り寄せ元の中身が変わっている")
    path = IMAGES / entry["file"]
    if entry["resize"]:
        image = Image.open(io.BytesIO(response.content)).convert("RGB")
        image.thumbnail((1280, 1280))
        image.save(path, quality=88)
    else:
        path.write_bytes(response.content)


def prepare(entry: dict) -> str | None:
    """1 枚をそろえる。うまくいかなければ理由を返す。"""
    path = IMAGES / entry["file"]
    try:
        if "url" in entry and not path.exists():
            download(entry)
        if sha256(path.read_bytes()) != entry["sha256"]:
            return f"{entry['file']}: 中身のハッシュが合わない（requirements.txt の版とフォントを確かめ、消してから流し直す）"
    except (requests.RequestException, OSError, ValueError) as error:
        return f"{entry['file']}: {error}"
    return None


def main() -> None:
    IMAGES.mkdir(parents=True, exist_ok=True)
    subprocess.run([sys.executable, str(ROOT / "diagrams.py"), str(IMAGES)], check=True)
    manifest = load_manifest()
    with concurrent.futures.ThreadPoolExecutor(8) as executor:
        errors = [error for error in executor.map(prepare, manifest) if error]
    if errors:
        sys.exit("\n".join([*errors, f"{len(manifest)} 枚のうち {len(errors)} 枚がそろわない"]))
    print(f"{len(manifest)} 枚そろった（ハッシュはすべて一致）")


if __name__ == "__main__":
    main()
