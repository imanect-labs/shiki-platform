"""RAG 評価セット（data/questions.json）の検査。

    uv run python check.py [--questions PATH]

見ること:
- JSON Schema（schema/question.schema.json）に合う
- id が一意
- gold_file が corpus/corpus.json にあり、問題の kind が文書の kind と合う
- gold_passages が正規化後 8 文字以上で、gold_file の原文にそのまま（空白の並びの違いだけ許す）含まれる
- 知識が無い問題は gold_file が null で、probe_keywords がコーパスのどの原文にも現れない
- 知識が無い問題の割合が 8〜15%、問題数が 50 以上、4 種の文書の問題がそろっている

問題があれば 1 件 1 行で出して終了コード 1。
"""

from __future__ import annotations

import argparse
import json
import sys
import unicodedata
from collections import Counter
from dataclasses import dataclass
from pathlib import Path

import jsonschema

ROOT = Path(__file__).resolve().parent
SCHEMA_PATH = ROOT / "schema" / "question.schema.json"
QUESTIONS_PATH = ROOT / "data" / "questions.json"
CORPUS_PATH = ROOT / "corpus" / "corpus.json"
SRC_DIR = ROOT / "corpus" / "src"

MIN_QUESTIONS = 50
NO_KNOWLEDGE_RATIO = (0.08, 0.15)
REQUIRED_DOC_KINDS = ("table_pdf", "scanned_pdf", "regulation", "jargon")
# 正規化後の一節の最小の長さ。短すぎる一節は答えの場所を特定しない（空なら何にでも一致する）。
MIN_PASSAGE_CHARS = 8

# 原文の記法（表の区切り・強調・見出し）は解析の結果で形が変わるので、照合では落とす。
_MARKUP = str.maketrans("", "", "|*#`")


def normalize(text: str) -> str:
    """照合用の正規化: NFKC → 表・強調・見出しの記号を除く → 空白（改行を含む）をすべて除く。

    日本語は解析器によって行の折り返しや語間の空白の入り方が変わるため、空白は詰めずに消す。
    """
    t = unicodedata.normalize("NFKC", text).translate(_MARKUP)
    return "".join(t.split())


def collapse_ws(text: str) -> str:
    """検査用の厳しい正規化: NFKC → 空白（改行を含む）の並びを 1 つの空白に詰める。記号は残す。

    正解の一節が原文に「そのまま」あることは、空白の違いだけを許してこちらで確かめる。
    `normalize()` は解析結果やチャンクとの照合用（記号や空白の入り方が解析器で変わる）で、
    検査に使うと、原文に無い記号や語の区切りを持つ一節まで通してしまう。
    """
    return " ".join(unicodedata.normalize("NFKC", text).split())


@dataclass
class Corpus:
    documents: dict[str, dict]  # name -> {src, format, kind}
    sources: dict[str, str]  # name -> normalize() 済みの原文（キーワード・チャンク照合用）
    strict_sources: dict[str, str]  # name -> collapse_ws() 済みの原文（一節の検査用）

    @classmethod
    def load(cls, corpus_path: Path = CORPUS_PATH, src_dir: Path = SRC_DIR) -> Corpus:
        docs = json.loads(corpus_path.read_text(encoding="utf-8"))["documents"]
        documents = {d["name"]: d for d in docs}
        raw = {n: (src_dir / d["src"]).read_text(encoding="utf-8") for n, d in documents.items()}
        return cls(
            documents,
            {n: normalize(t) for n, t in raw.items()},
            {n: collapse_ws(t) for n, t in raw.items()},
        )


def check(data: object, corpus: Corpus, schema: dict | None = None) -> list[str]:
    """評価セットを検査し、見つかった問題を返す（空なら合格）。"""
    schema = schema or json.loads(SCHEMA_PATH.read_text(encoding="utf-8"))
    errors: list[str] = []

    validator = jsonschema.Draft202012Validator(schema)
    for e in sorted(validator.iter_errors(data), key=lambda e: list(e.absolute_path)):
        where = "/".join(str(p) for p in e.absolute_path) or "(root)"
        errors.append(f"schema: {where}: {e.message}")
    if errors:
        # 形が崩れていると以降の検査が意味をなさないので、ここで返す。
        return errors

    assert isinstance(data, dict)
    questions: list[dict] = data["questions"]

    for qid, n in Counter(q["id"] for q in questions).items():
        if n > 1:
            errors.append(f"{qid}: id が {n} 件で重複している")

    for q in questions:
        qid = q["id"]
        if not qid.startswith(q["kind"] + "-"):
            errors.append(f"{qid}: id の接頭辞が kind（{q['kind']}）と合わない")
        if q["no_knowledge"]:
            for kw in q["probe_keywords"]:
                if not normalize(kw):
                    errors.append(f"{qid}: 知識が無い問題のキーワード「{kw}」が正規化後に空")
                    continue
                hits = [n for n, s in corpus.sources.items() if normalize(kw) in s]
                if hits:
                    errors.append(
                        f"{qid}: 知識が無い問題のキーワード「{kw}」がコーパスにある（{', '.join(sorted(hits))}）"
                    )
            continue
        doc = corpus.documents.get(q["gold_file"])
        if doc is None:
            errors.append(f"{qid}: gold_file「{q['gold_file']}」が corpus.json に無い")
            continue
        if doc["kind"] != q["kind"]:
            errors.append(f"{qid}: kind「{q['kind']}」が文書の kind「{doc['kind']}」と合わない")
        src = corpus.strict_sources[q["gold_file"]]
        for p in q["gold_passages"]:
            norm = normalize(p)
            if len(norm) < MIN_PASSAGE_CHARS:
                # 空白や記号だけの一節は正規化で空（か極端に短く）なり、どの原文にも「含まれる」ことになる。
                errors.append(
                    f"{qid}: 一節が正規化後 {len(norm)} 文字で、{MIN_PASSAGE_CHARS} 文字に足りない:「{p}」"
                )
            elif collapse_ws(p) not in src:
                errors.append(f"{qid}: 一節が {q['gold_file']} の原文に無い:「{p}」")

    total = len(questions)
    if total < MIN_QUESTIONS:
        errors.append(f"問題数が {total} 件で、{MIN_QUESTIONS} 件に足りない")
    nk = sum(1 for q in questions if q["no_knowledge"])
    lo, hi = NO_KNOWLEDGE_RATIO
    if total and not (lo <= nk / total <= hi):
        errors.append(
            f"知識が無い問題の割合が {nk}/{total}={nk / total:.1%} で、{lo:.0%}〜{hi:.0%} の外"
        )
    kinds = Counter(q["kind"] for q in questions)
    for k in REQUIRED_DOC_KINDS:
        if kinds[k] == 0:
            errors.append(f"種別 {k} の問題が無い")
    return errors


def summarize(data: dict) -> str:
    qs = data["questions"]
    kinds = Counter(q["kind"] for q in qs)
    nk = sum(1 for q in qs if q["no_knowledge"])
    parts = ", ".join(f"{k}={kinds[k]}" for k in sorted(kinds))
    return f"{len(qs)} 問（{parts}）・知識が無い問題 {nk} 問（{nk / len(qs):.1%}）"


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description="RAG 評価セットの検査")
    ap.add_argument("--questions", type=Path, default=QUESTIONS_PATH)
    args = ap.parse_args(argv)
    data = json.loads(args.questions.read_text(encoding="utf-8"))
    errors = check(data, Corpus.load())
    if errors:
        for e in errors:
            print(f"NG {e}")
        print(f"{len(errors)} 件の問題があります", file=sys.stderr)
        return 1
    print(f"OK {summarize(data)}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
