"""2 回分の層別評価の結果を層ごとに並べ、差を出す。

    uv run python compare.py results/A.jsonl results/B.jsonl

設定（先頭行）で違うものと、層ごとの数値（割合の差はポイント）を Markdown の表で出す。
"""

from __future__ import annotations

import argparse
import sys
from pathlib import Path

import layers
from run import read_jsonl

# 比べても意味が無い（実行ごとに必ず変わる）設定。
VOLATILE = {"type", "tenant", "started_at", "label"}


def config_diff(a: dict, b: dict) -> list[str]:
    keys = sorted((set(a) | set(b)) - VOLATILE)
    return [f"| {k} | {a.get(k)} | {b.get(k)} |" for k in keys if a.get(k) != b.get(k)]


def compare(a: list[dict], b: list[dict]) -> str:
    ca, cb = a[0], b[0]
    diff = config_diff(ca, cb)
    head = (
        ["## 設定の違い", "", "| 設定 | A | B |", "|---|---|---|", *diff]
        if diff
        else ["## 設定の違い", "", "なし"]
    )
    rows_a = layers.summarize(a[1:], int(ca["top_k"]))
    rows_b = layers.summarize(b[1:], int(cb["top_k"]))
    return "\n".join(
        [*head, "", "## 層ごとの差（B − A）", "", layers.compare_table(rows_a, rows_b)]
    )


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawTextHelpFormatter)
    ap.add_argument("a", type=Path)
    ap.add_argument("b", type=Path)
    args = ap.parse_args(argv)
    a, b = read_jsonl(args.a), read_jsonl(args.b)
    for path, records in ((args.a, a), (args.b, b)):
        if not records or records[0].get("type") != "config":
            print(f"{path}: 先頭行が設定ではありません（run.py の結果を渡す）", file=sys.stderr)
            return 1
    print(f"A: {args.a.name}\nB: {args.b.name}\n")
    print(compare(a, b))
    return 0


if __name__ == "__main__":
    sys.exit(main())
