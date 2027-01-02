"""モデルの一覧と、事前に置いたモデルだけで動かす経路（外へ取りに行かないこと）。"""

import hashlib
import json
import os
import re

import pytest
from fastapi.testclient import TestClient

from ingestion_worker import model_registry, models, parse
from ingestion_worker.main import create_app
from ingestion_worker.models import LockedModel, ModelFile, ModelsMissingError
from ingestion_worker.settings import Settings, get_settings

EMBED = "org/embed"
RERANK = "org/rerank"


def _model(role: str, repo_id: str, body: bytes = b"weights") -> LockedModel:
    sha256 = hashlib.sha256(body).hexdigest()
    files = (ModelFile(path="sub/model.bin", size=len(body), sha256=sha256),)
    return LockedModel(role=role, repo_id=repo_id, revision="a" * 40, license="MIT", files=files)


@pytest.fixture
def lock(monkeypatch):
    """小さな一覧に差し替える（実物のモデルは数百 MB あるため）。"""
    fake = (_model("embedding", EMBED), _model("reranker", RERANK))
    monkeypatch.setattr(models, "locked_models", lambda: fake)
    return fake


def _place(root, repo_id: str, body: bytes = b"weights"):
    path = root / repo_id.replace("/", "--") / "sub" / "model.bin"
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(body)
    return path


def test_lock_pins_every_model_and_covers_the_defaults():
    locked = models.locked_models()
    for m in locked:
        assert re.fullmatch(r"[0-9a-f]{40}", m.revision), m.repo_id
        assert m.license
        assert m.files
        for f in m.files:
            assert f.size > 0
            assert re.fullmatch(r"[0-9a-f]{64}", f.sha256)
    by_role = {m.role: m.repo_id for m in locked}
    assert by_role["embedding"] == Settings.model_fields["embed_model"].default
    assert by_role["reranker"] == Settings.model_fields["rerank_model"].default
    assert {"layout", "table-structure"} <= set(by_role)


def test_docling_uses_the_locked_layout_model():
    # Docling を上げて既定のモデルが変わったら、一覧も合わせる
    # （合わないと外へ取りに行く・配った物が足りない）。
    from docling.datamodel.pipeline_options import PdfPipelineOptions

    layout = next(m for m in models.locked_models() if m.role == "layout")
    assert PdfPipelineOptions().layout_options.model_spec.repo_id == layout.repo_id


def test_docling_table_model_is_the_locked_one(monkeypatch):
    from docling.models.stages.table_structure import table_structure_model as t

    seen = {}
    monkeypatch.setattr(t, "download_hf_model", lambda **kw: seen.update(kw))
    t.TableStructureModel.download_models()
    table = next(m for m in models.locked_models() if m.role == "table-structure")
    # 取得は一覧のコミットで行う（下のテスト）。
    # Docling が求めるモデルかタグが変わったら、一覧も取り直す。
    assert (seen["repo_id"], seen["revision"]) == (table.repo_id, "v2.3.0")


def test_online_docling_models_are_requested_at_the_locked_commit(monkeypatch, tmp_path):
    requested = {}

    def fake_download(*, repo_id, revision, local_dir, allow_patterns):
        requested[repo_id] = revision

    real = {m.repo_id: m.revision for m in models.locked_models() if m.role in models.DOCLING_ROLES}
    monkeypatch.delenv("MODELS_DIR", raising=False)
    get_settings.cache_clear()
    monkeypatch.setattr("huggingface_hub.constants.HF_HOME", str(tmp_path))
    monkeypatch.setattr("huggingface_hub.snapshot_download", fake_download)
    monkeypatch.setattr(models, "problems", lambda root, m, *, full: [] if full else ["まだ無い"])
    root = models.docling_artifacts()
    assert requested == real
    assert len(real) == 2

    # 取得先を、そのまま Docling に渡す。
    from docling.datamodel.base_models import InputFormat

    options = parse._build_pdf_converter().format_to_options[InputFormat.PDF].pipeline_options
    assert str(options.artifacts_path) == str(root)


def test_missing_models_are_all_named(lock, tmp_path):
    with pytest.raises(ModelsMissingError) as e:
        models.require_local_models(tmp_path, EMBED, RERANK)
    assert EMBED in str(e.value)
    assert RERANK in str(e.value)
    _place(tmp_path, EMBED)
    with pytest.raises(ModelsMissingError) as e:
        models.require_local_models(tmp_path, EMBED, RERANK)
    assert EMBED not in str(e.value)
    _place(tmp_path, RERANK, b"short")
    with pytest.raises(ModelsMissingError, match="大きさ"):
        models.require_local_models(tmp_path, EMBED, RERANK)
    _place(tmp_path, RERANK)
    models.require_local_models(tmp_path, EMBED, RERANK)


def _fake_hub(monkeypatch, files: dict[str, bytes], *, interrupt: bool = False):
    class Api:
        def model_info(self, repo_id, revision):
            return type("Info", (), {"sha": revision[-1] * 40})

    def download(*, repo_id, revision, local_dir, allow_patterns=None):
        for name, body in files.items():
            (local_dir / name).parent.mkdir(parents=True, exist_ok=True)
            (local_dir / name).write_bytes(body)
        if interrupt:
            raise ConnectionError("途中で切れた")

    monkeypatch.setattr("huggingface_hub.HfApi", Api)
    monkeypatch.setattr("huggingface_hub.snapshot_download", download)


