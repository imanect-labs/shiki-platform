"""環境変数からの設定（pydantic-settings）。"""

from functools import lru_cache
from typing import Literal

from pydantic import field_validator
from pydantic_settings import BaseSettings


class Settings(BaseSettings):
    """worker の設定。compose では environment で注入する。"""

    # 埋め込みモデル（日本語特化・CPU 可の小型モデルが既定）。
    # ここを変えたら Rust 側 SHIKI__RAG__EMBEDDING_MODEL_VERSION も揃えること
    # （不一致はインジェスト時に version 突合ガードで拒否される）。
    embed_model: str = "cl-nagoya/ruri-v3-30m"
    # 日本語 cross-encoder reranker（CPU 可）。
    # ここを変えたら Rust 側の関連度の閾値 SHIKI__RAG__RELEVANCE_HIGH / _LOW を実クエリで
    # 測り直し、SHIKI__RAG__RELEVANCE_MODEL も揃えること（スコアのスケールはモデルごとに違う・
    # 食い違いはサーバのログに警告が出る・#424）。
    rerank_model: str = "hotchpotch/japanese-reranker-cross-encoder-xsmall-v1"
    # /parse がダウンロードする blob の上限（bytes）。Rust 側の max_parse_bytes と対にする。
    max_download_bytes: int = 50 * 1024 * 1024
    # 埋め込みのバッチサイズ（CPU 前提の控えめな既定）。
    embed_batch_size: int = 16
    # /edit が受け付ける文書バイトの上限（デコード後）。Rust 側 office と対にする。
    max_edit_bytes: int = 20 * 1024 * 1024
    # 同時に走らせる Docling 解析の上限。Docling は同期でキャンセルできないため、
    # 呼び出し側が諦めても解析スレッドは走り続ける。上限を超える要求は待たせずに
    # 503 で返し、取り残しがスレッドプールと CPU を食い潰さないようにする（#405）。
    max_concurrent_parses: int = 2
    # 起動時にモデルを読み込んで空打ちしておく（バックグラウンド）。しないと、起動後や
    # 久しぶりの最初の検索が reranker の読み込み（torch の import を含めて十数秒）を待つ。
    warmup_models: bool = True
    # shiki-server と共有するトークン（`Authorization: Bearer`・#812）。/healthz 以外の
    # 全エンドポイントで要求する。server 側 SHIKI__RAG__WORKER_AUTH_TOKEN と同じ値にする。
    # 空は後方互換で無認証のまま受け付ける（起動時に警告する）。
    worker_auth_token: str = ""
    # /parse の source_url で取りに行ってよいホスト（カンマ区切り。`host` か `host:port`）。
    # presigned URL の発行元（server の SHIKI__STORAGE__S3__INTERNAL_ENDPOINT 等）だけを書く。
    # 空なら URL 経路を全て拒否する（fail-closed・#812）。content_base64 経路は影響しない。
    source_url_allowed_hosts: str = ""

    # このプロセスの役割。既定の document は、文書の解析・埋め込み・reranker だけを出し、画像の口を
    # 登録しない（画像のモデルを読み込む経路が無い）。image は画像の口だけを出し、文書のモデルを
    # 読み込まない。1 つのプロセスで両方を出す設定は無い: 画像の推論は重く、同じプロセスや同じ
    # 優先度で動かすと、文書の問い 1 件の埋め込みが十数 ms から約 0.5 秒に延びる。
    worker_role: Literal["document", "image"] = "document"
    # 画像と文を同じ空間に埋め込むモデルと、その版（配布元のコミット）。黙って重みが変わらない
    # ように固定する。
    image_embed_model: str = "google/embeddinggemma-2"
    image_embed_revision: str = "f9972ac22e696a105c482202646979e33e4b5a1e"
    # ベクタの次元（短くしても使えるよう学習されている 128 / 256 / 512 / 768）。
    image_embed_dimension: int = 768
    # 画像 1 枚に使うトークン数（70 / 140 / 280）。増やすと細部が残るが、ほぼ比例して遅くなる。
    image_embed_tokens: int = 70
    # float16 は選べない（このモデルは float16 だと値があふれる）。
    image_embed_dtype: Literal["float32", "bfloat16"] = "float32"
    # 画像の推論に使うスレッド数。
    image_embed_threads: int = 2
    # 画像 1 枚の上限: ファイルの大きさ・1 辺・展開後の画素数。超えたものは 422 で断る。
    max_image_bytes: int = 20 * 1024 * 1024
    max_image_side: int = 20_000
    max_image_pixels: int = 64_000_000
    # 画像を展開する子プロセスの上限: CPU 時間（秒）とメモリ（bytes）。超えたら 422 で断る。
    image_decode_cpu_seconds: int = 10
    image_decode_memory_bytes: int = 1536 * 1024 * 1024
    # 画像の取得と展開の、それぞれの経過時間の上限（秒）。低い優先度で待たされただけのことも
    # あるので、超えたら画像のせいにせず 503（再試行できる）で返す。
    image_step_timeout_seconds: float = 60.0

    @field_validator("image_embed_dimension")
    @classmethod
    def _known_dimension(cls, value: int) -> int:
        if value not in (128, 256, 512, 768):
            raise ValueError("IMAGE_EMBED_DIMENSION は 128・256・512・768 のどれかにしてください")
        return value

    @field_validator("image_embed_tokens")
    @classmethod
    def _known_tokens(cls, value: int) -> int:
        if value not in (70, 140, 280):
            raise ValueError("IMAGE_EMBED_TOKENS は 70・140・280 のどれかにしてください")
        return value

    @property
    def image_embed_version(self) -> str:
        """応答に載せる版の名前。モデルとその版・次元・トークン数のどれが変わっても別の名前になる。"""
        model = self.image_embed_model
        if self.image_embed_revision:
            model += f"@{self.image_embed_revision[:8]}"
        return f"{model}:{self.image_embed_dimension}d:{self.image_embed_tokens}t"


@lru_cache
def get_settings() -> Settings:
    return Settings()
