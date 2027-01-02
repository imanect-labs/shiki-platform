"""data/manifest.json の画像を set/images/ にそろえ、366 枚すべての中身のハッシュを確かめる。

画像はリポジトリに入れない。写真とイラストは取り寄せ、自作の図は diagrams.py が描く。
既にある画像は書き換えずに確かめるだけ。足りない画像は、ハッシュが合ったときだけ置く。
"""

import concurrent.futures
import hashlib
import io
import pathlib
import subprocess
import sys
import tempfile

import requests
from PIL import Image

from common import IMAGES, ROOT, load_manifest


def sha256(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def download(entry: dict) -> bytes:
    response = requests.get(entry["url"], timeout=60, headers={"User-Agent": "image-eval/1.0"})
    response.raise_for_status()
    if sha256(response.content) != entry["sha256_original"]:
        raise ValueError("取り寄せ元の中身が変わっている")
    if not entry["resize"]:
        return response.content
    image = Image.open(io.BytesIO(response.content)).convert("RGB")
    image.thumbnail((1280, 1280))
    buffer = io.BytesIO()
    image.save(buffer, format="JPEG", quality=88)
    return buffer.getvalue()


def save_new(path: pathlib.Path, data: bytes) -> None:
    """書き終えてから正式な名前を付ける。途中で失敗しても半端な画像を残さず、既にある画像は上書きしない。"""
    with tempfile.NamedTemporaryFile(dir=path.parent, prefix=".part-") as file:
        file.write(data)
        file.flush()
        path.hardlink_to(file.name)
    path.chmod(0o644)


def prepare(entry: dict, diagrams: pathlib.Path) -> str | None:
    """1 枚をそろえる。うまくいかなければ理由を返す。"""
    path = IMAGES / entry["file"]
    try:
        if path.exists():
            if sha256(path.read_bytes()) != entry["sha256"]:
                return (
                    f"{path.name}: 既にある画像のハッシュが合わない（消して流し直すと、そろえ直す）"
                )
            return None
        data = download(entry) if "url" in entry else (diagrams / path.name).read_bytes()
        if sha256(data) != entry["sha256"]:
            return f"{path.name}: 用意した画像のハッシュが合わない（requirements.txt の版とフォントを確かめる）"
        save_new(path, data)
    except (requests.RequestException, OSError, ValueError) as error:
        return f"{path.name}: {error}"
    return None


def main() -> None:
    IMAGES.mkdir(parents=True, exist_ok=True)
    manifest = load_manifest()
    with tempfile.TemporaryDirectory() as directory:
        if any("url" not in entry and not (IMAGES / entry["file"]).exists() for entry in manifest):
            subprocess.run([sys.executable, str(ROOT / "diagrams.py"), directory], check=True)
        with concurrent.futures.ThreadPoolExecutor(8) as executor:
            results = executor.map(lambda entry: prepare(entry, pathlib.Path(directory)), manifest)
            errors = [error for error in results if error]
    if errors:
        sys.exit("\n".join([*errors, f"{len(manifest)} 枚のうち {len(errors)} 枚がそろわない"]))
    print(f"{len(manifest)} 枚そろった（ハッシュはすべて一致）")


if __name__ == "__main__":
    main()
