"""モデルの遅延ロード・シングルトン。

初回リクエスト（またはバックグラウンドの warmup）で HF Hub からダウンロードし
（`HF_HOME` の volume にキャッシュ）、以降はプロセス内で使い回す。テストは
`set_registry_for_tests` で全体をフェイクに差し替えられる。
"""

from __future__ import annotations

import logging
import math
import threading
import time
from typing import TYPE_CHECKING, Any, Protocol

from .settings import Settings, get_settings

if TYPE_CHECKING:
    from PIL.Image import Image

logger = logging.getLogger(__name__)


class EmbeddingModel(Protocol):
    def encode(self, texts: list[str]) -> list[list[float]]: ...


class RerankModel(Protocol):
    def predict(self, pairs: list[tuple[str, str]]) -> list[float]: ...


class ImageEmbeddingModel(Protocol):
    """画像と文を同じ空間のベクタ（長さ 1）に変える。"""

    def encode_image(self, image: Image) -> list[float]: ...

    def encode_text(self, text: str) -> list[float]: ...


class _SentenceTransformerEmbedding:
    def __init__(self, model_id: str) -> None:
        # import は遅延させる（テストでフェイク注入時に torch を要求しない）。
        from sentence_transformers import SentenceTransformer

        self._model = SentenceTransformer(model_id, device="cpu")

    def encode(self, texts: list[str]) -> list[list[float]]:
        # cosine 類似で使うため正規化して返す（Qdrant 側 distance=Cosine と対）。
        vectors = self._model.encode(
            texts,
            batch_size=get_settings().embed_batch_size,
            normalize_embeddings=True,
            convert_to_numpy=True,
        )
        return vectors.tolist()


class _CrossEncoderReranker:
    def __init__(self, model_id: str) -> None:
        from sentence_transformers import CrossEncoder

        self._model = CrossEncoder(model_id, device="cpu", max_length=512)

    def predict(self, pairs: list[tuple[str, str]]) -> list[float]:
        # 順位付けに使うため活性化関数は問わない（単調変換は順序を変えない）。
        return [float(s) for s in self._model.predict(pairs)]


class _MultimodalEmbedding:
    """EmbeddingGemma 2。画像と文を同じ空間に埋め込む（音声の部分は読み込まない）。"""

    def __init__(self, settings: Settings) -> None:
        import torch
        from sentence_transformers import SentenceTransformer

        torch.set_num_threads(settings.image_embed_threads)
        self._dimension = settings.image_embed_dimension
        # 前処理（トークナイザ・画像の縮小）は同時に使えないので 1 つずつ行う。推論は並べてよい
        # （画像の推論は 1 枚で 1 秒前後かかる。問いをその後ろに並べると、画像の検索がその分待つ）。
        self._lock = threading.Lock()
        self._model = SentenceTransformer(
            settings.image_embed_model,
            revision=settings.image_embed_revision or None,
            device="cpu",
            model_kwargs={"dtype": getattr(torch, settings.image_embed_dtype)},
            config_kwargs={"audio_config": None},
            processor_kwargs={"max_soft_tokens": settings.image_embed_tokens},
        )
        # 長い問いは先頭だけを使う（字数の上限だけでは、文字の種類によって 1 字が 4 トークンになり、
        # 時間とメモリを食う）。画像は 280 トークンでも収まる。
        self._model.max_seq_length = 512

    def encode_image(self, image: Image) -> list[float]:
        return self._encode(image)

    def encode_text(self, text: str) -> list[float]:
        return self._encode(text)

    def _encode(self, item: Any) -> list[float]:
        import torch

        with torch.inference_mode():
            with self._lock:
                features = self._model.preprocess([item])
            vector = self._model(features)["sentence_embedding"][0]
        return unit_vector(vector.float().tolist(), self._dimension)


