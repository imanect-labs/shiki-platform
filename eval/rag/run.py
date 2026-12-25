"""RAG の層別評価を 1 回回す（知識・解析・埋め込み・検索・リランク・生成の層）。

    RAG_EVAL=1 uv run python run.py [--min-rerank-score 0.45] [--top-k 5] [--label base]

`RAG_EVAL=1` が無ければ何もしないで終了 0（PR の CI では回さない）。

1. 見本文書を作る（corpus/build.py）
2. Rust の CLI（`crates/chat/examples/rag_eval`）を呼ぶ。新しいテナントに見本文書を取り込み、
   各問の解析（チャンクに正解の一節があるか）と、検索の段階ごとの診断と、製品と同じ検索・
   プロンプトで作った回答とその採点（どちらも llm-gateway 経由）を書く
3. 先頭行に設定を足した結果を `results/<日時>[-<label>].jsonl` に書き、層ごとのまとめの表を出す
   （同じ名前の `.md` にも書く）

接続先は CLI の環境変数（`RAG_EVAL_DATABASE_URL`・`RAG_EVAL_LLM_*` など・README）。2 回分の差は
compare.py。
"""

from __future__ import annotations

import argparse
import datetime as dt
import json
import os
import subprocess
import sys
import tempfile
import tomllib
from pathlib import Path

import layers

ROOT = Path(__file__).resolve().parent
REPO = ROOT.parents[1]
RESULTS = ROOT / "results"


def parser_version() -> dict:
    """ingestion-worker の解析器（docling）の版（uv.lock から）。"""
    lock = tomllib.loads((REPO / "ingestion-worker" / "uv.lock").read_text(encoding="utf-8"))
    versions = {p["name"]: p.get("version") for p in lock.get("package", [])}
    return {
        "name": "docling",
        "version": versions.get("docling"),
        "source": "ingestion-worker/uv.lock",
    }


def git_commit() -> str | None:
    try:
        out = subprocess.run(
            ["git", "rev-parse", "HEAD"], cwd=REPO, capture_output=True, text=True, check=True
        )
    except (OSError, subprocess.CalledProcessError):
        return None
    return out.stdout.strip()


def header(cli_config: dict, label: str | None, started: str) -> dict:
    """結果の先頭行: この実行の設定（プロンプトの版・LLM は CLI が書く）。"""
    return {
        "prompt_version": None,
        "llm": None,
        **cli_config,
        "type": "config",
        "label": label,
        "started_at": started,
        "git_commit": git_commit(),
        "parser": parser_version(),
    }


def read_jsonl(path: Path) -> list[dict]:
    return [json.loads(line) for line in path.read_text(encoding="utf-8").splitlines() if line]


def summary(records: list[dict]) -> str:
    config = records[0]
    rows = layers.summarize(records[1:], int(config["top_k"]))
    n = len(layers.answerable(records[1:]))
    nk = sum(1 for r in records[1:] if r.get("no_knowledge") is True)
    settings = ", ".join(
        f"{k}={config.get(k)}"
        for k in ("embedding_model", "reranker", "min_rerank_score", "rerank_pool", "top_k")
    )
    llm = config.get("llm") or {}
    prompt = config.get("prompt_version") or {}
    lines = [
        f"設定: {settings}, parser=docling {config['parser']['version']}",
        f"LLM: {llm.get('kind')}（回答 {llm.get('answer_model')}・判定 {llm.get('judge_model')}）, "
        f"プロンプト: 回答 {(prompt.get('answer') or {}).get('sha256_12')}・"
        f"判定 {(prompt.get('judge') or {}).get('version')}",
        f"対象: {n} 問＋知識が無い問題 {nk} 問",
    ]
    if llm.get("kind") == "stub":
        lines.append(
            "注意: LLM が決定的スタブ（stub）のため、知識・生成の層の数値は品質を表さない"
            "（RAG_EVAL_LLM_KIND などで実モデルを指定する）"
        )
    return "\n".join(lines) + "\n\n" + layers.table(rows)


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawTextHelpFormatter)
    ap.add_argument("--min-rerank-score", help="リランクの下限（未指定は足切りなし）")
    ap.add_argument("--top-k", type=int, default=5)
    ap.add_argument("--rerank-pool", type=int, default=16)
    ap.add_argument("--label", help="結果のファイル名に付ける名前")
    ap.add_argument("--out", type=Path, help="結果の JSONL（既定 results/<日時>.jsonl）")
    ap.add_argument("--skip-build", action="store_true", help="corpus/build.py を飛ばす")
    args = ap.parse_args(argv)

    if os.environ.get("RAG_EVAL") != "1":
        print("RAG_EVAL=1 が無いため何もしません")
        return 0

    started = dt.datetime.now(dt.UTC).strftime("%Y%m%dT%H%M%SZ")
    out = args.out or RESULTS / f"{started}{'-' + args.label if args.label else ''}.jsonl"
    if out.suffix != ".jsonl":
        # まとめの表は同じ名前の .md に書くので、.md などを渡すと結果を上書きしてしまう。
        print(f"--out は .jsonl で終わるパスにする: {out}", file=sys.stderr)
        return 2
    out.parent.mkdir(parents=True, exist_ok=True)
    if not args.skip_build:
        subprocess.run([sys.executable, str(ROOT / "corpus" / "build.py")], check=True)

    env = {
        **os.environ,
        "RAG_EVAL": "1",
        "RAG_EVAL_TOP_K": str(args.top_k),
        "RAG_EVAL_RERANK_POOL": str(args.rerank_pool),
        "RAG_EVAL_MIN_RERANK_SCORE": args.min_rerank_score or "",
    }
    with tempfile.TemporaryDirectory(prefix="rag-eval-") as tmp:
        raw = Path(tmp) / "raw.jsonl"
        cmd = [
            "cargo", "run", "-q", "-p", "shiki-chat", "--example", "rag_eval", "--",
            "--questions", str(ROOT / "data" / "questions.json"),
            "--corpus-dir", str(ROOT / "corpus"),
            "--index-dir", str(Path(tmp) / "index"),
            "--out", str(raw),
        ]  # fmt: skip
        subprocess.run(cmd, cwd=REPO, env=env, check=True)
        records = read_jsonl(raw)

    if not records or records[0].get("type") != "config":
        print("CLI の出力の先頭が設定の行ではありません", file=sys.stderr)
        return 1
    records[0] = header(records[0], args.label, started)
    out.write_text(
        "".join(json.dumps(r, ensure_ascii=False) + "\n" for r in records), encoding="utf-8"
    )
    text = summary(records)
    out.with_suffix(".md").write_text(text + "\n", encoding="utf-8")
    print(f"結果: {out}\n\n{text}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
