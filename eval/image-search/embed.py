"""画像と問いを埋め込みにして set/emb_*.npz に置き、かかった時間とメモリを JSON の 1 行で出す（set/speed.jsonl にも足す）。

使い方:
    python embed.py eg2 --tokens 70                 # EmbeddingGemma 2（CPU・float32）
    python embed.py eg2 --tokens 70 --device cuda   # 同（GPU・bfloat16）
    python embed.py clip                            # clip-japanese-base（requirements-clip.txt の環境で流す）

画像も問いも 1 件ずつ通す。GPU の結果は emb_*_cuda.npz に分けて置く。
"""

import argparse
import json
import resource
import time

import numpy as np
import torch

from common import (
    DIMENSIONS,
    SPEED_LOG,
    dtype_for,
    embedding_path,
    load_gemma,
    load_manifest,
    load_queries,
    normalize,
    open_image,
)

CLIP = "line-corporation/clip-japanese-base"
CLIP_REVISION = "77a62f8af977acd73ec2f927fb73fdaeb13af7d1"
# clip-japanese-base の配布元のコードが、版を指定せずに読みに行く先。
CLIP_DEPENDENCIES = {
    "rinna/japanese-clip-vit-b-16": "ce22bc39e6f5dcb449e082954211acfb00c2227b",
    "rinna/japanese-roberta-base": "f93982a6f5a8bb9fd483b9deedae693091114b33",
}
WARMUP = 3


def gemma_encoders(device: str, tokens: int):
    model = load_gemma(device, tokens)

    def encode_image(image):
        return model.encode([image], normalize_embeddings=True, show_progress_bar=False)[0]

    def encode_query(query):
        return model.encode(
            [query], prompt_name="SearchQuery", normalize_embeddings=True, show_progress_bar=False
        )[0]

    return model, encode_image, encode_query


def pin_clip_dependencies() -> None:
    """CLIP_DEPENDENCIES の版を手元にそろえ、名前で読みに行く処理をそのフォルダーに向ける。

    配布元のコードには版を渡せない。取り寄せる関数だけに版を渡しても、手元に別の版があると
    そちらが使われることがあるので、フォルダーを直接読ませる。
    """
    from huggingface_hub import snapshot_download
    from transformers import PretrainedConfig, PreTrainedTokenizerBase

    folders = {
        name: snapshot_download(name, revision=revision, allow_patterns=["*.json", "*.model"])
        for name, revision in CLIP_DEPENDENCIES.items()
    }

    def redirect(cls) -> None:
        original = cls.from_pretrained.__func__

        def from_pretrained(klass, name, *args, **kwargs):
            return original(klass, folders.get(str(name), name), *args, **kwargs)

        cls.from_pretrained = classmethod(from_pretrained)

    redirect(PretrainedConfig)
    redirect(PreTrainedTokenizerBase)


def clip_encoders(device: str):
    from transformers import AutoImageProcessor, AutoModel, AutoTokenizer

    pin_clip_dependencies()

    source = {"revision": CLIP_REVISION, "trust_remote_code": True}
    dtype = dtype_for(device)
    tokenizer = AutoTokenizer.from_pretrained(CLIP, **source)
    processor = AutoImageProcessor.from_pretrained(CLIP, **source)
    model = AutoModel.from_pretrained(CLIP, torch_dtype=dtype, **source).to(device).eval()

    def to_numpy(vector):
        return (vector / vector.norm(dim=-1, keepdim=True))[0].float().cpu().numpy()

    @torch.no_grad()
    def encode_image(image):
        pixels = processor(image, return_tensors="pt")["pixel_values"].to(device, dtype)
        return to_numpy(model.get_image_features(pixel_values=pixels))

    @torch.no_grad()
    def encode_query(query):
        inputs = {key: value.to(device) for key, value in tokenizer([query]).items()}
        return to_numpy(model.get_text_features(**inputs))

    return model, encode_image, encode_query


def measure(encode, items: list, load=lambda item: item):
    """1 件ずつ通して、埋め込みとかかった秒数を返す。

    最初の数件は GPU の準備が混ざるので、先に捨てて通す。encode は CPU の numpy を返すので、
    GPU の計算が終わるまでの時間が入る。画像を開く時間は入れない。
    """
    for item in items[:WARMUP]:
        encode(load(item))
    vectors, seconds = [], []
    for item in items:
        value = load(item)
        start = time.perf_counter()
        vectors.append(encode(value))
        seconds.append(time.perf_counter() - start)
    return np.stack(vectors), np.array(seconds)


def main() -> None:
    parser = argparse.ArgumentParser(
        description=__doc__, formatter_class=argparse.RawTextHelpFormatter
    )
    parser.add_argument("model", choices=["eg2", "clip"])
    parser.add_argument(
        "--tokens",
        type=int,
        default=70,
        choices=[70, 140, 280],
        help="画像 1 枚のトークン数（eg2 だけ）",
    )
    parser.add_argument("--device", default="cpu", choices=["cpu", "cuda"])
    parser.add_argument("--threads", type=int, default=4, help="CPU のスレッド数")
    parser.add_argument(
        "--limit", type=int, help="先頭の何枚かだけで速さを見る（埋め込みは保存しない）"
    )
    args = parser.parse_args()
    torch.set_num_threads(args.threads)

    start = time.perf_counter()
    if args.model == "eg2":
        tag = f"eg2_{args.tokens}"
        model, encode_image, encode_query = gemma_encoders(args.device, args.tokens)
    else:
        tag = "clip"
        model, encode_image, encode_query = clip_encoders(args.device)
    if args.device == "cuda":
        tag += "_cuda"
    load_seconds = time.perf_counter() - start

    files = [entry["file"] for entry in load_manifest()][: args.limit]
    images, image_seconds = measure(encode_image, files, open_image)
    questions = load_queries()
    queries, query_seconds = measure(encode_query, [query["query"] for query in questions])
    for dim in DIMENSIONS[args.model]:
        normalize(images, dim, files, "画像")
        normalize(queries, dim, [query["id"] for query in questions], "問い")
    if args.limit is None:
        np.savez(embedding_path(tag), I=images, T=queries)

    report = {
        "tag": tag,
        "dim": images.shape[1],
        "params": sum(parameter.numel() for parameter in model.parameters()),
        "load_s": round(load_seconds, 1),
        "img_med_s": round(float(np.median(image_seconds)), 4),
        "img_per_s": round(len(image_seconds) / image_seconds.sum(), 2),
        "q_med_ms": round(1000 * float(np.median(query_seconds)), 1),
        "rss_gb": round(resource.getrusage(resource.RUSAGE_SELF).ru_maxrss / 1e6, 2),
        "device": args.device,
        "dtype": str(next(model.parameters()).dtype).removeprefix("torch."),
    }
    if args.device == "cuda":
        report |= {
            "gpu": torch.cuda.get_device_name(),
            "img_p95_s": round(float(np.quantile(image_seconds, 0.95)), 4),
            "q_p95_ms": round(1000 * float(np.quantile(query_seconds, 0.95)), 1),
            "gpu_allocated_gb": round(torch.cuda.max_memory_allocated() / 1e9, 2),
            "gpu_reserved_gb": round(torch.cuda.max_memory_reserved() / 1e9, 2),
        }
    line = json.dumps(report)
    print(line)
    if args.limit is None:
        with SPEED_LOG.open("a") as log:
            log.write(line + "\n")


if __name__ == "__main__":
    main()