def unit_vector(vector: list[float], dimension: int) -> list[float]:
    """先頭の `dimension` 個を取り、長さを 1 にそろえ直す。

    モデルは全次元で長さ 1 のベクタを返すので、縮めると 1 より短くなる（256 次元で約 0.7）。
    そのまま返すと、長さが画像ごとに違うベクタが混ざる。
    """
    if len(vector) < dimension:
        raise ValueError(f"モデルの次元 {len(vector)} が設定の {dimension} より小さい")
    head = vector[:dimension]
    norm = math.sqrt(sum(v * v for v in head))
    if not math.isfinite(norm) or norm == 0.0:
        raise ValueError("埋め込みが数値になっていません")
    return [v / norm for v in head]


class ModelRegistry:
    """スレッドセーフな遅延ロード。ロード状態は /healthz で可視化する。

    モデルは**作ってから 1 回空打ちしたうえで**公開する（最初の推論だけ遅い分を、公開前に払う）。
    ロックはモデルごとに分ける（埋め込みのダウンロード中に reranker を待たせない）。
    読み込み中に来た推論は、そのモデルのロックで読み込みと空打ちの終わりを待つ。
    """

    def __init__(self) -> None:
        self._embed_lock = threading.Lock()
        self._rerank_lock = threading.Lock()
        self._image_lock = threading.Lock()
        self._embedding: EmbeddingModel | None = None
        self._reranker: RerankModel | None = None
        self._image_embedding: ImageEmbeddingModel | None = None

    @property
    def embedding_loaded(self) -> bool:
        return self._embedding is not None

    @property
    def reranker_loaded(self) -> bool:
        return self._reranker is not None

    @property
    def image_embedding_loaded(self) -> bool:
        return self._image_embedding is not None

    def embedding(self) -> EmbeddingModel:
        if self._embedding is None:
            with self._embed_lock:
                if self._embedding is None:
                    model = _SentenceTransformerEmbedding(get_settings().embed_model)
                    model.encode(["warmup"])
                    self._embedding = model
        return self._embedding

    def reranker(self) -> RerankModel:
        if self._reranker is None:
            with self._rerank_lock:
                if self._reranker is None:
                    model = _CrossEncoderReranker(get_settings().rerank_model)
                    model.predict([("warmup", "warmup")])
                    self._reranker = model
        return self._reranker

    def image_embedding(self) -> ImageEmbeddingModel:
        if self._image_embedding is None:
            with self._image_lock:
                if self._image_embedding is None:
                    from PIL import Image

                    model = _MultimodalEmbedding(get_settings())
                    model.encode_text("warmup")
                    model.encode_image(Image.new("RGB", (64, 64), "white"))
                    self._image_embedding = model
        return self._image_embedding

    def warmup(self) -> None:
        """この役割で使うモデルを並行して読み込む（起動時にバックグラウンドで呼ぶ・`warmup_models`）。

        失敗しても落とさない（その場合は従来どおり最初のリクエストで読み込む）。
        """
        if get_settings().worker_role == "image":
            targets = [("image_embed", self.image_embedding)]
        else:
            targets = [("embed", self.embedding), ("rerank", self.reranker)]
        threads = [
            threading.Thread(target=self._warm, args=target, daemon=True) for target in targets
        ]
        for t in threads:
            t.start()
        for t in threads:
            t.join()

    @staticmethod
    def _warm(name: str, load: object) -> None:
        started = time.monotonic()
        try:
            load()  # type: ignore[operator]
        except Exception:  # noqa: BLE001 — warmup の失敗で worker を落とさない
            logger.warning("warmup %s failed", name, exc_info=True)
            return
        logger.info("warmup %s done in %.1fs", name, time.monotonic() - started)


_registry = ModelRegistry()


def get_registry() -> ModelRegistry:
    return _registry


def set_registry_for_tests(registry: ModelRegistry) -> None:
    """テスト専用: レジストリ全体を差し替える。"""
    global _registry  # noqa: PLW0603
    _registry = registry
