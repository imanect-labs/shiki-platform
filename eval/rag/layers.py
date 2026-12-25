"""RAG の層別評価の集計（結果の JSONL → 層ごとの数値）。I/O を持たない純関数だけを置く。

結果の 1 問の記録（`crates/chat/examples/rag_eval` が書く）:

    {"type": "question", "id": ..., "kind": ..., "no_knowledge": false,
     "parse": {"ingest_status": "succeeded", "chunk_count": 12,
               "passages": [{"passage_index": 0, "match": "found" | "split" | "missing"}]},
     "diagnose": {"dense": <SearchDiagnosis>, "keyword": ..., "hybrid": ...},
     "answer": {"context": {"gold_in_context": true, "result_count": 5, "chunk_ids": [...]},
                "text": "<回答>", "judge": {"raw": "<採点の LLM の応答>"} | {"error": ...}}
               | {"error": ...}}

`answer` は CLI の生成の段（チャットの古典注入と同じ検索・プロンプト・llm-gateway 経由）。正解の
文書が文脈に入らなかった問題は `context` だけで `text` を持たない（LLM を呼ばない）。知識が無い問題は
`parse`・`diagnose` を持たず `answer` だけを持つ。

`<SearchDiagnosis>` は `SearchService::diagnose` の結果そのまま（失敗時は `{"error": ...}`）。
順位はすべてチャンク単位の 1 始まりで、正解の文書の最良チャンクの位置。

**各層は前の層が成功した問題だけで数える**（前の層で落ちた問題を後ろの層の失敗に数えない）:

| 層 | 母数 | 成功 |
|---|---|---|
| 解析 | 知識が無い問題以外 | 正解の一節がすべて、いずれかのチャンクにそのまま入っている |
| 埋め込み | 解析の成功（診断に失敗した問題を除く） | dense 単独・keyword 単独の候補で k 位以内 |
| 検索 | 埋め込みの成功（dense 単独か keyword 単独のどちらかで k 位以内） | post-filter（二段 authz の後段）を通った／融合＋post-filter 後（リランク前）で k 位以内 |
| リランク | 検索の成功 | リランク後（足切り前）・足切り後で k 位以内。下限で落ちた割合・順位の変化 |
| 生成 | リランクの成功のうち、正解の一節がすべて文脈（製品と同じ検索の上位 k 件のうち正解の文書のチャンク）に入った | `facts` がすべて回答にある（照合）／LLM 判定で正しい・忠実 |
| 知識 | 知識が無い問題 | LLM 判定で「分からない」と答えた |

診断（`SearchService::diagnose`）がエラーを返した問題は、検索の品質ではなく実行の失敗なので、
埋め込み以降の母数から外し、「実行」の行に件数を出す（未ヒットとして数えない）。

融合の順位は製品の検索と同じく post-filter を通った候補の中での順位で、post-filter 前の融合の
順位は診断に無い。そのため post-filter は「通ったか」を別の行で数え、融合はその後の順位で数える。

生成の呼び出しが失敗した問題は生成・知識の母数から、判定の呼び出しが失敗した・応答が JSON として
読めなかった問題は LLM 判定の行の母数から外し、「実行」の行に件数を出す（回答の品質ではないため）。
事実の照合は判定と独立に、回答ができた問題で数える。
"""

from __future__ import annotations

import json
from collections.abc import Callable, Iterable
from dataclasses import dataclass

from check import normalize

LAYERS = ("知識", "解析", "実行", "埋め込み", "検索", "リランク", "生成")


@dataclass(frozen=True)
class Metric:
    """まとめの表の 1 行。`hits / total`（`total == 0` なら割合なし）。"""

    layer: str
    name: str
    base: str
    hits: int
    total: int

    @property
    def rate(self) -> float | None:
        return self.hits / self.total if self.total else None


@dataclass(frozen=True)
class Value:
    """割合でない数値（順位の変化の平均など）。"""

    layer: str
    name: str
    base: str
    value: float | None
    count: int


def _rank(diag: dict | None, *path: str) -> int | None:
    node: object = diag
    for key in path:
        if not isinstance(node, dict):
            return None
        node = node.get(key)
    return node if isinstance(node, int) else None


def _within(rank: int | None, k: int) -> bool:
    return rank is not None and rank <= k


def parse_ok(record: dict) -> bool:
    """解析層: 正解の一節がすべて、いずれかのチャンクにそのまま入っている。"""
    passages = (record.get("parse") or {}).get("passages") or []
    return bool(passages) and all(p.get("match") == "found" for p in passages)


def parse_split(record: dict) -> bool:
    """解析層の失敗のうち、一節がチャンクの境界で割れていた（解析ではなく分割の問題）。"""
    passages = (record.get("parse") or {}).get("passages") or []
    return any(p.get("match") == "split" for p in passages) and not any(
        p.get("match") == "missing" for p in passages
    )


