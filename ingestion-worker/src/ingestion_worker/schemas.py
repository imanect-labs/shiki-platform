"""HTTP DTO。

不変条件（docs/design.md §4.3）: **全リクエストに tenant_id が必須**。worker は
ステートレスだが、経路全体で tenant を第一級フィールドとして通し、ログ・監査・
将来の per-tenant 制限の根拠にする（free-form payload に落とさない）。
"""

from enum import StrEnum
from typing import Literal

from pydantic import BaseModel, Field, field_validator, model_validator


class BlockType(StrEnum):
    """パース結果の構造化ブロック種別。"""

    HEADING = "heading"
    PARAGRAPH = "paragraph"
    TABLE = "table"
    CAPTION = "caption"
    LIST_ITEM = "list_item"


class Prov(BaseModel):
    """ブロックの原本上の位置（PDF など、ページ座標を持つ形式のみ）。

    Docling の ProvenanceItem をそのまま写す。bbox は PDF ポイント座標で (l, t, r, b)。
    原点は `origin`（Docling の既定は左下）。ブロックがページをまたぐと複数になる。
    """

    page: int
    bbox: tuple[float, float, float, float]
    origin: Literal["bottom_left", "top_left"] = "bottom_left"
    # 正規化ブロック本文内の Unicode code point 範囲（UTF-16 ではない）。
    charspan: tuple[int, int] | None = None


class ParsedBlock(BaseModel):
    """文書の読み順に並んだ構造化ブロック。表は Markdown 化したテキストを持つ。

    配列の並び（0 起点）がそのまま版の中のブロック番号（ordinal）になる。引用は
    この番号とブロック内オフセットで位置を指すので、並びを変えないこと（#508）。
    """

    type: BlockType
    # heading のみ: 見出しレベル（1 が最上位）。
    level: int | None = None
    text: str
    page: int | None = None
    # PDF など座標を持つ形式のみ。引用箇所を原本の上で枠として描く。
    prov: list[Prov] = Field(default_factory=list)
    # list_item のみ: 見た目の番号・記号（「1.」「•」など、取れる範囲で）。
    list_marker: str | None = None


class SourceRequest(BaseModel):
    """元のファイルを受け取る要求。入力は URL か**インラインバイト列のどちらか一方**。

    `source_url` は worker が自分で取りに行く（httpx・解決後 IP の検証は無い）。したがって
    **StorageService が発行した内部向け・短 TTL の presigned GET URL に限る**。worker 側でも
    `SOURCE_URL_ALLOWED_HOSTS` に無いホストは取りに行かない（security.py・#812）。
    外部 URL 由来の文書（web_fetch の PDF 等）は、呼び出し側がガード済み経路で取得した
    バイト列を `content_base64` で渡すこと。ここに任意 URL を渡せると worker が
    confused deputy になり、呼び出し側の宛先制限を丸ごと迂回できる（#405・PIT-48）。
    """

    tenant_id: str = Field(min_length=1)
    source_url: str | None = Field(default=None, min_length=1)
    content_base64: str | None = Field(default=None, min_length=1)

    @model_validator(mode="after")
    def _exactly_one_source(self) -> "SourceRequest":
        if (self.source_url is None) == (self.content_base64 is None):
            raise ValueError("source_url と content_base64 はどちらか一方だけ指定してください")
        return self


class ParseRequest(SourceRequest):
    """パース要求。"""

    content_type: str = Field(min_length=1)
    file_name: str = Field(min_length=1)


class ParserKind(StrEnum):
    """どの経路で解析したか。"""

    DOCLING = "docling"
    PLAIN_TEXT = "plain_text"
    SLIDE = "slide"


class ParseFallback(StrEnum):
    """本来の解析が全うできず、代わりの結果を返したか。"""

    NONE = "none"
    # 構造解析をあきらめ、平文として扱った（現状の経路では出さない。将来の代替経路用）。
    PLAIN_TEXT = "plain_text"
    # Docling が一部のページ・要素の変換に失敗し、残りだけを返した。
    PARTIAL_SUCCESS = "partial_success"


