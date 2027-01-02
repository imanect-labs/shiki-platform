"""Markdown の解析の上限（深さ・時間）のテスト。入力は上限の定数から組み立てる。"""

import base64
import sys
import tarfile
import threading
from collections.abc import Callable
from concurrent.futures import ThreadPoolExecutor
from io import BytesIO
from pathlib import Path
from types import SimpleNamespace
from typing import Any

import pytest
from docling.datamodel.base_models import ConversionStatus, InputFormat
from fastapi.testclient import TestClient
from pydantic import ValidationError

from ingestion_worker import markdown_limits
from ingestion_worker import parse as parse_mod
from ingestion_worker.markdown_limits import (
    BASE_TIMEOUT_SECS,
    MAX_MARKDOWN_NESTING,
    TIMEOUT_SECS_PER_MIB,
    CheckUnavailableError,
    MarkdownCheck,
    NestingTooDeepError,
    build_nesting_check,
    check_markdown,
    normalize_like_docling,
    timeout_for,
)
from ingestion_worker.settings import Settings, get_settings

BODY = "本文"
TIMEOUT_SECS = 30


def ensure_nesting_within_limit(text: str) -> None:
    build_nesting_check()(text)


def _nested(markers: list[str], depth: int) -> str:
    """`markers` を順に繰り返して `depth` 段に重ねた 1 行の Markdown。"""
    return "".join(markers[i % len(markers)] for i in range(depth)) + BODY + "\n"


MARKERS = pytest.mark.parametrize(
    "markers", [["> "], ["- "], ["1. "], ["> ", "- "], ["- ", "1. ", "> "]]
)


@MARKERS
def test_nesting_at_limit_is_accepted(markers: list[str]) -> None:
    ensure_nesting_within_limit("> \n\n" + _nested(markers, MAX_MARKDOWN_NESTING - 1))
    if markers != ["- "]:  # 「- 」だけの行は Docling と同じ整形で 1 段になる（下のテスト）。
        ensure_nesting_within_limit(_nested(markers, MAX_MARKDOWN_NESTING))
        with pytest.raises(NestingTooDeepError):
            ensure_nesting_within_limit(_nested(markers, MAX_MARKDOWN_NESTING + 1))


def test_nesting_over_multiple_lines_is_counted() -> None:
    """字下げで 1 行ずつ深くなるリストも、同じ段数で数える。"""

    def outline(depth: int) -> str:
        return "".join("  " * i + f"- {BODY}{i}\n" for i in range(depth))

    ensure_nesting_within_limit(outline(MAX_MARKDOWN_NESTING))
    with pytest.raises(NestingTooDeepError):
        ensure_nesting_within_limit(outline(MAX_MARKDOWN_NESTING + 1))


def test_markers_that_do_not_nest_are_not_counted() -> None:
    """コードブロックの中の記号・区切り線・並んだ項目は、入れ子として数えない。"""
    line = _nested(["> "], MAX_MARKDOWN_NESTING + 1)
    ensure_nesting_within_limit(f"```\n{line}```\n")
    ensure_nesting_within_limit("* " * (MAX_MARKDOWN_NESTING + 1) + "\n")
    ensure_nesting_within_limit(f"- {BODY}\n" * (MAX_MARKDOWN_NESTING + 1))


@pytest.mark.parametrize(
    "text",
    [
        "_" * 10 + BODY,
        "_" * 11 + BODY,
        "- " * 10 + BODY,
        "- " * 11 + BODY,
        "  " + "- " * 12 + BODY + "\n\n- a\n",
    ],
)
def test_normalize_matches_docling(text: str) -> None:
    """Docling の整形と同じ結果になる（Docling を上げて変わったらここで分かる）。"""
    from docling.backend.md_backend import MarkdownDocumentBackend

    backend = MarkdownDocumentBackend.__new__(MarkdownDocumentBackend)
    expected = backend._shorten_leading_dash_sequences(backend._shorten_underscore_sequences(text))
    assert normalize_like_docling(text) == expected