def _diag(record: dict, mode: str) -> dict | None:
    d = (record.get("diagnose") or {}).get(mode)
    return d if isinstance(d, dict) and "error" not in d else None


def diagnose_failed(record: dict) -> bool:
    """いずれかのモードの診断がエラーを返した（サービスの障害など。検索の未ヒットとは分ける）。"""
    diag = record.get("diagnose") or {}
    return any(
        not isinstance(diag.get(mode), dict) or "error" in diag[mode]
        for mode in ("dense", "keyword", "hybrid")
    )


def post_filter_passed(record: dict) -> bool:
    """hybrid の post-filter（OpenFGA の file 粒度の判定）で拒否されなかった。"""
    d = _diag(record, "hybrid")
    return d is not None and d.get("post_filter_allowed") is True


def dense_hit(record: dict, k: int) -> bool:
    return _within(_rank(_diag(record, "dense"), "dense", "rank"), k)


def keyword_hit(record: dict, k: int) -> bool:
    return _within(_rank(_diag(record, "keyword"), "keyword", "rank"), k)


def fusion_rank(record: dict) -> int | None:
    """hybrid の融合＋post-filter 後（リランク前）の順位。post-filter で拒否されたら None。"""
    d = _diag(record, "hybrid")
    if d is None or d.get("post_filter_allowed") is not True:
        return None
    return _rank(d, "fusion", "rank")


def search_hit(record: dict, k: int) -> bool:
    return _within(fusion_rank(record), k)


def reached_rerank(record: dict) -> bool:
    """融合の順位が rerank_pool 以内（リランクに回った）。"""
    d = _diag(record, "hybrid")
    pool = _rank(d, "fusion", "pool_limit")
    rank = fusion_rank(record)
    return rank is not None and pool is not None and rank <= pool


def rerank_rank(record: dict) -> int | None:
    return _rank(_diag(record, "hybrid"), "rerank", "rank")


def final_rank(record: dict) -> int | None:
    """足切り後の順位（この順で上位 top_k 件が検索結果になる）。"""
    return _rank(_diag(record, "hybrid"), "final_rank")


def dropped_by_min(record: dict) -> bool:
    """リランクには残ったが、下限（min_rerank_score）未満で足切りされた。"""
    return rerank_rank(record) is not None and final_rank(record) is None


def _answer(record: dict) -> dict:
    a = record.get("answer")
    return a if isinstance(a, dict) else {}


def gold_in_context(record: dict) -> bool:
    """正解の文書のチャンクが、回答を作る文脈（製品と同じ検索の上位 k 件）に入った。"""
    return (_answer(record).get("context") or {}).get("gold_in_context") is True


def gold_passage_in_context(record: dict) -> bool:
    """正解の一節がすべて、文脈に入った正解の文書のチャンクにある（生成の層の母数）。

    文書が文脈に入っても、答えの一節を含むチャンクが入っているとは限らない。
    """
    return (_answer(record).get("context") or {}).get("gold_passage_in_context") is True


def judge_verdict(record: dict) -> dict | None:
    """採点の LLM の応答（JSON）を読む。読めなければ None。

    モデルは JSON の前後に説明やコードフェンスを付けることがあるので、最初の `{` から最後の `}`
    までを読む。`faithful` と `abstained` が真偽値でなければ読めなかったものとする。
    """
    raw = (_answer(record).get("judge") or {}).get("raw")
    if not isinstance(raw, str):
        return None
    start, end = raw.find("{"), raw.rfind("}")
    if start < 0 or end <= start:
        return None
    try:
        v = json.loads(raw[start : end + 1])
    except json.JSONDecodeError:
        return None
    if not isinstance(v, dict):
        return None
    if not isinstance(v.get("faithful"), bool) or not isinstance(v.get("abstained"), bool):
        return None
    # 正解のある問題では correct の真偽値が必須（欠落・null は判定の失敗で、不正解ではない）。
    # null を許すのは知識が無い問題だけ。
    correct = v.get("correct")
    if record.get("no_knowledge") is True:
        if correct is not None and not isinstance(correct, bool):
            return None
    elif not isinstance(correct, bool):
        return None
    return v


def generated(record: dict) -> bool:
    """生成の段を回すべき問題だった（知識が無い問題か、正解の一節が文脈に入った問題）。

    検索から失敗した問題（`answer` が `error` だけ）は文脈に入ったか分からないが、実行の失敗として
    数えるためにここに入れる。
    """
    # 生成の段が無かった頃の結果（`answer` を持たない）は数えない。
    if "answer" not in record:
        return False
    return (
        record.get("no_knowledge") is True
        or gold_passage_in_context(record)
        or "error" in _answer(record)
    )


