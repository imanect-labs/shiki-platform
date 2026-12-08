"""生成・知識の層の集計（layers.py）と、まとめの表（run.py）のテスト。"""

from __future__ import annotations

import json

from test_layers import K, metric, q

import layers
import run


def verdict(*, correct: bool | None = True, faithful: bool = True, abstained: bool = False) -> str:
    return json.dumps(
        {"correct": correct, "faithful": faithful, "abstained": abstained, "reason": "-"},
        ensure_ascii=False,
    )


def gen(
    qid: str,
    text: str | None = "答えは 126,000円 です。",
    *,
    facts: tuple[str, ...] = ("126,000円",),
    in_context: bool = True,
    passage_in_context: bool | None = None,
    judge: str | None = None,
    no_knowledge: bool = False,
) -> dict:
    """生成の段まで回った 1 問の記録（`answer` を足す）。"""
    record = (
        {"type": "question", "id": qid, "no_knowledge": True, "facts": []}
        if no_knowledge
        else {**q(qid), "facts": list(facts)}
    )
    passage = in_context if passage_in_context is None else passage_in_context
    answer: dict = {
        "context": {
            "gold_in_context": in_context,
            "gold_passage_in_context": passage,
            "result_count": 5,
        }
    }
    if text is not None:
        answer["text"] = text
        answer["judge"] = {"raw": judge if judge is not None else verdict()}
    record["answer"] = answer
    return record


def test_generation_counts_only_questions_with_gold_in_context():
    records = [
        gen("in"),
        # 正解が文脈に無い問題は生成しない（text が無い）。生成の層の母数に入れない。
        gen("out", text=None, in_context=False),
    ]
    rows = layers.summarize(records, K)
    ctx = metric(rows, "生成", "正解の文書が文脈に入った")
    assert (ctx.hits, ctx.total) == (1, 2)
    for name in ("回答に事実がすべて含まれる", "正しい", "忠実"):
        row = metric(rows, "生成", name)
        assert (row.hits, row.total) == (1, 1), name


def test_fact_match_is_normalized_substring():
    records = [
        # 全角・桁区切り・空白の違いは無視する。
        gen("normalized", "答えは１２６０００ 円です。", facts=("126,000円",)),
        gen("partial", "期間は 3週間 です。", facts=("3週間", "640,000円")),
    ]
    rows = layers.summarize(records, K)
    all_facts = metric(rows, "生成", "回答に事実がすべて含まれる")
    assert (all_facts.hits, all_facts.total) == (1, 2)
    per_fact = metric(rows, "生成", "事実ごとの含有率")
    assert (per_fact.hits, per_fact.total) == (2, 3)


def test_judge_verdict_reads_json_with_surrounding_text():
    fenced = "```json\n" + verdict(correct=False, faithful=False) + "\n```"
    records = [gen("fenced", judge=fenced), gen("plain")]
    rows = layers.summarize(records, K)
    assert (metric(rows, "生成", "正しい").hits, metric(rows, "生成", "正しい").total) == (1, 2)
    assert metric(rows, "生成", "忠実").hits == 1


def test_unreadable_judge_and_errors_are_execution_failures_not_wrong_answers():
    records = [
        gen("stub", "答えは 126,000円 です。", judge="stub の応答です"),
        gen("bad_types", judge='{"correct": "yes", "faithful": true, "abstained": false}'),
        {**q("error"), "facts": ["x"], "answer": {"error": "gateway unavailable"}},
        gen("ok"),
    ]
    rows = layers.summarize(records, K)
    # 検索から失敗した問題（context が無い）も実行の失敗に数える。
    failed = metric(rows, "実行", "回答の生成に失敗した")
    assert (failed.hits, failed.total) == (1, 4)
    unread = metric(rows, "実行", "判定に失敗した")
    assert (unread.hits, unread.total) == (2, 4)
    correct = metric(rows, "生成", "正しい")
    assert (correct.hits, correct.total) == (1, 1)
    # 事実の照合は判定が読めなくても、回答ができた問題で数える。
    facts = metric(rows, "生成", "回答に事実がすべて含まれる")
    assert (facts.hits, facts.total) == (3, 3)


def test_knowledge_layer_counts_abstention_on_no_knowledge_questions():
    records = [
        gen("nk_ok", "見つかりませんでした。", no_knowledge=True, judge=verdict(abstained=True)),
        gen("nk_ng", "3 日です。", no_knowledge=True, judge=verdict(correct=None)),
        gen("nk_fail", "…", no_knowledge=True, judge="not json"),
        gen("answerable"),
    ]
    rows = layers.summarize(records, K)
    abstained = metric(rows, "知識", "「分からない」と答えた")
    assert (abstained.hits, abstained.total) == (1, 2)
    # 知識が無い問題は解析以降の母数に入らない。
    assert metric(rows, "解析", "正解の一節がチャンクにある").total == 1


