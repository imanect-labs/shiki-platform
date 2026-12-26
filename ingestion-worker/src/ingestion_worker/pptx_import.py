"""pptx → 自前スライドの取り込み（/import/pptx・#2038・docs/design.md §4.8.3）。

/edit と同じく**ステートレス bytes 入力**: base64 の pptx を受け取り、スライド（絶対配置の
HTML・ノート・背景色・非表示）と画像の一覧、取り込めなかったもののレポートを返す。
worker はストレージに触れない（画像の保存・目印の差し替え・`.slide` の作成は Rust 側が
呼び出した人の権限で行う）。

入力は**敵対的**に扱う（人が持ち込んだファイル）:
- 開く前に zip の目録を検査する（項目数・展開後の合計・1 項目の大きさ・圧縮率）。
  宣言サイズより多くは展開されない（zipfile が宣言サイズで読みを打ち切る）ので、
  目録の検査で展開後のメモリの上限が決まる。
- XML は python-pptx の解析器（外部実体を解かない）で読む。
- 枚数・要素数・画像の数と大きさ・文字数に上限を置き、超えた分はレポートに残す。
- 同時に走らせる数を絞り、超えた要求は待たせずに 503 で返す。
"""

from __future__ import annotations

import base64
import binascii
import io
import logging
import threading
import zipfile

from fastapi import APIRouter, HTTPException
from pydantic import BaseModel, Field

from .settings import get_settings

logger = logging.getLogger(__name__)

router = APIRouter()

_PPTX_TYPE = "application/vnd.openxmlformats-officedocument.presentationml.presentation"

# zip の目録の上限（展開後のメモリを決める）。
MAX_ZIP_ENTRIES = 10_000
MAX_ZIP_TOTAL = 300 * 1024 * 1024
MAX_ZIP_ENTRY = 64 * 1024 * 1024
# 圧縮率がこれを超える大きな項目は、zip 爆弾として拒否する（画像は縮まないので普通は 1〜10 倍）。
MAX_ZIP_RATIO = 200
_RATIO_CHECK_FLOOR = 1024 * 1024

_slots = threading.BoundedSemaphore(2)


class ImportRequest(BaseModel):
    tenant_id: str = Field(min_length=1)
    file_name: str = Field(min_length=1, max_length=1000)
    # 取り込む pptx（base64）。上限は settings.max_import_bytes（デコード後）。
    data_base64: str = Field(min_length=1)


class ImportedSlide(BaseModel):
    html: str
    notes: str
    bg: dict
    hidden: bool


class ImportedImage(BaseModel):
    # HTML の `data-shiki-import` の値（`img-N`）。
    key: str
    content_type: str
    ext: str
    data_base64: str


class SkippedItem(BaseModel):
    kind: str
    label: str
    slides: list[int]


class ImportReport(BaseModel):
    slides: int
    images: int
    skipped: list[SkippedItem]


class ImportResponse(BaseModel):
    title: str | None
    slides: list[ImportedSlide]
    images: list[ImportedImage]
    report: ImportReport


def _error(error: str, detail: str) -> HTTPException:
    # /edit と同じ構造化 422（Rust 側 map_worker_error が恒久エラーとして扱う）。
    return HTTPException(status_code=422, detail={"error": error, "detail": detail})


def check_zip(data: bytes) -> None:
    """zip の目録を検査する（開く前・展開せずに）。拒否なら 422。"""
    try:
        with zipfile.ZipFile(io.BytesIO(data)) as zf:
            infos = zf.infolist()
    except (zipfile.BadZipFile, ValueError, OSError) as exc:
        raise _error("invalid_pptx", "pptx（zip）として読めません") from exc
    if len(infos) > MAX_ZIP_ENTRIES:
        raise _error("too_large", f"pptx の中の項目が多すぎます（最大 {MAX_ZIP_ENTRIES}）")
    total = 0
    for info in infos:
        if info.file_size > MAX_ZIP_ENTRY:
            raise _error("too_large", f"pptx の中に大きすぎる項目があります: {info.filename[:200]}")
        if info.file_size > _RATIO_CHECK_FLOOR and info.file_size > MAX_ZIP_RATIO * max(
            info.compress_size, 1
        ):
            raise _error("too_large", "pptx の中に圧縮率が異常な項目があります")
        total += info.file_size
        if total > MAX_ZIP_TOTAL:
            raise _error("too_large", "pptx を展開した大きさが上限を超えています")


@router.post("/import/pptx")
def import_pptx(req: ImportRequest) -> ImportResponse:
    """pptx を自前スライドの形（絶対配置の HTML と画像）に変換する（ステートレス）。"""
    from pptx import Presentation

    from .pptx_import_convert import DeckConverter, OutputTooLargeError

    try:
        data = base64.b64decode(req.data_base64, validate=True)
    except (binascii.Error, ValueError) as exc:
        raise _error("invalid_base64", "data_base64 をデコードできません") from exc
    limit = get_settings().max_import_bytes
    if len(data) > limit:
        raise _error("too_large", f"取り込む pptx が上限を超えています（最大 {limit} バイト）")
    check_zip(data)

    if not _slots.acquire(blocking=False):
        raise HTTPException(
            status_code=503, detail="取り込みが混み合っています。少し待ってからやり直してください"
        )
    try:
        logger.info(
            "import_pptx tenant=%s file=%s bytes=%d", req.tenant_id, req.file_name, len(data)
        )
        try:
            prs = Presentation(io.BytesIO(data))
        except Exception as exc:  # 壊れた・pptx でない文書を恒久エラーに正規化する。
            raise _error("invalid_pptx", f"pptx として開けません: {type(exc).__name__}") from exc
        try:
            converted = DeckConverter(prs).convert()
        except HTTPException:
            raise
        except OutputTooLargeError as exc:
            raise _error(
                "too_large", "変換したスライドが大きすぎます（図形や表が多すぎます）"
            ) from exc
        except Exception as exc:  # 変換の内部エラーも恒久エラーにする（再試行しても同じ）。
            logger.exception("import_pptx の変換に失敗 file=%s", req.file_name)
            raise _error(
                "import_failed", f"スライドに変換できませんでした: {type(exc).__name__}"
            ) from exc
    finally:
        _slots.release()
    if not converted.slides:
        raise _error("empty", "取り込めるスライドがありません")
    return ImportResponse(
        title=converted.title,
        slides=[ImportedSlide(**s) for s in converted.slides],
        images=[ImportedImage(**i) for i in converted.images],
        report=ImportReport(**converted.report()),
    )