def test_check_reports_result_of_the_child_process() -> None:
    at_limit = _nested(["> "], MAX_MARKDOWN_NESTING).encode()
    over_limit = _nested(["> "], MAX_MARKDOWN_NESTING + 1).encode()
    assert check_markdown(at_limit, TIMEOUT_SECS) is MarkdownCheck.OK
    assert check_markdown(over_limit, TIMEOUT_SECS) is MarkdownCheck.TOO_DEEP
    # UTF-8 でない文書の扱いは Docling に任せる。
    assert check_markdown(BODY.encode("shift_jis"), TIMEOUT_SECS) is MarkdownCheck.OK


@pytest.mark.parametrize("value", ["0", "0.5"])
def test_time_limit_setting_is_whole_seconds(monkeypatch: pytest.MonkeyPatch, value: str) -> None:
    monkeypatch.setenv("MARKDOWN_CHECK_TIMEOUT_SECS", value)
    with pytest.raises(ValidationError):
        Settings()


def test_time_limit_grows_with_size_up_to_the_maximum() -> None:
    assert timeout_for(0, 120) == BASE_TIMEOUT_SECS
    assert timeout_for(1024 * 1024, 120) == BASE_TIMEOUT_SECS + TIMEOUT_SECS_PER_MIB
    assert timeout_for(50 * 1024 * 1024, 120) == 120


@pytest.mark.parametrize("command", ["printf ready; exec sleep 30", "printf ready; kill -XCPU $$"])
def test_check_stops_a_running_child(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path, command: str
) -> None:
    """経過時間と CPU 時間のどちらの上限でも TIMED_OUT になる。"""
    fake = _write_child(tmp_path / "python", command)
    monkeypatch.setattr(markdown_limits.sys, "executable", fake)
    assert check_markdown(BODY.encode(), 1) is MarkdownCheck.TIMED_OUT


def _run_main(
    monkeypatch: pytest.MonkeyPatch, init_error: type[Exception] | None, error: Any
) -> tuple[int, bytes]:
    """子プロセスの本体を、部品の初期化か本文の解析で失敗させて動かす。"""

    def build() -> Callable[[str], None]:
        if init_error is not None:
            raise init_error

        def check(_text: str) -> None:
            if error is not None:
                raise error

        return check

    out = BytesIO()
    monkeypatch.setattr(markdown_limits, "build_nesting_check", build)
    stdin = SimpleNamespace(buffer=BytesIO(BODY.encode()))
    monkeypatch.setattr(markdown_limits.sys, "stdin", stdin)
    monkeypatch.setattr(markdown_limits.sys, "stdout", SimpleNamespace(buffer=out))
    limits: list[Any] = []
    monkeypatch.setattr(markdown_limits.resource, "setrlimit", lambda *args: limits.append(args))
    code = markdown_limits._main(5)
    assert limits == [(markdown_limits.resource.RLIMIT_CPU, (5, 6))]
    return code, out.getvalue()


@pytest.mark.parametrize(
    "error,code", [(None, 0), (NestingTooDeepError, 10), (RecursionError, 12), (ValueError, 12)]
)
def test_child_exit_codes(
    monkeypatch: pytest.MonkeyPatch, error: type[Exception] | None, code: int
) -> None:
    assert _run_main(monkeypatch, None, error) == (code, b"ready")


@pytest.mark.parametrize(
    "init_error,error",
    [(MemoryError, None), (ValueError, None), (None, MemoryError), (None, OSError)],
)
def test_child_does_not_blame_the_document_for_environment_errors(
    monkeypatch: pytest.MonkeyPatch,
    init_error: type[Exception] | None,
    error: type[Exception] | None,
) -> None:
    """初期化の失敗と資源の不足は、決めた終了コードにしない（呼び出し側が 503 にする）。"""
    with pytest.raises((init_error or error,)):
        _run_main(monkeypatch, init_error, error)


def test_document_is_checked_with_the_initialized_parser(monkeypatch: pytest.MonkeyPatch) -> None:
    """初期化は 1 回だけで、文書の確かめの中ではやり直さない。"""
    import marko

    calls: list[None] = []
    setup = marko.Markdown._setup_extensions

    def counted(self: Any) -> None:
        if not self._setup_done:
            calls.append(None)
        setup(self)

    monkeypatch.setattr(marko.Markdown, "_setup_extensions", counted)
    check = build_nesting_check()
    assert len(calls) == 1
    check(BODY)
    with pytest.raises(NestingTooDeepError):
        check(_nested(["> "], MAX_MARKDOWN_NESTING + 1))
    # 上限を超えた文書の後も、段数の数え方は元に戻る。
    check(_nested(["> "], MAX_MARKDOWN_NESTING))
    assert len(calls) == 1