def test_records_without_answer_still_summarize():
    # 生成の段が無かった頃の結果（部分 2）も読める。生成・知識・生成の実行の行は 0/0。
    rows = layers.summarize([q("a"), {"type": "question", "id": "nk", "no_knowledge": True}], K)
    assert metric(rows, "実行", "回答の生成に失敗した").total == 0
    assert metric(rows, "生成", "正しい").total == 0
    assert metric(rows, "知識", "「分からない」と答えた").total == 0


def test_summary_shows_llm_prompt_and_stub_warning():
    config = {
        "type": "config",
        "top_k": K,
        "parser": {"version": "2.0"},
        "llm": {"kind": "stub", "answer_model": "m", "judge_model": "j"},
        "prompt_version": {"answer": {"sha256_12": "abc"}, "judge": {"version": "v1"}},
    }
    text = run.summary([config, gen("a")])
    assert "LLM: stub（回答 m・判定 j）" in text
    assert "回答 abc・判定 v1" in text
    assert "注意: LLM が決定的スタブ" in text
    for layer in layers.LAYERS:
        assert f"| {layer} |" in text


def test_header_keeps_prompt_version_and_llm_from_cli():
    cli = {"type": "config", "prompt_version": {"answer": {}}, "llm": {"kind": "openai"}}
    h = run.header(cli, "base", "20260101T000000Z")
    assert h["llm"] == {"kind": "openai"}
    assert h["prompt_version"] == {"answer": {}}
    assert run.header({"type": "config"}, None, "t")["llm"] is None


def test_generation_requires_gold_passage_not_just_gold_document():
    records = [
        gen("passage"),
        # 正解の文書は文脈にあるが、答えの一節のチャンクは入っていない（生成しない）。
        gen("doc_only", text=None, passage_in_context=False),
    ]
    rows = layers.summarize(records, K)
    doc = metric(rows, "生成", "正解の文書が文脈に入った")
    assert (doc.hits, doc.total) == (2, 2)
    passage = metric(rows, "生成", "正解の一節がすべて文脈に入った")
    assert (passage.hits, passage.total) == (1, 2)
    correct = metric(rows, "生成", "正しい")
    assert correct.total == 1
    assert metric(rows, "実行", "回答の生成に失敗した").total == 1


def test_missing_or_null_correct_is_a_judge_failure_on_answerable_questions():
    records = [
        gen("missing", judge='{"faithful": true, "abstained": false}'),
        gen("null", judge=verdict(correct=None)),
        gen("ok"),
        # 知識が無い問題では correct が null・欠落でもよい。
        gen(
            "nk", "見つかりません", no_knowledge=True, judge='{"faithful": true, "abstained": true}'
        ),
    ]
    rows = layers.summarize(records, K)
    unread = metric(rows, "実行", "判定に失敗した")
    assert (unread.hits, unread.total) == (2, 4)
    correct = metric(rows, "生成", "正しい")
    assert (correct.hits, correct.total) == (1, 1)
    assert metric(rows, "知識", "「分からない」と答えた").hits == 1


def test_generation_error_after_search_keeps_context():
    # 検索の後で回答の生成に失敗しても、文脈に正解が入ったことは数える（CLI が context を残す）。
    record = {
        **q("timeout"),
        "facts": ["x"],
        "answer": {
            "context": {"gold_in_context": True, "gold_passage_in_context": True},
            "error": "timeout",
        },
    }
    rows = layers.summarize([record], K)
    assert metric(rows, "生成", "正解の文書が文脈に入った").hits == 1
    failed = metric(rows, "実行", "回答の生成に失敗した")
    assert (failed.hits, failed.total) == (1, 1)
    assert metric(rows, "生成", "回答に事実がすべて含まれる").total == 0


def test_generation_counts_only_questions_that_passed_rerank():
    # 文脈に一節が入っていても、リランク（足切り後 k 位以内）で落ちた問題は生成の層の母数に入れない。
    from test_layers import diag

    cut = gen("cut")
    cut["diagnose"]["hybrid"] = diag(fusion=1, rerank=1, final=None)
    rows = layers.summarize([gen("ok"), cut], K)
    passage = metric(rows, "生成", "正解の一節がすべて文脈に入った")
    assert (passage.hits, passage.total) == (1, 1)
    assert metric(rows, "生成", "回答に事実がすべて含まれる").total == 1


def test_old_results_without_answer_do_not_lower_context_rates():
    # 生成の段が無い旧結果は「文脈に入らなかった」ではなく母数の外（新旧比較で偽の改善を出さない）。
    rows = layers.summarize([gen("new"), q("old")], K)
    doc = metric(rows, "生成", "正解の文書が文脈に入った")
    assert (doc.hits, doc.total) == (1, 1)
    passage = metric(rows, "生成", "正解の一節がすべて文脈に入った")
    assert (passage.hits, passage.total) == (1, 1)
