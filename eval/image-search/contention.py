"""文書の検索の問い（Ruri 1 件）の遅れを、画像の取り込みの有無とスレッド数で測る（別プロセス）。"""

import subprocess, sys, time, json, numpy as np, torch
from sentence_transformers import SentenceTransformer

if len(sys.argv) > 2:
    k = int(sys.argv[2])
    torch.set_num_threads(k)
    from PIL import Image

    m = SentenceTransformer(
        "google/embeddinggemma-2",
        device="cpu",
        model_kwargs={"dtype": torch.float32},
        config_kwargs={"audio_config": None},
    )
    m[0].processor.image_processor.max_soft_tokens = 70
    fs = [x["file"] for x in json.load(open("data/manifest.json"))]
    print("ready", flush=True)
    n = 0
    t = time.time()
    for f in fs * 9:
        m.encode(
            [Image.open("set/images/" + f).convert("RGB")], show_progress_bar=False
        )
        n += 1
        print(n / (time.time() - t), flush=True)
import os

torch.set_num_threads(int(os.environ["DT"]))
m = SentenceTransformer("cl-nagoya/ruri-v3-30m", device="cpu")
w = ["検索文書: " + "商品の在庫と配送の手順を説明する文書です。" * 20] * 8


def lat(n=40):
    m.encode(["検索クエリ: 段ボール"])
    a = []
    for _ in range(n):
        t = time.time()
        m.encode(["検索クエリ: 倉庫の写真"])
        a.append(time.time() - t)
    t = time.time()
    [m.encode(w) for _ in range(3)]
    d = (time.time() - t) / 3
    return f"問い1件 中央値 {1000 * np.median(a):.0f}ms / p95 {1000 * np.quantile(a, 0.95):.0f}ms、文書8件 {d:.2f}s"


print("画像なし:", lat())
for k in (int(os.environ["IT"]),):
    p = subprocess.Popen(
        os.environ["PRE"].split() + [sys.executable, sys.argv[0], "bg", str(k)],
        stdout=subprocess.PIPE,
        stderr=subprocess.DEVNULL,
        text=True,
    )
    while p.stdout.readline().strip() != "ready":
        pass
    time.sleep(3)
    r = lat()
    p.terminate()
    L = [x for x in p.stdout.read().split() if x]
    print(
        f"画像あり（{k}スレッド）:",
        r,
        "画像",
        round(float(L[-1]), 2) if L else None,
        "枚/秒",
    )