def _docling_format(source: Any) -> Any:
    from docling.datamodel.document import _DocumentConversionInput

    return _DocumentConversionInput(path_or_stream_iterator=[])._guess_format(source)


class _FakeConverter:
    """変換に渡った回数と、渡った時点で Docling が判定する形式を覚える（結果は失敗にする）。"""

    def __init__(self) -> None:
        self.calls = 0
        self.formats: list[Any] = []

    def convert(self, source: Any, raises_on_error: bool) -> Any:
        self.calls += 1
        self.formats.append(_docling_format(source))
        return SimpleNamespace(status=ConversionStatus.FAILURE, errors=["fake"])


@pytest.fixture
def converter(monkeypatch: pytest.MonkeyPatch) -> _FakeConverter:
    fake = _FakeConverter()
    monkeypatch.setattr(
        parse_mod, "get_converter_holder", lambda: SimpleNamespace(get=lambda: fake)
    )
    return fake


def _post(
    client: TestClient,
    text: str,
    content_type: str = "text/markdown",
    file_name: str = "note.md",
) -> Any:
    return client.post(
        "/parse",
        json={
            "tenant_id": "a-corp",
            "content_base64": base64.b64encode(text.encode()).decode(),
            "content_type": content_type,
            "file_name": file_name,
        },
    )


def _assert_plain_text_fallback(resp: Any, text: str) -> None:
    assert resp.status_code == 200, resp.text
    body = resp.json()
    assert "\n\n".join(b["text"] for b in body["blocks"]) == text.strip()
    assert body["quality"]["parser"] == "plain_text"
    assert body["quality"]["fallback"] == "plain_text"


def test_parse_at_limit_goes_to_docling(client: TestClient, converter: _FakeConverter) -> None:
    resp = _post(client, _nested(["> "], MAX_MARKDOWN_NESTING))
    assert converter.calls == 1
    assert resp.json()["detail"]["error"] == "parse_failed"


@pytest.mark.parametrize("markers", [["> "], ["1. "], ["> ", "- "]])
def test_parse_over_limit_falls_back_to_plain_text_and_frees_slots(
    client: TestClient, converter: _FakeConverter, markers: list[str]
) -> None:
    """上限を超えた文書は全文が平文で返り、枠は毎回戻る。"""
    text = f"# 見出し\n\n{_nested(markers, MAX_MARKDOWN_NESTING + 1)}\n後の段落\n"
    for _ in range(get_settings().max_concurrent_parses + 1):
        _assert_plain_text_fallback(_post(client, text), text)
        assert parse_mod.get_parse_slots().active == 0
    assert converter.calls == 0


def test_other_documents_proceed_after_all_slots_were_in_use(
    client: TestClient, converter: _FakeConverter, monkeypatch: pytest.MonkeyPatch
) -> None:
    """全部の枠が同時に使われた後、確かめが終われば、次の文書が変換まで進む。"""
    limit = get_settings().max_concurrent_parses
    all_started = threading.Barrier(limit + 1)
    finish = threading.Event()

    def over_limit(_data: bytes, _max_timeout_secs: float) -> MarkdownCheck:
        all_started.wait(20)
        assert finish.wait(20)
        return MarkdownCheck.TOO_DEEP

    with ThreadPoolExecutor(limit) as pool:
        monkeypatch.setattr(parse_mod, "check_markdown", over_limit)
        try:
            running = [pool.submit(_post, client, BODY) for _ in range(limit)]
            all_started.wait(20)
            assert parse_mod.get_parse_slots().active == limit
            assert _post(client, BODY).status_code == 503
        finally:
            finish.set()
        for future in running:
            _assert_plain_text_fallback(future.result(), BODY)
    assert parse_mod.get_parse_slots().active == 0
    monkeypatch.setattr(parse_mod, "check_markdown", check_markdown)
    _post(client, BODY)
    assert converter.calls == 1


