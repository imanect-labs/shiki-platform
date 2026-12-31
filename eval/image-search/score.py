"""README の「結果」の表と、その内訳を出す。

使い方:
    python score.py                  # set/ の埋め込みから採点する（採点の中身は set/scores.json）
    python score.py --device cuda    # GPU で作った埋め込みから採点する（set/scores_cuda.json）
    python score.py --from-results   # モデルを流さず、リポジトリに入っている results/ から表を出し直す
"""

import argparse
import json

import numpy as np

from common import RESULTS, ROOT, SPEED_LOG, embedding_path, load_manifest, load_queries

# （埋め込みの名前, 次元, 表での呼び名）
SETTINGS = [
    ("eg2_70", 768, "EmbeddingGemma 2・70 トークン・768 次元"),
    ("eg2_70", 256, "同・256 次元"),
    ("eg2_140", 768, "140 トークン・768 次元"),
    ("eg2_140", 256, "同・256 次元"),
    ("eg2_280", 768, "280 トークン・768 次元"),
    ("eg2_280", 256, "同・256 次元"),
    ("clip", 512, "clip-japanese-base・512 次元"),
]
TARGETS = {"photo": "写真", "illustration": "イラスト", "diagram": "図・画面"}
CATEGORIES = ("物", "場面", "雰囲気", "用途")


def normalize(vectors: np.ndarray) -> np.ndarray:
    return vectors / np.linalg.norm(vectors, axis=1, keepdims=True)


def score(tag: str, dim: int) -> list[dict]:
    """問いごとに、正解がいちばん上に出た順位と、点の様子を返す。"""
    files = [entry["file"] for entry in load_manifest()]
    index = {file: i for i, file in enumerate(files)}
    saved = np.load(embedding_path(tag))
    # 768 次元の先頭だけを使うときも、長さをそろえ直す。
    similarity = normalize(saved["T"][:, :dim]) @ normalize(saved["I"][:, :dim]).T
    rows = []
    for query, scores in zip(load_queries(), similarity, strict=True):
        order = np.argsort(-scores)
        position = {int(i): rank for rank, i in enumerate(order, start=1)}
        top = float(scores[order[0]])
        rows.append(
            {
                "id": query["id"],
                "q": query["query"],
                "t": query["target"],
                "c": query["category"],
                "rank": min((position[index[file]] for file in query["relevant"]), default=None),
                "top": top,
                "z": float((top - scores.mean()) / scores.std()),
                "gap": float(top - scores[order[5]]),
                "top5": [files[i] for i in order[:5]],
            }
        )
    return rows


def hit(rows: list[dict], k: int = 5) -> float:
    """k 位までに正解が入った問いの割合（%）。"""
    return 100 * float(np.mean([row["rank"] <= k for row in rows]))


def separation(answered: list[dict], unanswered: list[dict], key: str) -> tuple[float, float]:
    """答えのある問いと無い問いの点の分かれ方（AUC）と、答えのある問いの 95% を残す線で断れる割合。"""
    a = np.array([row[key] for row in answered])
    n = np.array([row[key] for row in unanswered])
    return float(np.mean(a[:, None] > n[None])), float(np.mean(n < np.quantile(a, 0.05)))


def split(rows: list[dict]) -> tuple[list[dict], list[dict]]:
    return [row for row in rows if row["rank"]], [row for row in rows if not row["rank"]]


def percent(value: float) -> str:
    return "100" if value == 100 else f"{value:.1f}"


def print_table(results: dict[str, list[dict]], speeds: dict[str, dict]) -> None:
    answered, _ = split(next(iter(results.values())))
    counts = [f"{name} ({sum(row['t'] == t for row in answered)})" for t, name in TARGETS.items()]
    header = ["設定", "全体", *counts, "1 位が正解", "画像（枚/秒）", "問い 1 件"]
    print("| " + " | ".join(header) + " |")
    print("|---" * len(header) + "|")
    shown = set()
    for tag, dim, label in SETTINGS:
        if f"{tag}/{dim}" not in results:
            continue
        answered, _ = split(results[f"{tag}/{dim}"])
        cells = [hit(answered)]
        cells += [hit([row for row in answered if row["t"] == target]) for target in TARGETS]
        cells.append(hit(answered, 1))
        if tag in shown:
            speed = ["同じ", "同じ"]
        elif tag in speeds:
            rate = speeds[tag]["img_per_s"]
            speed = [
                f"{rate:.1f}" if rate >= 10 else f"{rate:.2f}",
                f"{speeds[tag]['q_med_ms']:.0f} ms",
            ]
        else:
            speed = ["-", "-"]
        shown.add(tag)
        print("| " + " | ".join([label, *map(percent, cells), *speed]) + " |")


def print_details(name: str, rows: list[dict]) -> None:
    answered, unanswered = split(rows)
    auc, rejected = separation(answered, unanswered, "top")
    mrr = np.mean([1 / row["rank"] for row in answered])
    print(f"\n{name}: MRR {mrr:.3f}")
    print(
        f"  答えのある問いの 95% を残す線で、答えの無い問いを断れる割合 {100 * rejected:.0f}%（AUC {auc:.2f}）"
    )
    by_category = {}
    for category in CATEGORIES:
        group = [row for row in answered if row["c"] == category]
        by_category[f"{category}({len(group)})"] = f"{hit(group):.0f}"
    print("  分類別（%）:", by_category)
    print(
        "  5 位までに入らなかった問い:",
        [(row["id"], row["q"], row["rank"]) for row in answered if row["rank"] > 5],
    )
    for label, group in (("答えあり", answered), ("答えなし", unanswered)):
        quartiles = np.quantile([row["top"] for row in group], [0, 0.25, 0.5, 0.75, 1])
        print(f"  {label}の最高点（最小・四分位・最大）:", quartiles.round(3).tolist())


def read_speeds(path, suffix: str) -> dict[str, dict]:
    """名前ごとの速さ。同じ名前が何度もあれば、あとの行を使う。"""
    if not path.exists():
        return {}
    rows = [json.loads(line) for line in path.read_text().splitlines()]
    return {row["tag"].removesuffix(suffix): row for row in rows if row["tag"].endswith(suffix)}


def main() -> None:
    parser = argparse.ArgumentParser(
        description=__doc__, formatter_class=argparse.RawTextHelpFormatter
    )
    source = parser.add_mutually_exclusive_group()
    source.add_argument("--device", default="cpu", choices=["cpu", "cuda"])
    source.add_argument("--from-results", action="store_true")
    args = parser.parse_args()

    if args.from_results:
        results = json.loads((RESULTS / "scores.json").read_text())
        speeds = read_speeds(RESULTS / "speed.jsonl", "")
    else:
        suffix = "_cuda" if args.device == "cuda" else ""
        results = {
            f"{tag}/{dim}": score(tag + suffix, dim)
            for tag, dim, _ in SETTINGS
            if embedding_path(tag + suffix).exists()
        }
        if not results:
            raise SystemExit("埋め込みが無い。先に embed.py を流すか、--from-results を付ける")
        speeds = read_speeds(SPEED_LOG, suffix)
        (ROOT / "set" / f"scores{suffix}.json").write_text(json.dumps(results, ensure_ascii=False))

    print_table(results, speeds)
    for name, rows in results.items():
        print_details(name, rows)


if __name__ == "__main__":
    main()