def answer_failed(record: dict) -> bool:
    """回答の生成（または手前の検索）に失敗した（回答の品質とは分ける）。"""
    a = _answer(record)
    return "error" in a or not isinstance(a.get("text"), str)


def judge_failed(record: dict) -> bool:
    """回答はできたが、判定の呼び出しに失敗した、または判定が JSON として読めなかった。"""
    return not answer_failed(record) and judge_verdict(record) is None


def normalize_fact(text: str) -> str:
    """事実の照合用の正規化: `check.normalize()`（NFKC・記号と空白を除く）に加えて桁区切りを除く。"""
    return normalize(text).replace(",", "")


def fact_hits(record: dict) -> tuple[int, int]:
    """回答に含まれていた事実（記録の `facts`）の数と、事実の数（正規化した部分一致）。"""
    facts = [f for f in record.get("facts") or [] if isinstance(f, str)]
    text = normalize_fact(_answer(record).get("text") or "")
    return sum(1 for f in facts if normalize_fact(f) in text), len(facts)


def _count(
    layer: str, name: str, base: str, records: list[dict], ok: Callable[[dict], bool]
) -> Metric:
    return Metric(layer, name, base, sum(1 for r in records if ok(r)), len(records))


def answerable(records: Iterable[dict]) -> list[dict]:
    return [r for r in records if r.get("type") == "question" and r.get("no_knowledge") is not True]


def summarize(records: Iterable[dict], k: int) -> list[Metric | Value]:
    """層ごとの数値。各層は前の層が成功した問題だけを母数にする。"""
    records = list(records)
    qs = answerable(records)
    parsed_all = [r for r in qs if parse_ok(r)]
    # 診断に失敗した問題は、検索の未ヒットと混ぜないよう後ろの層の母数から外す。
    parsed = [r for r in parsed_all if not diagnose_failed(r)]
    # hybrid は dense と keyword を融合するので、どちらかで k 位以内に入った問題を埋め込みの成功とする。
    embedded = [r for r in parsed if dense_hit(r, k) or keyword_hit(r, k)]
    searched = [r for r in embedded if search_hit(r, k)]
    moved = [
        fusion_rank(r) - rr
        for r in searched
        if (rr := rerank_rank(r)) is not None and fusion_rank(r) is not None
    ]
    no_knowledge = [
        r for r in records if r.get("type") == "question" and r.get("no_knowledge") is True
    ]
    # 生成・知識の層: 生成すべきだった問題のうち、呼び出しや判定の読み取りに失敗したものは外す。
    to_generate = [r for r in [*no_knowledge, *qs] if generated(r)]
    # 事実の照合は回答ができた問題で、LLM 判定の行は判定も読めた問題で数える（判定が読めなくても
    # 照合の数値は出す）。
    nk_judged = [r for r in no_knowledge if judge_verdict(r) is not None]
    # 生成の層も前の層（リランク: 足切り後 k 位以内）が成功した問題だけで数え、そのうえで正解の一節が
    # 実際に文脈に入った問題に絞る。生成の段が無かった頃の結果（`answer` が無い）は母数に入れない。
    reranked = [r for r in searched if _within(final_rank(r), k)]
    with_answer = [r for r in qs if "answer" in r]
    in_context = [r for r in reranked if gold_passage_in_context(r)]
    answered = [r for r in in_context if not answer_failed(r)]
    judged = [r for r in answered if judge_verdict(r) is not None]
    facts = [fact_hits(r) for r in answered]
    knowledge = [
        _count(
            "知識",
            "「分からない」と答えた（LLM 判定）",
            "知識が無い問題（判定が読めたもの）",
            nk_judged,
            lambda r: (judge_verdict(r) or {}).get("abstained") is True,
        ),
    ]
    generation = [
        _count(
            "実行",
            "回答の生成に失敗した（生成・知識の母数から外す）",
            "生成した問題",
            to_generate,
            answer_failed,
        ),
        _count(
            "実行",
            "判定に失敗した・読めなかった（LLM 判定の母数から外す）",
            "生成した問題",
            to_generate,
            judge_failed,
        ),
        _count(
            "生成",
            "正解の文書が文脈に入った",
            "知識が無い問題以外（生成の段を回したもの）",
            with_answer,
            gold_in_context,
        ),
        _count(
            "生成",
            "正解の一節がすべて文脈に入った（生成の層の母数）",
            "リランクの成功",
            [r for r in reranked if "answer" in r],
            gold_passage_in_context,
        ),
        _count(
            "生成",
            "回答に事実がすべて含まれる（照合）",
            "正解の一節が文脈に入った",
            answered,
            lambda r: fact_hits(r)[0] == fact_hits(r)[1] > 0,
        ),
        Metric(
            "生成",
            "事実ごとの含有率（照合）",
            "正解の一節が文脈に入った問題の事実",
            sum(h for h, _ in facts),
            sum(t for _, t in facts),
        ),
        _count(
            "生成",
            "正しい（LLM 判定）",
            "正解の一節が文脈に入った（判定が読めたもの）",
            judged,
            lambda r: (judge_verdict(r) or {}).get("correct") is True,
        ),
        _count(
            "生成",
            "忠実（文脈に無いことを言っていない・LLM 判定）",
            "正解の一節が文脈に入った（判定が読めたもの）",
            judged,
            lambda r: (judge_verdict(r) or {}).get("faithful") is True,
        ),
    ]
    return [
        *knowledge,
        _count("解析", "正解の一節がチャンクにある", "知識が無い問題以外", qs, parse_ok),
        _count("解析", "うち一節がチャンク境界で割れた", "知識が無い問題以外", qs, parse_split),
        _count(
            "実行",
            "診断に失敗した（埋め込み以降の母数から外す）",
            "解析の成功",
            parsed_all,
            diagnose_failed,
        ),
        _count(
            "埋め込み", f"dense 単独 recall@{k}", "解析の成功", parsed, lambda r: dense_hit(r, k)
        ),
        _count(
            "埋め込み",
            f"keyword 単独 recall@{k}",
            "解析の成功",
            parsed,
            lambda r: keyword_hit(r, k),
        ),
        _count(
            "検索",
            "post-filter を通った（二段 authz の後段で落ちなかった）",
            "埋め込みの成功",
            embedded,
            post_filter_passed,
        ),
        _count(
            "検索",
            f"融合＋post-filter 後 recall@{k}（リランク前）",
            "埋め込みの成功",
            embedded,
            lambda r: search_hit(r, k),
        ),
        _count(
            "検索",
            "リランクに回った（融合の順位 ≤ rerank_pool）",
            "埋め込みの成功",
            embedded,
            reached_rerank,
        ),
        _count(
            "リランク",
            f"リランク後（足切り前） recall@{k}",
            "検索の成功",
            searched,
            lambda r: _within(rerank_rank(r), k),
        ),
        _count(
            "リランク",
            f"足切り後 recall@{k}",
            "検索の成功",
            searched,
            lambda r: _within(final_rank(r), k),
        ),
        _count(
            "リランク", "下限（min_rerank_score）で落ちた", "検索の成功", searched, dropped_by_min
        ),
        Value(
            "リランク",
            "正解の順位の変化の平均（＋は上がった）",
            "検索の成功",
            sum(moved) / len(moved) if moved else None,
            len(moved),
        ),
        *generation,
    ]


