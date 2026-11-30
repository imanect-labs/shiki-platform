"""RAG の層別評価の集計（結果の JSONL → 層ごとの数値）。I/O を持たない純関数だけを置く。

結果の 1 問の記録（`crates/rag/examples/rag_eval` が書く）:

    {"type": "question", "id": ..., "kind": ..., "no_knowledge": false,
     "parse": {"ingest_status": "succeeded", "chunk_count": 12,
               "passages": [{"passage_index": 0, "match": "found" | "split" | "missing"}]},
     "diagnose": {"dense": <SearchDiagnosis>, "keyword": ..., "hybrid": ...}}

`<SearchDiagnosis>` は `SearchService::diagnose` の結果そのまま（失敗時は `{"error": ...}`）。
順位はすべてチャンク単位の 1 始まりで、正解の文書の最良チャンクの位置。

**各層は前の層が成功した問題だけで数える**（前の層で落ちた問題を後ろの層の失敗に数えない）:

| 層 | 母数 | 成功 |
|---|---|---|
| 解析 | 知識が無い問題以外 | 正解の一節がすべて、いずれかのチャンクにそのまま入っている |
| 埋め込み | 解析の成功（診断に失敗した問題を除く） | dense 単独・keyword 単独の候補で k 位以内 |
| 検索 | 埋め込みの成功（dense 単独か keyword 単独のどちらかで k 位以内） | post-filter（二段 authz の後段）を通った／融合＋post-filter 後（リランク前）で k 位以内 |
| リランク | 検索の成功 | リランク後（足切り前）・足切り後で k 位以内。下限で落ちた割合・順位の変化 |

診断（`SearchService::diagnose`）がエラーを返した問題は、検索の品質ではなく実行の失敗なので、
埋め込み以降の母数から外し、「実行」の行に件数を出す（未ヒットとして数えない）。

融合の順位は製品の検索と同じく post-filter を通った候補の中での順位で、post-filter 前の融合の
順位は診断に無い。そのため post-filter は「通ったか」を別の行で数え、融合はその後の順位で数える。

知識が無い問題と生成の層は部分 3（llm-gateway 経由の採点）で数える。
"""

from __future__ import annotations

from collections.abc import Callable, Iterable
from dataclasses import dataclass

LAYERS = ("解析", "実行", "埋め込み", "検索", "リランク")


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


def _count(
    layer: str, name: str, base: str, records: list[dict], ok: Callable[[dict], bool]
) -> Metric:
    return Metric(layer, name, base, sum(1 for r in records if ok(r)), len(records))


def answerable(records: Iterable[dict]) -> list[dict]:
    return [r for r in records if r.get("type") == "question" and r.get("no_knowledge") is not True]


def summarize(records: Iterable[dict], k: int) -> list[Metric | Value]:
    """層ごとの数値。各層は前の層が成功した問題だけを母数にする。"""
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
    return [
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
