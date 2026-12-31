"""「近いものが無い」と言うための点の線を調べる。使い方: python threshold.py eg2_70 [eg2_70_cuda …]"""

import sys

import numpy as np

from common import embedding_path, load_manifest, load_queries
from score import normalize

THRESHOLDS = (0.66, 0.67, 0.68, 0.69, 0.70)
TRIALS = 500


def percent(values: np.ndarray) -> str:
    return f"{100 * np.mean(values):.0f}%"


def cross_validate(answered: np.ndarray, unanswered: np.ndarray, rng) -> tuple[float, float]:
    """問いの半分で線を決め、残りの半分で、残せた割合と断れた割合を見る。"""
    half_a, half_n = len(answered) // 2, len(unanswered) // 2
    kept, rejected = [], []
    for _ in range(TRIALS):
        a, n = rng.permutation(answered), rng.permutation(unanswered)
        threshold = np.quantile(a[:half_a], 0.05)
        kept.append(np.mean(a[half_a:] >= threshold))
        rejected.append(np.mean(n[half_n:] < threshold))
    return float(np.mean(kept)), float(np.mean(rejected))


def report(tag: str, rng) -> None:
    saved = np.load(embedding_path(tag))
    similarity = normalize(saved["T"]) @ normalize(saved["I"]).T
    index = {entry["file"]: i for i, entry in enumerate(load_manifest())}
    queries = load_queries()
    has_answer = np.array([bool(query["relevant"]) for query in queries])

    top = similarity.max(axis=1)
    answered, unanswered = top[has_answer], top[~has_answer]
    # 答えのある問いから正解の画像だけを抜いて、「似た画像はあるが正解は無い」問いを作る。
    without_answer = similarity.copy()
    for i, query in enumerate(queries):
        without_answer[i, [index[file] for file in query["relevant"]]] = -1
    removed = without_answer[has_answer].max(axis=1)

    print(tag)
    print(
        "  正解を抜いたときの最高点（最小・四分位・最大）:",
        np.quantile(removed, [0, 0.25, 0.5, 0.75, 1]).round(3).tolist(),
    )
    for threshold in THRESHOLDS:
        print(
            f"  線 {threshold:.2f}: 答えのある問いを残す {percent(answered >= threshold)}"
            f"・答えの無い {len(unanswered)} 問を断る {percent(unanswered < threshold)}"
            f"・正解を抜いた {len(removed)} 問を断る {percent(removed < threshold)}"
        )
    kept, rejected = cross_validate(answered, unanswered, rng)
    print(f"  半分で線を決めて残りで見る: 残す {100 * kept:.0f}%・断る {100 * rejected:.0f}%")
    total = similarity.shape[1]
    for count in (50, 100, 200, total):
        means = [
            similarity[~has_answer][:, rng.choice(total, count, replace=False)].max(axis=1).mean()
            for _ in range(50)
        ]
        print(f"  画像 {count} 枚: 答えの無い問いの最高点の平均 {np.mean(means):.3f}")


def main() -> None:
    if len(sys.argv) < 2:
        sys.exit(__doc__)
    rng = np.random.default_rng(0)
    for tag in sys.argv[1:]:
        report(tag, rng)


if __name__ == "__main__":
    main()
