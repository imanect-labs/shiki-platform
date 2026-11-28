"""見本文書の生成が決定的で、狙った形（テキスト層の有無）になっていること。"""

import json

import pytest

import build
import check


@pytest.fixture(scope="module")
def two_builds(tmp_path_factory):
    a = tmp_path_factory.mktemp("a")
    b = tmp_path_factory.mktemp("b")
    return (a, build.build(a)), (b, build.build(b))


def _docs(manifest):
    return {d["name"]: d for d in manifest["documents"]}


def test_every_corpus_document_is_built(two_builds):
    (a, m), _ = two_builds
    names = {d["name"] for d in build.load_corpus()}
    assert set(_docs(m)) == names
    for n in names:
        assert (a / n).stat().st_size > 0


def test_build_is_deterministic(two_builds):
    (a, ma), (b, mb) = two_builds
    da, db = _docs(ma), _docs(mb)
    for name in da:
        # テキスト層は必ず一致する。今の生成方法ではファイルもバイト単位で一致する。
        assert da[name]["text_layer_sha256"] == db[name]["text_layer_sha256"], name
        assert (a / name).read_bytes() == (b / name).read_bytes(), name


def test_scanned_pdf_has_no_text_layer(two_builds):
    (a, m), _ = two_builds
    scanned = [d for d in m["documents"] if d["format"] == "scanned_pdf"]
    assert scanned
    for d in scanned:
        assert build.extract_text_layer(a / d["name"]).strip() == ""
        assert d["text_layer_chars"] == 0
    assert m["scan_font"] is not None


def test_text_documents_carry_their_gold_passages(two_builds):
    """テキスト層のある文書は、生成物から取り出した文字列にも正解の一節が入っている。"""
    (a, m), _ = two_builds
    layers = {
        d["name"]: check.normalize(build.extract_text_layer(a / d["name"]))
        for d in m["documents"]
        if d["format"] != "scanned_pdf"
    }
    data = json.loads(check.QUESTIONS_PATH.read_text(encoding="utf-8"))
    missing = [
        (q["id"], p)
        for q in data["questions"]
        if q["gold_file"] in layers
        for p in q["gold_passages"]
        if check.normalize(p) not in layers[q["gold_file"]]
    ]
    assert missing == []


def test_corpus_covers_required_document_kinds():
    kinds = {d["kind"] for d in build.load_corpus()}
    assert set(check.REQUIRED_DOC_KINDS) <= kinds


def test_parse_markdown_blocks():
    blocks = build.parse_markdown("# 見出し\n\n本文\n\n- 項目\n\n| a | b |\n|---|---|\n| 1 | 2 |\n")
    assert [b.kind for b in blocks] == ["heading", "para", "list", "table"]
    assert blocks[3].rows == [["a", "b"], ["1", "2"]]
