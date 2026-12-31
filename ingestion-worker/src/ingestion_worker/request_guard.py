"""本文を読む前の関門（画像の役割）: 認証と、受信する大きさの上限。

FastAPI は、JSON の本文を全部メモリに読んでから依存（トークンの検証）や項目ごとの上限を調べる。
それだけだと、トークンを持たない相手も大きな本文でメモリを使わせられるので、ASGI の段階で
先に断る。上限は届いたバイトを数えて効かせる（Content-Length の無い分割送信も同じ）。
"""

from __future__ import annotations

from fastapi import HTTPException
from starlette.datastructures import Headers
from starlette.responses import JSONResponse
from starlette.types import ASGIApp, Message, Receive, Scope, Send

from .security import require_worker_token
from .settings import get_settings

# 画像の本体を除いた JSON（tenant_id・source_url・問いの文）の上限。
_JSON_BYTES = 64 * 1024


def _body_limit(path: str) -> int:
    if path == "/embed/image":
        # base64 は 4/3 に膨らむ。
        return get_settings().max_image_bytes // 3 * 4 + 4 + _JSON_BYTES
    return _JSON_BYTES


def _too_large(limit: int) -> HTTPException:
    detail = {"error": "request_too_large", "detail": f"本文が上限 {limit} bytes を超えています"}
    return HTTPException(status_code=413, detail=detail)


class RequestGuard:
    def __init__(self, app: ASGIApp) -> None:
        self.app = app

    async def __call__(self, scope: Scope, receive: Receive, send: Send) -> None:
        if scope["type"] != "http" or scope["path"] == "/healthz":
            await self.app(scope, receive, send)
            return
        headers = Headers(scope=scope)
        limit = _body_limit(scope["path"])
        try:
            require_worker_token(headers.get("authorization"))
            declared = headers.get("content-length", "")
            if declared.isdecimal() and int(declared) > limit:
                raise _too_large(limit)
        except HTTPException as exc:
            response = JSONResponse({"detail": exc.detail}, exc.status_code, exc.headers)
            await response(scope, receive, send)
            return

        received = 0

        async def counted() -> Message:
            nonlocal received
            message = await receive()
            received += len(message.get("body", b""))
            if received > limit:
                # 本文を読んでいる FastAPI の中から上がり、そのまま 413 の応答になる。
                raise _too_large(limit)
            return message

        await self.app(scope, counted, send)