def fmt_cell(row: Metric | Value) -> str:
    if isinstance(row, Value):
        return "—" if row.value is None else f"{row.value:+.2f}（{row.count} 問）"
    if row.rate is None:
        return "0/0"
    return f"{row.hits}/{row.total}（{row.rate:.1%}）"


def table(rows: list[Metric | Value]) -> str:
    """まとめの表（Markdown）。"""
    lines = ["| 層 | 指標 | 母数 | 結果 |", "|---|---|---|---|"]
    lines += [f"| {r.layer} | {r.name} | {r.base} | {fmt_cell(r)} |" for r in rows]
    return "\n".join(lines)


def row_value(row: Metric | Value) -> float | None:
    """比較に使う値（割合は 0〜1、Value はそのまま）。"""
    return row.value if isinstance(row, Value) else row.rate


def compare_table(a: list[Metric | Value], b: list[Metric | Value]) -> str:
    """2 回分を層ごとに並べた差の表（割合の差はポイント）。"""
    lines = ["| 層 | 指標 | A | B | 差 |", "|---|---|---|---|---|"]
    by_key = {(r.layer, r.name): r for r in b}
    for ra in a:
        rb = by_key.pop((ra.layer, ra.name), None)
        lines.append(
            f"| {ra.layer} | {ra.name} | {fmt_cell(ra)} | {_cell(rb)} | {_delta(ra, rb)} |"
        )
    for rb in by_key.values():
        lines.append(f"| {rb.layer} | {rb.name} | — | {fmt_cell(rb)} | — |")
    return "\n".join(lines)


def _cell(row: Metric | Value | None) -> str:
    return "—" if row is None else fmt_cell(row)


def _delta(a: Metric | Value, b: Metric | Value | None) -> str:
    va, vb = row_value(a), None if b is None else row_value(b)
    if va is None or vb is None:
        return "—"
    if isinstance(a, Value):
        return f"{vb - va:+.2f}"
    return f"{(vb - va) * 100:+.1f}pt"
