"""見本文書の生成が決定的で、狙った形（テキスト層の有無）になっていること。"""

import json
from pathlib import Path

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


def test_scan_font_covers_source_text():
    font = build.find_scan_font()
    text = (build.SRC_DIR / "inspection_report.txt").read_text(encoding="utf-8")
    assert build.missing_glyphs(text, font) == []


def test_font_without_japanese_glyphs_is_rejected():
    """日本語の字形が無いフォントでは、文字が欠けたスキャン PDF を作らずに止まる。"""
    latin = next(
        (
            p
            for p in (
                "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
                "/usr/share/fonts/truetype/liberation/LiberationSans-Regular.ttf",
                "/usr/share/fonts/truetype/freefont/FreeSans.ttf",
            )
            if Path(p).is_file()
        ),
        None,
    )
    if latin is None:
        pytest.skip("日本語を含まない比較用フォントが無い")
    assert "点" in build.missing_glyphs("点検日 2026", Path(latin))
    with pytest.raises(SystemExit, match="字形の無い文字"):
        build.render_scan_pages("点検日: 2026年4月17日", Path(latin))


@pytest.mark.parametrize(
    "name", ["../evil.pdf", "/tmp/evil.pdf", "sub/evil.pdf", "..", ".", "", "a\\b.pdf"]
)
def test_unsafe_document_name_is_rejected(tmp_path, name):
    """corpus.json の name・src は出力先・原文の置き場の直下のファイル名だけを許す。"""
    with pytest.raises(SystemExit, match="ファイル名にしてください"):
        build.safe_child(tmp_path, name, "name")


def test_build_rejects_name_outside_out_dir(tmp_path, monkeypatch):
    victim = tmp_path / "victim.txt"
    victim.write_text("keep", encoding="utf-8")
    out = tmp_path / "out"
    docs = [{"name": "../victim.txt", "src": "controller_manual.md", "format": "markdown"}]
    monkeypatch.setattr(build, "load_corpus", lambda: docs)
    with pytest.raises(SystemExit):
        build.build(out)
    assert victim.read_text(encoding="utf-8") == "keep"


def test_safe_child_accepts_plain_file_name(tmp_path):
    assert build.safe_child(tmp_path, "price_list.pdf", "name") == tmp_path / "price_list.pdf"
