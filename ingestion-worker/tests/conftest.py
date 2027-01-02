"""共通フィクスチャ: モデルレジストリをフェイクへ差し替えた TestClient。"""

import hashlib

import pytest
from fastapi.testclient import TestClient

from ingestion_worker import model_registry
from ingestion_worker.main import create_app
from ingestion_worker.model_registry import ModelRegistry
from ingestion_worker.settings import get_settings


class FakeEmbedding:
    """決定的フェイク（文字 n-gram ハッシュ）。モデル DL なしで API 経路を検証する。"""

    DIM = 8

    def encode(self, texts: list[str]) -> list[list[float]]:
        vectors = []
        for text in texts:
            digest = hashlib.sha256(text.encode()).digest()
            vec = [b / 255.0 for b in digest[: self.DIM]]
            norm = sum(v * v for v in vec) ** 0.5 or 1.0
            vectors.append([v / norm for v in vec])
        return vectors


class FakeReranker:
    def predict(self, pairs: list[tuple[str, str]]) -> list[float]:
        # クエリとパッセージの共通文字数を雑なスコアにする（決定的）。
        return [float(len(set(q) & set(p))) for q, p in pairs]


class FakeImageEmbedding:
    """渡された画像・文を覚えるだけのフェイク。"""

    def __init__(self) -> None:
        self.images: list = []
        self.texts: list[str] = []

    def encode_image(self, image) -> list[float]:
        self.images.append(image)
        return [1.0, 0.0]

    def encode_text(self, text: str) -> list[float]:
        self.texts.append(text)
        return [0.0, 1.0]


class FakeRegistry(ModelRegistry):
    def __init__(self) -> None:
        super().__init__()
        self._image_embedding = FakeImageEmbedding()
        self._embedding = FakeEmbedding()
        self._reranker = FakeReranker()


# 本番と同じく共有トークン・許可ホストを設定した状態で全テストを走らせる（#812）。
# 既存テストの source_url は `http://minio:9000/...`。
TEST_WORKER_TOKEN = "test-worker-token"
TEST_ALLOWED_HOSTS = "minio:9000"


@pytest.fixture
def worker_env(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setenv("WORKER_AUTH_TOKEN", TEST_WORKER_TOKEN)
    monkeypatch.setenv("SOURCE_URL_ALLOWED_HOSTS", TEST_ALLOWED_HOSTS)
    get_settings.cache_clear()
    yield
    get_settings.cache_clear()


@pytest.fixture
def client(worker_env: None) -> TestClient:
    original = model_registry.get_registry()
    model_registry.set_registry_for_tests(FakeRegistry())
    try:
        yield TestClient(create_app(), headers={"Authorization": f"Bearer {TEST_WORKER_TOKEN}"})
    finally:
        model_registry.set_registry_for_tests(original)