def _mets_archive() -> bytes:
    """Docling が中身を読んで形式を決める書庫（METS の XML を 1 つ持つ tar.gz）。"""
    xml = b'<?xml version="1.0"?><mets xmlns="http://www.loc.gov/METS/"/>'
    buffer = BytesIO()
    with tarfile.open(fileobj=buffer, mode="w:gz") as archive:
        info = tarfile.TarInfo("a.xml")
        info.size = len(xml)
        archive.addfile(info, BytesIO(xml))
    return buffer.getvalue()


def test_format_check_does_not_change_what_docling_reads(
    client: TestClient, converter: _FakeConverter
) -> None:
    """事前の形式の判定をしても、変換に渡した時点で Docling が判定する形式は変わらない。"""
    resp = client.post(
        "/parse",
        json={
            "tenant_id": "a-corp",
            "content_base64": base64.b64encode(_mets_archive()).decode(),
            "content_type": "application/pdf",
            "file_name": "book.tar.gz",
        },
    )
    assert resp.status_code == 422
    assert converter.formats == [InputFormat.METS_GBS]


def test_parse_over_time_limit_falls_back_to_plain_text_and_frees_slots(
    client: TestClient,
    converter: _FakeConverter,
    monkeypatch: pytest.MonkeyPatch,
    tmp_path: Path,
) -> None:
    fake = _write_child(tmp_path / "python", "printf ready; exec sleep 30")
    monkeypatch.setattr(markdown_limits.sys, "executable", fake)
    monkeypatch.setenv("MARKDOWN_CHECK_TIMEOUT_SECS", "1")
    get_settings.cache_clear()
    _assert_plain_text_fallback(_post(client, f"{BODY}\n"), BODY)
    assert converter.calls == 0
    assert parse_mod.get_parse_slots().active == 0


def _write_child(path: Path, command: str) -> str:
    """子プロセスの代わりに動くシェルスクリプトを作る。"""
    path.write_text(f"#!/bin/sh\n{command}\n")
    path.chmod(0o755)
    return str(path)


@pytest.mark.parametrize(
    "command",
    [
        None,  # 起動できない
        "exit 1",  # 起動の直後に失敗する
        "exec sleep 30",  # 初期化が時間内に終わらない
        "kill -XCPU $$",  # 初期化の途中で CPU 時間の上限に当たる
        "kill -KILL $$",  # 外から終わらされる
        # 準備の途中でメモリが足りなくなる
        f"exec '{sys.executable}' -c 'raise MemoryError'",
        f'ulimit -t 1; exec "{sys.executable}" "$@"',  # CPU 時間の上限を設定できない
    ],
)
def test_parse_is_retryable_when_the_check_gives_no_result(
    client: TestClient,
    converter: _FakeConverter,
    monkeypatch: pytest.MonkeyPatch,
    tmp_path: Path,
    command: str | None,
) -> None:
    path = tmp_path / "python"
    executable = str(path) if command is None else _write_child(path, command)
    monkeypatch.setattr(markdown_limits.sys, "executable", executable)
    monkeypatch.setenv("MARKDOWN_CHECK_TIMEOUT_SECS", "1")
    get_settings.cache_clear()
    with pytest.raises(CheckUnavailableError):
        check_markdown(BODY.encode(), 1)
    resp = _post(client, BODY)
    assert resp.status_code == 503
    assert resp.json()["detail"]["error"] == "parser_unavailable"
    assert converter.calls == 0
    assert parse_mod.get_parse_slots().active == 0


@pytest.mark.parametrize("content_type", ["text/csv", "text/html"])
@pytest.mark.parametrize("file_name", ["note.md", "note.txt"])
def test_limit_applies_when_docling_reads_the_file_as_markdown(
    client: TestClient, converter: _FakeConverter, content_type: str, file_name: str
) -> None:
    """上限は、Docling が Markdown として読む文書すべてにかかる。"""
    text = _nested(["> "], MAX_MARKDOWN_NESTING + 1)
    _assert_plain_text_fallback(_post(client, text, content_type, file_name), text)
    assert converter.calls == 0


def test_check_applies_only_to_markdown(
    client: TestClient, converter: _FakeConverter, monkeypatch: pytest.MonkeyPatch
) -> None:
    def forbidden(_data: bytes, _timeout: float) -> MarkdownCheck:
        raise AssertionError("Markdown 以外では呼ばない")

    monkeypatch.setattr(parse_mod, "check_markdown", forbidden)
    _post(client, "<p>a</p>", "text/html", "page.html")
    assert converter.calls == 1
