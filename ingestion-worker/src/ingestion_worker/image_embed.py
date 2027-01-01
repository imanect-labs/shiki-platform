"""POST /embed/image・/embed/image-query — 画像と、画像を探す問いの埋め込み。

`WORKER_ROLE=image` のプロセスだけが出す。画像も問いも同じ空間のベクタ（長さ 1）になるので、
呼び出し側は内積で近さを比べられる。問いの前に付ける決まり文句はモデル固有の知識なので、
ここに閉じる（呼び出し側は問いの文をそのまま渡す）。

失敗は 2 種類に分けて返す。
- 422: その画像が処理できない（種類違い・壊れている・大きすぎる）。送り直しても直らない
- 503: いまは処理できない（混んでいる・時間切れ・モデルが読めない）。後で送り直せる

ほかに、本文を読む前の関門（request_guard.py）が 401・413・408 を返す（408 は後で送り直せる）。
"""

from __future__ import annotations

import asyncio
import logging
from collections.abc import Callable, Coroutine
from typing import Any

from fastapi import APIRouter, HTTPException

from .image_decode import (
    DecodeLimits,
    ImageDecodeUnavailableError,
    ImageRejectedError,
    decode_image,
)
from .model_registry import ImageEmbeddingModel, get_registry
from .parse import ParseSlots, SourceUnavailableError, load_source
from .schemas import EmbedImageQueryRequest, EmbedImageRequest, EmbedImageResponse
from .settings import Settings, get_settings
from .telemetry import inference_span

router = APIRouter()
logger = logging.getLogger(__name__)

# EmbeddingGemma 2 の検索の問いの決まり文句（モデルの設定の `SearchQuery`）。画像の側には付けない。
_QUERY_PREFIX = "task: search result | query: "

# 画像は 1 枚ずつ受ける（問いの埋め込みは、この枠を使わず画像と並んで走る）。
_MAX_CONCURRENT_IMAGES = 1
_slots = ParseSlots()
# 問いの同時実行。1 件ごとにメモリを使うので、並べすぎるとコンテナの上限を超える。人が待っている
# 要求なので、混んでいても少しは待ち、それでも空かなければ断る。待つ数にも上限を置く。
_MAX_CONCURRENT_QUERIES = 2
_MAX_WAITING_QUERIES = 16
_QUERY_WAIT_SECONDS = 5.0


class QueryGate:
    """問いの枠。スレッドを使わずに待つ（スレッドで待つと、/healthz や認証の分まで塞ぐ）。"""

    def __init__(self) -> None:
        self._slots = asyncio.Semaphore(_MAX_CONCURRENT_QUERIES)
        self._waiting = 0

    async def acquire(self) -> None:
        busy = _unavailable("image_embedder_busy", "問いが混み合っています。後で再試行してください")
        if self._waiting >= _MAX_WAITING_QUERIES:
            raise busy
        self._waiting += 1
        try:
            async with asyncio.timeout(_QUERY_WAIT_SECONDS):
                await self._slots.acquire()
        except TimeoutError as exc:
            raise busy from exc
        finally:
            self._waiting -= 1

    def release(self) -> None:
        self._slots.release()


_query_gate = QueryGate()


async def _hold_until_done[T](work: Coroutine[Any, Any, T], release: Callable[[], None]) -> T:
    """`work` を最後まで進め、本当に終わったときに枠を返す。

    要求が取り消されても、始まった推論のスレッドは止められない。取り消しの時点で枠を返すと、
    動いている推論に次の推論が重なる。
    """
    task = asyncio.ensure_future(work)
    try:
        return await asyncio.shield(task)
    finally:
        if task.done():
            release()
        else:
            task.add_done_callback(lambda _: release())


def _unavailable(error: str, detail: str) -> HTTPException:
    return HTTPException(
        status_code=503, detail={"error": error, "detail": detail}, headers={"Retry-After": "5"}
    )


