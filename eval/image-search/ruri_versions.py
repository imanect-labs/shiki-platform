"""Ruri と reranker の出力が transformers の版で変わるかを見る。usage: ruri.py <out.npz>"""

import sys, json, numpy as np, torch, transformers, sentence_transformers

torch.set_num_threads(4)
from sentence_transformers import SentenceTransformer, CrossEncoder

q = [x["query"] for x in json.load(open("data/queries.json"))]
docs = [
    "検索文書: "
    + x
    + "についての社内の案内です。手順と担当者、締め切りを書いています。"
    for x in q
]
m = SentenceTransformer("cl-nagoya/ruri-v3-30m", device="cpu")
E = m.encode(
    ["検索クエリ: " + x for x in q] + docs, batch_size=16, normalize_embeddings=True
)
r = CrossEncoder(
    "hotchpotch/japanese-reranker-cross-encoder-xsmall-v1", device="cpu", max_length=512
)
R = r.predict(
    [(a, b) for a, b in zip(q, docs)] + [(a, b) for a, b in zip(q, docs[1:] + docs[:1])]
)
np.savez(sys.argv[1], E=E, R=R)
print(
    transformers.__version__,
    sentence_transformers.__version__,
    torch.__version__,
    E.shape,
    R[:3],
)
