"""Ruri と reranker の出力が、transformers の版で変わるかを見る。

使い方:
    python ruri_versions.py save old.npz               # 古い版の環境で
    python ruri_versions.py save new.npz               # 新しい版の環境で
    python ruri_versions.py compare old.npz new.npz    # いちばん大きい差を出す
"""

import sys

import numpy as np

from common import RURI, RURI_REVISION, load_queries

RERANKER = "hotchpotch/japanese-reranker-cross-encoder-xsmall-v1"
RERANKER_REVISION = "8547ac84ae5aee35387aad7000b379bd1b968dc6"


def save(path: str) -> None:
    import sentence_transformers
    import torch
    import transformers

    torch.set_num_threads(4)
    queries = [query["query"] for query in load_queries()]
    documents = [
        f"検索文書: {query}についての社内の案内です。手順と担当者、締め切りを書いています。"
        for query in queries
    ]
    ruri = sentence_transformers.SentenceTransformer(RURI, revision=RURI_REVISION, device="cpu")
    embeddings = ruri.encode(
        [f"検索クエリ: {query}" for query in queries] + documents,
        batch_size=16,
        normalize_embeddings=True,
    )
    reranker = sentence_transformers.CrossEncoder(
        RERANKER, revision=RERANKER_REVISION, device="cpu", max_length=512
    )
    # 合う文書との組と、1 つずらした合わない文書との組。
    shifted = documents[1:] + documents[:1]
    pairs = [*zip(queries, documents, strict=True), *zip(queries, shifted, strict=True)]
    versions = f"transformers {transformers.__version__}・sentence-transformers {sentence_transformers.__version__}・torch {torch.__version__}"
    models = [f"{RURI}@{RURI_REVISION}", f"{RERANKER}@{RERANKER_REVISION}"]
    np.savez(path, E=embeddings, R=reranker.predict(pairs), versions=versions, models=models)
    print(versions, *models, sep="\n")


def compare(old: str, new: str) -> None:
    a, b = np.load(old), np.load(new)
    if a["models"].tolist() != b["models"].tolist():
        sys.exit("モデルの版が違うので、ライブラリの差を比べられない")
    print(f"{a['versions']} → {b['versions']}", *a["models"], sep="\n")
    for key, name in (("E", "Ruri"), ("R", "reranker")):
        print(f"{name}: 差の最大 {np.abs(a[key] - b[key]).max():.1e}")


if __name__ == "__main__":
    match sys.argv[1:]:
        case ["save", path]:
            save(path)
        case ["compare", old, new]:
            compare(old, new)
        case _:
            sys.exit(__doc__)