class ParseQuality(BaseModel):
    """解析の出来を表す数値とラベル（構造が壊れたことに気づくための信号・#44）。

    **文書の本文は一切入れない**（数とラベルだけ）。保存・メトリクス・画面にそのまま出すため、
    ここに文字列の本文が混ざると権限の外へ漏れる。
    """

    parser: ParserKind
    fallback: ParseFallback = ParseFallback.NONE
    # ページの概念が無い形式（docx・md・平文など）は 0。slide はスライド数。
    page_count: int = 0
    # 本文（または表のセル）が 1 つでも取れたページの数。
    pages_with_text: int = 0
    # OCR したセルを含むページの割合（0〜1）。ページが無ければ 0。
    ocr_page_ratio: float = 0.0
    # OCR の平均信頼度（0〜1）。OCR したページが無い・取れないときは null。
    ocr_confidence: float | None = None
    table_count: int = 0
    table_cell_count: int = 0
    # セルが取れなかった（セル 0 件・全セルが空）表の数。セル照合・表構造の失敗の兆候。
    tables_without_cells: int = 0
    heading_count: int = 0
    # 見出しレベル（1 が最上位）ごとの件数。JSON のキーは文字列（"1"・"2"…）になる。
    heading_levels: dict[int, int] = Field(default_factory=dict)
    # 本文の文字に占める U+FFFD と制御文字（改行・タブ等を除く）の割合（0〜1）。
    replacement_char_ratio: float = 0.0


class ParseResponse(BaseModel):
    blocks: list[ParsedBlock]
    # OCR を実行したか（スキャン PDF の可視化・デバッグ用）。後方互換のため残す。
    used_ocr: bool = False
    # 解析の出来（本文を含まない数値だけ）。必須（省略・null を許さない）。
    quality: ParseQuality


class EmbedInputType(StrEnum):
    """Ruri v3 の非対称プレフィックス（クエリ/文書）を worker 側で付与するための区別。"""

    QUERY = "query"
    DOCUMENT = "document"


class EmbedRequest(BaseModel):
    tenant_id: str = Field(min_length=1)
    input_type: EmbedInputType
    texts: list[str] = Field(min_length=1, max_length=256)


class EmbedResponse(BaseModel):
    vectors: list[list[float]]
    # 実際にロードしているモデル ID。Rust 側が設定値と突合する（PIT-8 ガード）。
    model_version: str
    dimension: int


class EmbedImageRequest(SourceRequest):
    """画像 1 枚の埋め込みの要求（WORKER_ROLE=image のときだけ受け付ける）。

    1 要求 1 枚に限る（壊れた 1 枚が他の画像を巻き込まず、どれが悪いかも紛れない）。
    形式は中身の先頭のバイトで決めるので、content_type やファイル名は受け取らない。
    """

    # 0 バイトの画像を、書式の誤りではなく `empty_image` として返すため、空文字列も受ける。
    content_base64: str | None = None


class EmbedImageQueryRequest(BaseModel):
    """画像を探す問いの文 1 件の埋め込みの要求。"""

    tenant_id: str = Field(min_length=1)
    # 推論に使うのは先頭の 512 トークンまで（model_registry.py）。
    query: str = Field(min_length=1, max_length=1000)

    @field_validator("query", mode="before")
    @classmethod
    def _replace_broken_characters(cls, value: object) -> object:
        """文字として成り立たない符号（途中で切れた絵文字など）を `?` に置き換える。

        そのままだと検証に落ち、しかも元の値を載せたエラーの応答を作れずに 500 になる。
        """
        return value.encode("utf-8", "replace").decode() if isinstance(value, str) else value


class EmbedImageResponse(BaseModel):
    """画像・問いの共通の応答。両方のベクタは同じ空間にあり、長さは 1。"""

    vector: list[float]
    # モデル・次元・画像のトークン数を含む版の名前
    # （例: `google/embeddinggemma-2@f9972ac2:768d:70t`）。どれが変わってもベクタは
    # 比べられなくなるので、呼び出し側はこの名前で突合する。
    model_version: str
    dimension: int


class RerankPassage(BaseModel):
    id: str
    text: str


class RerankRequest(BaseModel):
    tenant_id: str = Field(min_length=1)
    query: str = Field(min_length=1)
    passages: list[RerankPassage] = Field(min_length=1, max_length=256)


class RerankScore(BaseModel):
    id: str
    score: float


class RerankResponse(BaseModel):
    scores: list[RerankScore]
    model_version: str


class ParseErrorResponse(BaseModel):
    """パース失敗の構造化エラー（握りつぶさず 422 で返し、Rust 側で記録する）。"""

    error: str
    detail: str
