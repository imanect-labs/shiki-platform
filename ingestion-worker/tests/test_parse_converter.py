"""変換器の準備（モデルの取得を含みうる）が、ほかの解析とほかの要求を巻き込まないこと。"""

import asyncio
import base64
import threading
from pathlib import Path

import httpx
import pytest

from ingestion_worker import parse
from ingestion_worker.main import create_app
from ingestion_worker.settings import get_settings

FIXTURES = Path(__file__).parent / "fixtures"
DOCX = "application/vnd.openxmlformats-officedocument.wordprocessingml.document"
PDF = b"%PDF-1.4\n"


def _body(data: bytes, content_type: str, file_name: str) -> dict:
    return {
        "tenant_id": "t",
        "file_name": file_name,
        "content_type": content_type,
        "content_base64": base64.b64encode(data).decode(),
    }


@pytest.fixture
def client(monkeypatch):
    monkeypatch.delenv("MODELS_DIR", raising=False)
    get_settings.cache_clear()
    monkeypatch.setattr(parse, "_holder", parse._ConverterHolder())
    yield httpx.AsyncClient(transport=httpx.ASGITransport(create_app()), base_url="http://worker")
    get_settings.cache_clear()


@pytest.fixture
def no_hub(monkeypatch, tmp_path):
    """外につながらない環境（モデルも置いていない）。"""

    def refuse(**_):
        raise ConnectionError("Hub に届かない")

    monkeypatch.setattr("huggingface_hub.constants.HF_HOME", str(tmp_path))
    monkeypatch.setattr("huggingface_hub.snapshot_download", refuse)


@pytest.mark.parametrize(
    ("name", "content_type"), [("sample.md", "text/markdown"), ("sample.docx", DOCX)]
)
async def test_documents_other_than_pdf_need_no_models(client, no_hub, name, content_type):
    res = await client.post(
        "/parse", json=_body((FIXTURES / name).read_bytes(), content_type, name)
    )
    assert res.status_code == 200, res.text
    assert res.json()["blocks"]


async def test_unavailable_models_are_retryable_and_release_the_slot(client, no_hub):
    for _ in range(get_settings().max_concurrent_parses + 1):
        res = await client.post("/parse", json=_body(PDF, "application/pdf", "a.pdf"))
        assert res.status_code == 503
        assert res.json()["detail"]["error"] == "parser_unavailable"
    assert parse.get_parse_slots().active == 0


async def test_health_answers_while_models_are_being_fetched(client, monkeypatch):
    fetching, finish = threading.Event(), threading.Event()

    def slow_fetch():
        fetching.set()
        assert finish.wait(30)
        raise ConnectionError("取得をやめた")

    monkeypatch.setattr(parse, "docling_artifacts", slow_fetch)
    pdf = asyncio.create_task(client.post("/parse", json=_body(PDF, "application/pdf", "a.pdf")))
    try:
        assert await asyncio.to_thread(fetching.wait, 30)
        res = await asyncio.wait_for(client.get("/healthz"), 5)
        assert res.status_code == 200
        # PDF の準備を待たずに、ほかの形式も解析できる。
        markdown = _body(b"# title\n\nbody\n", "text/markdown", "a.md")
        res = await asyncio.wait_for(client.post("/parse", json=markdown), 20)
        assert res.status_code == 200, res.text
        assert not pdf.done()
    finally:
        finish.set()
    assert (await pdf).status_code == 503


@pytest.mark.parametrize(
    ("content_type", "file_name", "data", "expected"),
    [
        ("application/pdf", "a", b"", True),
        (DOCX, "a.docx", PDF, True),
        ("text/html", "A.PDF", b"", True),
        (DOCX, "a.docx", b"PK", False),
    ],
)
def test_pdf_is_recognised_like_docling_does(content_type, file_name, data, expected):
    assert parse._is_pdf(content_type, file_name, data) is expected
