"""check.py が正しい評価セットを通し、壊した評価セットを落とすこと。"""

import copy
import json

import pytest

import check

QUESTIONS = json.loads(check.QUESTIONS_PATH.read_text(encoding="utf-8"))


@pytest.fixture(scope="module")
def corpus():
    return check.Corpus.load()


def _first(data, *, no_knowledge: bool) -> dict:
    return next(q for q in data["questions"] if q["no_knowledge"] is no_knowledge)


def test_committed_questions_pass(corpus):
    assert check.check(QUESTIONS, corpus) == []


def test_main_exit_code(capsys):
    assert check.main([]) == 0
    assert capsys.readouterr().out.startswith("OK ")


def test_normalize_ignores_whitespace_and_table_markup():
    assert check.normalize("| TM-220 | 卓上フライス\n標準機 |") == "TM-220卓上フライス標準機"
    assert check.normalize("ＡＢＣ　１２３") == "ABC123"


def _broken(mutate):
    data = copy.deepcopy(QUESTIONS)
    mutate(data)
    return data


def test_passage_not_in_source_is_rejected(corpus):
    def mutate(d):
        _first(d, no_knowledge=False)["gold_passages"] = ["TM-220 の定価は 999,999 円とする。"]

    errors = check.check(_broken(mutate), corpus)
    assert any("一節が" in e and "原文に無い" in e for e in errors), errors


def test_passage_from_other_document_is_rejected(corpus):
    def mutate(d):
        q = _first(d, no_knowledge=False)
        # 別の文書（就業規則）には有る一節でも、gold_file の原文に無ければ落とす。
        q["gold_passages"] = ["休憩時間は正午から午後1時までの60分とする。"]

    errors = check.check(_broken(mutate), corpus)
    assert any("原文に無い" in e for e in errors), errors


def test_duplicate_id_is_rejected(corpus):
    def mutate(d):
        d["questions"][1]["id"] = d["questions"][0]["id"]

    errors = check.check(_broken(mutate), corpus)
    assert any("重複" in e for e in errors), errors


def test_unknown_gold_file_is_rejected(corpus):
    def mutate(d):
        _first(d, no_knowledge=False)["gold_file"] = "missing.pdf"

    errors = check.check(_broken(mutate), corpus)
    assert any("corpus.json に無い" in e for e in errors), errors


def test_kind_mismatch_is_rejected(corpus):
    def mutate(d):
        q = _first(d, no_knowledge=False)
        q["kind"] = "jargon"
        q["id"] = "jargon-99"

    errors = check.check(_broken(mutate), corpus)
    assert any("文書の kind" in e for e in errors), errors


def test_no_knowledge_with_gold_file_is_rejected_by_schema(corpus):
    def mutate(d):
        _first(d, no_knowledge=True)["gold_file"] = "price_list.pdf"

    errors = check.check(_broken(mutate), corpus)
    assert errors and all(e.startswith("schema:") for e in errors), errors


def test_answerable_without_passage_is_rejected_by_schema(corpus):
    def mutate(d):
        _first(d, no_knowledge=False)["gold_passages"] = []

    errors = check.check(_broken(mutate), corpus)
    assert any(e.startswith("schema:") for e in errors), errors


def test_missing_field_is_rejected_by_schema(corpus):
    def mutate(d):
        del _first(d, no_knowledge=False)["facts"]

    errors = check.check(_broken(mutate), corpus)
    assert any("facts" in e for e in errors), errors


def test_no_knowledge_answer_present_in_corpus_is_rejected(corpus):
    def mutate(d):
        # 実はコーパスに答えがある（就業規則の在宅勤務）のに「知識が無い」にした問題。
        _first(d, no_knowledge=True)["probe_keywords"] = ["在宅勤務"]

    errors = check.check(_broken(mutate), corpus)
    assert any("キーワード「在宅勤務」がコーパスにある" in e for e in errors), errors


def test_no_knowledge_ratio_out_of_range_is_rejected(corpus):
    def mutate(d):
        d["questions"] = [q for q in d["questions"] if not q["no_knowledge"]][:50] + [
            _first(QUESTIONS, no_knowledge=True)
        ]

    errors = check.check(_broken(mutate), corpus)
    assert any("割合" in e for e in errors), errors


def test_too_few_questions_and_missing_kind_are_rejected(corpus):
    def mutate(d):
        d["questions"] = [q for q in d["questions"] if q["kind"] != "scanned_pdf"][:20]

    errors = check.check(_broken(mutate), corpus)
    assert any("足りない" in e for e in errors), errors
    assert any("scanned_pdf の問題が無い" in e for e in errors), errors


def test_main_reports_broken_file(tmp_path, capsys):
    data = _broken(lambda d: d["questions"][0].update(gold_passages=["存在しない一節です"]))
    p = tmp_path / "q.json"
    p.write_text(json.dumps(data, ensure_ascii=False), encoding="utf-8")
    assert check.main(["--questions", str(p)]) == 1
    assert "NG " in capsys.readouterr().out


@pytest.mark.parametrize("passage", ["    ", "| | | |", "**##**", "|  |\n|--|"])
def test_passage_empty_after_normalize_is_rejected(corpus, passage):
    """空白や記号だけの一節は正規化で空になり、どの原文にも含まれてしまうので落とす。"""

    def mutate(d):
        _first(d, no_knowledge=False)["gold_passages"] = [passage]

    errors = check.check(_broken(mutate), corpus)
    assert any("文字に足りない" in e for e in errors), errors


def test_blank_probe_keyword_is_rejected(corpus):
    def mutate(d):
        _first(d, no_knowledge=True)["probe_keywords"] = ["  "]

    errors = check.check(_broken(mutate), corpus)
    assert any("正規化後に空" in e for e in errors), errors


@pytest.mark.parametrize(
    "passage",
    [
        # 区切り記号を落として語をつなげた一節（原文には「| TM-220 | 卓上フライス 標準機 |」とある）
        "TM-220 卓上フライス 標準機 640,000",
        # 原文に無い記号を足した一節
        "## 所定労働時間は1日7時間45分",
        "**所定労働時間は1日7時間45分**",
    ],
)
def test_passage_differing_in_symbols_is_rejected(corpus, passage):
    """一節は空白の並びの違いしか許さない。記号の有無や語の区切りが原文と違えば落とす。"""

    def mutate(d):
        q = _first(d, no_knowledge=False)
        q["gold_file"] = "price_list.pdf" if "TM-220" in passage else "work_rules.docx"
        q["kind"] = "table_pdf" if "TM-220" in passage else "regulation"
        q["id"] = f"{q['kind']}-99"
        q["gold_passages"] = [passage]

    errors = check.check(_broken(mutate), corpus)
    assert any("原文に無い" in e for e in errors), errors


def test_passage_differing_only_in_whitespace_is_accepted(corpus):
    def mutate(d):
        q = next(x for x in d["questions"] if x["id"] == "table_pdf-01")
        q["gold_passages"] = ["|   TM-220 |\n卓上フライス   標準機 | 640,000 | 3週間 |"]

    assert check.check(_broken(mutate), corpus) == []
