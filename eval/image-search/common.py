"""画像・問い・モデルの読み込み。ほかのスクリプトから使う。"""

import json
import pathlib

import numpy as np

ROOT = pathlib.Path(__file__).resolve().parent
IMAGES = ROOT / "set" / "images"
RESULTS = ROOT / "results"
SPEED_LOG = ROOT / "set" / "speed.jsonl"

GEMMA = "google/embeddinggemma-2"
GEMMA_REVISION = "f9972ac22e696a105c482202646979e33e4b5a1e"
# 採点に使う次元。先頭がモデルの出す次元。EmbeddingGemma 2 は、先頭だけを切り出しても使える。
DIMENSIONS = {"eg2": (768, 256), "clip": (512,)}
RURI = "cl-nagoya/ruri-v3-30m"
RURI_REVISION = "24899e5de370b56d179604a007c0d727bf144504"


def load_manifest() -> list[dict]:
    return json.loads((ROOT / "data" / "manifest.json").read_text())


def load_queries() -> list[dict]:
    return json.loads((ROOT / "data" / "queries.json").read_text())


def embedding_path(tag: str) -> pathlib.Path:
    return ROOT / "set" / f"emb_{tag}.npz"


def check_vectors(vectors: np.ndarray, model: str, names: list[str], kind: str) -> None:
    """件数と次元の数を確かめ、採点に使うどの次元でも長さを 1 にそろえられるかを調べる。

    足りない・余っている次元や、NaN・無限大・長さ 0 があれば、どれかを示して止める。
    """
    expected = (len(names), DIMENSIONS[model][0])
    if vectors.shape != expected:
        raise SystemExit(f"{kind}の埋め込みの形が {vectors.shape} で、{expected} と合わない")
    for dim in DIMENSIONS[model]:
        with np.errstate(all="ignore"):
            lengths = np.linalg.norm(normalize(vectors, dim), axis=1)
        valid = np.isfinite(vectors).all(axis=1) & np.isclose(lengths, 1)
        broken = [name for name, ok in zip(names, valid, strict=True) if not ok]
        if broken:
            raise SystemExit(
                f"{kind}の埋め込み（{dim} 次元）が壊れている（{len(broken)} 件）: {', '.join(broken[:10])}"
            )


def normalize(vectors: np.ndarray, dim: int) -> np.ndarray:
    """先頭の dim 次元を取り出し、長さを 1 にそろえる。"""
    used = vectors[:, :dim]
    return used / np.linalg.norm(used, axis=1, keepdims=True)


def load_embeddings(tag: str, dim: int | None = None) -> tuple[np.ndarray, np.ndarray]:
    """保存した埋め込みを確かめ、先頭の dim 次元（既定は全部）を（画像, 問い）で返す。"""
    with np.load(embedding_path(tag)) as saved:
        images, queries = saved["I"], saved["T"]
    model = tag.split("_")[0]
    check_vectors(images, model, [entry["file"] for entry in load_manifest()], f"{tag} の画像")
    check_vectors(queries, model, [query["id"] for query in load_queries()], f"{tag} の問い")
    dim = dim or DIMENSIONS[model][0]
    return normalize(images, dim), normalize(queries, dim)


def open_image(name: str):
    """向きを直し、透明な所を白で埋めた RGB の画像を返す。"""
    from PIL import Image, ImageOps

    image = ImageOps.exif_transpose(Image.open(IMAGES / name)).convert("RGBA")
    background = Image.new("RGBA", image.size, "white")
    background.alpha_composite(image)
    return background.convert("RGB")


def dtype_for(device: str):
    """CPU は float32、GPU は bfloat16。float16 は値があふれて NaN になりうるので選べなくしてある。"""
    import torch

    if device == "cpu":
        return torch.float32
    if not torch.cuda.is_available():
        raise SystemExit(
            "GPU が見えない。CUDA 版の torch が入っているかを確かめる（README の「GPU での測り方」）"
        )
    if not torch.cuda.is_bf16_supported(including_emulation=False):
        raise SystemExit(
            "この GPU は bfloat16 を計算できない。float16 では代えられないので、別の GPU で測る"
        )
    return torch.bfloat16


def load_gemma(device: str, image_tokens: int):
    """EmbeddingGemma 2 を、画像 1 枚あたりのトークン数を決めて読み込む。音声の部分は読み込まない。"""
    from sentence_transformers import SentenceTransformer

    model = SentenceTransformer(
        GEMMA,
        revision=GEMMA_REVISION,
        device=device,
        model_kwargs={"dtype": dtype_for(device)},
        config_kwargs={"audio_config": None},
    )
    model[0].processor.image_processor.max_soft_tokens = image_tokens
    return model
