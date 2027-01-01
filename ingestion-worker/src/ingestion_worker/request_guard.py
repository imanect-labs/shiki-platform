"""本文を読む前の関門（画像の役割）: 認証と、受信する大きさの上限。

FastAPI は、JSON の本文を全部メモリに読んでから依存（トークンの検証）や項目ごとの上限を調べる。
それだけだと、トークンを持たない相手も大きな本文でメモリを使わせられるので、ASGI の段階で
先に断る。上限は届いたバイトを数えて効かせる（Content-Length の無い分割送信も同じ）。画像は 1 件の
本文が大きいので、同時に受け取る件数も限る。
"""

from __future__ import annotations

import asyncio

from fastapi import HTTPException
from starlette._utils import get_route_path
from starlette.datastructures import Headers
from starlette.responses import JSONResponse
from starlette.types import ASGIApp, Message, Receive, Scope, Send

from .security import require_worker_token
from .settings import get_settings

# 画像の本体を除いた JSON（tenant_id・source_url・問いの文）の上限。
_JSON_BYTES = 64 * 1024
_IMAGE_PATH = "/embed/image"
# 画像の要求を同時に抱える件数（処理中の 1 件と、次に受け取る 1 件）。溢れた分は本文を読まずに断る。
_MAX_IMAGE_REQUESTS = 2


def _body_limit(path: str) -> int:
    if path == _IMAGE_PATH:
        # base64 は 4/3 に膨らむ。
        return get_settings().max_image_bytes // 3 * 4 + 4 + _JSON_BYTES
    return _JSON_BYTES


def _too_large(limit: int) -> HTTPException:
    detail = {"error": "request_too_large", "detail": f"本文が上限 {limit} bytes を超えています"}
    return HTTPException(status_code=413, detail=detail)


class RequestGuard:
    def __init__(self, app: ASGIApp) -> None:
        self.app = app
        self._images = 0

    async def __call__(self, scope: Scope, receive: Receive, send: Send) -> None:
        # ルーターと同じく、配備先の接頭辞（root_path）を除いたパスで決める。
        path = get_route_path(scope) if scope["type"] == "http" else ""
        if scope["type"] != "http" or path == "/healthz":
            await self.app(scope, receive, send)
            return
        headers = Headers(scope=scope)
        limit = _body_limit(path)
        try:
            require_worker_token(headers.get("authorization"))
            declared = headers.get("content-length", "")
            if declared.isdecimal() and int(declared) > limit:
                raise _too_large(limit)
            if path == _IMAGE_PATH and self._images >= _MAX_IMAGE_REQUESTS:
                detail = {"error": "image_embedder_busy", "detail": "画像の要求が混み合っています"}
                raise HTTPException(503, detail, {"Retry-After": "5"})
        except HTTPException as exc:
            response = JSONResponse({"detail": exc.detail}, exc.status_code, exc.headers)
            await response(scope, receive, send)
            return

        received = 0
        reading = True
        timeout = get_settings().image_step_timeout_seconds

        async def counted() -> Message:
            nonlocal received, reading
            try:
                # 送るのを止めた相手に、枠を占められ続けない（読み終えた後の切断待ちは別）。
                async with asyncio.timeout(timeout if reading else None):
                    message = await receive()
            except TimeoutError as exc:
                detail = {"error": "request_timeout", "detail": "本文が時間内に届きません"}
                raise HTTPException(status_code=408, detail=detail) from exc
            reading = message.get("more_body", False)
            received += len(message.get("body", b""))
            if received > limit:
                # 本文を読んでいる FastAPI の中から上がり、そのまま 413 の応答になる。
                raise _too_large(limit)
            return message

        if path != _IMAGE_PATH:
            await self.app(scope, counted, send)
            return
        self._images += 1
        try:
            await self.app(scope, counted, send)
        finally:
            self._images -= 1
