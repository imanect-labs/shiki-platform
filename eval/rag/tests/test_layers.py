"""層別の集計（layers.py）と比較（compare.py）のテスト。"""

from __future__ import annotations

import json

import pytest

import compare
import layers
import run

K = 3


def diag(
    *,
    dense: int | None = None,
    keyword: int | None = None,
    fusion: int | None = None,
    pool: int = 8,
    allowed: bool = True,
    rerank: int | None = None,
    final: int | None = None,
) -> dict:
    """SearchDiagnosis の形（使うフィールドだけ）。"""
    return {
        "dense": {"rank": dense},
        "keyword": {"rank": keyword},
        "post_filter_allowed": allowed,
        "fusion": {"rank": fusion, "pool_limit": pool},
        "rerank": {"rank": rerank, "score": None, "min_score": 0.5},
        "final_rank": final,
    }


def q(
    qid: str,
    matches: tuple[str, ...] = ("found",),
    *,
    dense: int | None = 1,
    keyword: int | None = 1,
    hybrid: dict | None = None,
) -> dict:
    return {
        "type": "question",
        "id": qid,
        "no_knowledge": False,
        "parse": {"passages": [{"passage_index": i, "match": m} for i, m in enumerate(matches)]},
        "diagnose": {
            "dense": diag(dense=dense),
            "keyword": diag(keyword=keyword),
            "hybrid": hybrid if hybrid is not None else diag(fusion=1, rerank=1, final=1),
        },
    }


def metric(rows: list, layer: str, prefix: str):
    """層と指標名の先頭で 1 行を選ぶ（完全一致があればそれを優先）。"""
    exact = [r for r in rows if r.layer == layer and r.name == prefix]
    found = exact or [r for r in rows if r.layer == layer and r.name.startswith(prefix)]
    assert len(found) == 1, (layer, prefix, [r.name for r in rows])
    return found[0]


def test_parse_counts_all_answerable_and_requires_every_passage():
    rows = layers.summarize(
        [
            q("a"),
            q("b", ("found", "missing")),
            q("c", ("found", "split")),
            {"type": "question", "id": "nk", "no_knowledge": True},
        ],
        K,
    )
    parse = metric(rows, "解析", "正解の一節がチャンクにある")
    assert (parse.hits, parse.total) == (1, 3)  # 知識が無い問題は数えない
    split = metric(rows, "解析", "うち一節がチャンク境界で割れた")
    assert (split.hits, split.total) == (1, 3)


def test_later_layers_count_only_questions_that_passed_previous_layer():
    # 解析で落ちた問題は、検索で当たっていても埋め込み・検索の母数に入れない。
    records = [
        q("ok", dense=1, keyword=9),
        q("parse_failed", ("missing",), dense=1, keyword=1),
        q("dense_miss", dense=5, keyword=2, hybrid=diag(fusion=7, rerank=1, final=1)),
    ]
    rows = layers.summarize(records, K)
    dense = metric(rows, "埋め込み", "dense")
    keyword = metric(rows, "埋め込み", "keyword")
    search = metric(rows, "検索", "融合")
    assert (dense.hits, dense.total) == (1, 2)
    assert (keyword.hits, keyword.total) == (1, 2)
    assert (search.hits, search.total) == (1, 2)
    # リランクの母数は検索の成功（融合 k 位以内）だけ。dense_miss は融合 7 位なので入らない。
    after = metric(rows, "リランク", f"足切り後 recall@{K}")
    assert (after.hits, after.total) == (1, 1)


def test_rerank_layer_cutoff_and_rank_change():
    records = [
        q("kept", hybrid=diag(fusion=3, rerank=1, final=1)),
        q("cut", hybrid=diag(fusion=2, rerank=2, final=None)),
        q("pushed_out", hybrid=diag(fusion=1, rerank=5, final=5)),
        # 融合では圏外だがリランクに回り、リランクで上がった（検索の成功ではないので母数外）。
        q("rescued", hybrid=diag(fusion=6, rerank=1, final=1)),
    ]
    rows = layers.summarize(records, K)
    before = metric(rows, "リランク", f"リランク後（足切り前） recall@{K}")
    assert (before.hits, before.total) == (2, 3)
    after = metric(rows, "リランク", f"足切り後 recall@{K}")
    assert (after.hits, after.total) == (1, 3)
    dropped = metric(rows, "リランク", "下限")
    assert (dropped.hits, dropped.total) == (1, 3)
    moved = metric(rows, "リランク", "正解の順位の変化")
    assert moved.count == 3
    assert moved.value == pytest.approx(((3 - 1) + (2 - 2) + (1 - 5)) / 3)
    # 融合で k 位より下（rescued）は検索の失敗なので、リランクのどの行の母数にも入らない。
    assert all(r.total == 3 for r in rows if r.layer == "リランク" and hasattr(r, "total"))