def _model() -> ImageEmbeddingModel:
    try:
        return get_registry().image_embedding()
    except Exception as exc:  # noqa: BLE001 — 読み込みの失敗は取得元・ファイル・設定とさまざま
        logger.exception("画像の埋め込みのモデルを読み込めない")
        raise _unavailable("image_model_unavailable", "モデルを読み込めません") from exc


def _query_text(query: str) -> str:
    """決まり文句を付け、モデルの制御用の印（`<|image|>` など）をただの文字に崩す。

    印が残ると、画像を渡していないのに画像があるとみなされて推論が失敗する。
    """
    return _QUERY_PREFIX + query.replace("<|", "< |").replace("|>", "| >")


def _response(vector: list[float], settings: Settings) -> EmbedImageResponse:
    return EmbedImageResponse(
        vector=vector, model_version=settings.image_embed_version, dimension=len(vector)
    )


@router.post("/embed/image-query")
async def embed_image_query(req: EmbedImageQueryRequest) -> EmbedImageResponse:
    logger.info("embed image-query tenant=%s", req.tenant_id)
    gate = _query_gate
    await gate.acquire()
    return await _hold_until_done(_embed_query(req, get_settings()), gate.release)


async def _embed_query(req: EmbedImageQueryRequest, settings: Settings) -> EmbedImageResponse:
    attributes = {"worker.model": settings.image_embed_version}
    with inference_span("worker.image_embed.query", attributes) as span:
        vector = await asyncio.to_thread(lambda: _model().encode_text(_query_text(req.query)))
        span.set_attribute("worker.dimension", len(vector))
    return _response(vector, settings)


@router.post("/embed/image")
async def embed_image(req: EmbedImageRequest) -> EmbedImageResponse:
    # 待たせずに断る。待ち行列を作ると、呼び出し側が諦めた分の仕事まで積み上がる。
    if not _slots.try_acquire(_MAX_CONCURRENT_IMAGES):
        raise _unavailable("image_embedder_busy", "別の画像を処理中です。後で再試行してください")
    try:
        return await _hold_until_done(_embed_image(req, get_settings()), _slots.release)
    except ImageRejectedError as exc:
        logger.info("embed image tenant=%s を拒否: %s", req.tenant_id, exc.error)
        detail = {"error": exc.error, "detail": exc.detail}
        raise HTTPException(status_code=422, detail=detail) from exc
    except ImageDecodeUnavailableError as exc:
        raise _unavailable(exc.error, exc.detail) from exc
    except SourceUnavailableError as exc:
        raise _unavailable("source_fetch_failed", exc.detail["detail"]) from exc


async def _embed_image(req: EmbedImageRequest, settings: Settings) -> EmbedImageResponse:
    try:
        async with asyncio.timeout(settings.image_step_timeout_seconds):
            data = await load_source(req, settings.max_image_bytes)
    except TimeoutError as exc:
        raise _unavailable("source_fetch_stalled", "画像の取得が時間内に終わりません") from exc
    logger.info("embed image tenant=%s bytes=%d", req.tenant_id, len(data))
    attributes = {"worker.model": settings.image_embed_version, "worker.bytes": len(data)}
    with inference_span("worker.image_embed.image", attributes) as span:
        limits = DecodeLimits(
            max_side=settings.max_image_side,
            max_pixels=settings.max_image_pixels,
            cpu_seconds=settings.image_decode_cpu_seconds,
            memory_bytes=settings.image_decode_memory_bytes,
            timeout_seconds=settings.image_step_timeout_seconds,
        )
        # 展開の待ちも推論も同期処理なので、スレッドで行いイベントループを止めない。
        image = await asyncio.to_thread(decode_image, data, limits)
        vector = await asyncio.to_thread(lambda: _model().encode_image(image))
        span.set_attribute("worker.dimension", len(vector))
    return _response(vector, settings)