def test_replaced_model_must_be_complete(lock, tmp_path, monkeypatch):
    _place(tmp_path, EMBED)
    _place(tmp_path, RERANK)

    def check():
        models.require_local_models(tmp_path, "other/embed", RERANK)

    # 置き場が無い・空の置き場だけがある・取得が途中で切れた、のどれも止める。
    with pytest.raises(ModelsMissingError, match="other/embed"):
        check()
    (tmp_path / "other--embed").mkdir()
    with pytest.raises(ModelsMissingError, match="other/embed"):
        check()
    _fake_hub(monkeypatch, {"sub/model.bin": b"w"}, interrupt=True)
    with pytest.raises(ConnectionError):
        models.fetch_replacement(tmp_path, "other/embed", "v1")
    with pytest.raises(ModelsMissingError, match="other/embed"):
        check()
    # 運んだ先の verify でも、途中で止まったものと分かる。
    assert models.main(["verify", "--dir", str(tmp_path)]) == 1

    _fake_hub(monkeypatch, {"sub/model.bin": b"w"})
    command = ["fetch", "--dir", str(tmp_path), "--model", "other/embed@v1"]
    assert models.main(command) == 0
    check()
    assert models.main(["verify", "--dir", str(tmp_path)]) == 0
    # 揃えた後で欠けたら、モデルとファイルの名前を出す。
    (tmp_path / "other--embed" / "sub" / "model.bin").unlink()
    with pytest.raises(ModelsMissingError, match="other/embed: sub/model.bin"):
        check()
    assert models.main(["verify", "--dir", str(tmp_path)]) == 1


def test_refetching_another_revision_leaves_no_old_files(lock, tmp_path, monkeypatch):
    _fake_hub(monkeypatch, {"model-1-of-2.bin": b"a", "model-2-of-2.bin": b"b"})
    models.fetch_replacement(tmp_path, "other/embed", "v1")
    _fake_hub(monkeypatch, {"model.bin": b"c"})
    models.fetch_replacement(tmp_path, "other/embed", "v2")
    names = sorted(p.name for p in (tmp_path / "other--embed").iterdir())
    assert names == ["model.bin", models.MANIFEST]
    assert [p.name for p in tmp_path.iterdir()] == ["other--embed"]


@pytest.mark.parametrize("value", ["other/embed", "embed@v1", "other/embed@", f"{EMBED}@v1"])
def test_replacement_needs_an_unlocked_name_and_a_revision(lock, tmp_path, value):
    _place(tmp_path, EMBED)
    _place(tmp_path, RERANK)
    with pytest.raises(SystemExit):
        models.main(["fetch", "--dir", str(tmp_path), "--model", value])


def test_verify_command_detects_tampering(lock, tmp_path, capsys):
    path = _place(tmp_path, EMBED)
    _place(tmp_path, RERANK)
    assert models.main(["verify", "--dir", str(tmp_path)]) == 0
    path.write_bytes(b"WEIGHTS")  # 大きさは同じで中身だけ違う
    assert models.main(["verify", "--dir", str(tmp_path)]) == 1
    assert "ハッシュ" in capsys.readouterr().err


def test_fetch_downloads_only_what_is_missing(lock, tmp_path, monkeypatch):
    calls = []

    def fake_download(*, repo_id, revision, local_dir, allow_patterns):
        calls.append((repo_id, revision, allow_patterns))
        _place(tmp_path, repo_id)
        (local_dir / ".cache").mkdir()

    monkeypatch.setattr("huggingface_hub.snapshot_download", fake_download)
    _place(tmp_path, EMBED)
    assert models.main(["fetch", "--dir", str(tmp_path)]) == 0
    assert calls == [(RERANK, "a" * 40, ["sub/model.bin"])]
    assert not (tmp_path / "org--rerank" / ".cache").exists()
    assert models.main(["fetch", "--dir", str(tmp_path)]) == 0
    assert len(calls) == 1


def test_list_command_prints_json(lock, capsys):
    assert models.main(["list"]) == 0
    listed = json.loads(capsys.readouterr().out)["models"]
    assert [m["repo_id"] for m in listed] == [EMBED, RERANK]
    assert listed[0]["files"][0]["path"] == "sub/model.bin"


@pytest.fixture
def local_settings(monkeypatch, tmp_path):
    monkeypatch.setenv("MODELS_DIR", str(tmp_path))
    monkeypatch.setenv("EMBED_MODEL", EMBED)
    monkeypatch.setenv("RERANK_MODEL", RERANK)
    monkeypatch.setenv("WARMUP_MODELS", "false")
    for name in ("HF_HUB_OFFLINE", "TRANSFORMERS_OFFLINE"):
        monkeypatch.setenv(name, "0")
    get_settings.cache_clear()
    yield tmp_path
    get_settings.cache_clear()


def test_startup_stops_without_models_and_goes_offline_with_them(lock, local_settings):
    with pytest.raises(ModelsMissingError), TestClient(create_app()):
        pass
    _place(local_settings, EMBED)
    _place(local_settings, RERANK)
    with TestClient(create_app()) as client:
        assert client.get("/healthz").status_code == 200
    assert os.environ["HF_HUB_OFFLINE"] == os.environ["TRANSFORMERS_OFFLINE"] == "1"


def test_model_source_is_local_or_pinned(lock, local_settings, monkeypatch):
    assert model_registry._source(EMBED) == {
        "model_name_or_path": str(local_settings / "org--embed"),
        "local_files_only": True,
    }
    monkeypatch.delenv("MODELS_DIR")
    get_settings.cache_clear()
    assert model_registry._source(EMBED)["revision"] == "a" * 40
    assert model_registry._source("other/model")["revision"] is None


def test_converter_reads_docling_models_from_the_same_place(local_settings):
    from docling.datamodel.base_models import InputFormat

    options = parse._build_pdf_converter().format_to_options[InputFormat.PDF].pipeline_options
    assert str(options.artifacts_path) == str(local_settings)