def test_post_filter_is_counted_separately_from_fusion():
    records = [
        q("denied", hybrid=diag(fusion=1, allowed=False, rerank=1, final=1)),
        q("passed_low", hybrid=diag(fusion=7, rerank=1, final=1)),
        q("ok"),
    ]
    rows = layers.summarize(records, K)
    passed = metric(rows, "検索", "post-filter を通った")
    assert (passed.hits, passed.total) == (2, 3)
    search = metric(rows, "検索", "融合")
    assert (search.hits, search.total) == (1, 3)
    assert metric(rows, "リランク", f"足切り後 recall@{K}").total == 1


def test_search_counts_only_questions_that_passed_embedding():
    # 埋め込み（dense・keyword のどちらも k 位より下）で落ちた問題は、融合で当たっても検索の母数に入らない。
    records = [
        q("embed_miss", dense=9, keyword=9, hybrid=diag(fusion=1, rerank=1, final=1)),
        q("ok"),
    ]
    rows = layers.summarize(records, K)
    search = metric(rows, "検索", "融合")
    assert (search.hits, search.total) == (1, 1)
    assert metric(rows, "検索", "post-filter を通った").total == 1


def test_run_rejects_out_that_would_be_overwritten_by_summary(monkeypatch, tmp_path):
    monkeypatch.setenv("RAG_EVAL", "1")
    assert run.main(["--out", str(tmp_path / "result.md"), "--skip-build"]) == 2


def test_diagnose_error_is_not_counted_as_search_miss():
    # 診断の失敗（サービス障害など）は「実行」の行に出し、埋め込み以降の母数から外す。
    records = [q("error", hybrid={"error": "upstream unavailable"}), q("ok")]
    rows = layers.summarize(records, K)
    failed = metric(rows, "実行", "診断に失敗した")
    assert (failed.hits, failed.total) == (1, 2)
    for layer, prefix in (("埋め込み", "dense"), ("検索", "融合")):
        row = metric(rows, layer, prefix)
        assert (row.hits, row.total) == (1, 1)


def test_table_and_compare_show_each_layer_and_delta():
    a = layers.summarize([q("x", hybrid=diag(fusion=1, rerank=1, final=None))], K)
    b = layers.summarize([q("x", hybrid=diag(fusion=1, rerank=1, final=1))], K)
    text = layers.table(a)
    for layer in layers.LAYERS:
        assert f"| {layer} |" in text
    diff = layers.compare_table(a, b)
    assert f"| リランク | 足切り後 recall@{K} | 0/1（0.0%） | 1/1（100.0%） | +100.0pt |" in diff
    assert (
        "| リランク | 下限（min_rerank_score）で落ちた | 1/1（100.0%） | 0/1（0.0%） | -100.0pt |"
        in diff
    )


def test_compare_reports_config_difference(tmp_path):
    def write(name: str, min_score: float | None, final: int | None):
        cfg = {"type": "config", "top_k": K, "min_rerank_score": min_score, "tenant": name}
        rec = q("x", hybrid=diag(fusion=1, rerank=1, final=final))
        path = tmp_path / f"{name}.jsonl"
        path.write_text("\n".join(json.dumps(r) for r in (cfg, rec)) + "\n", encoding="utf-8")
        return path

    a, b = write("a", None, 1), write("b", 0.9, None)
    text = compare.compare(run.read_jsonl(a), run.read_jsonl(b))
    assert "| min_rerank_score | None | 0.9 |" in text
    assert "tenant" not in text  # 実行ごとに変わる設定は比べない
    assert "-100.0pt" in text


def test_run_and_cli_do_nothing_without_rag_eval(monkeypatch, capsys):
    monkeypatch.delenv("RAG_EVAL", raising=False)
    assert run.main([]) == 0
    assert "何もしません" in capsys.readouterr().out
