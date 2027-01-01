# ingestion-worker

shiki-platform のインジェスト推論サービス（Python / FastAPI）。ステートレスで、
shiki-server の `DocumentParser` / `EmbeddingProvider` / `Reranker` トレイト（HTTP 実装）
から呼ばれる。**全リクエスト DTO に `tenant_id` が必須**（docs/design.md §4.3）。

| エンドポイント | 役割 |
|---|---|
| `POST /parse` | Docling で PDF/docx/pptx/xlsx/md 等を構造化ブロック列へ（表は Markdown 化・スキャン PDF は Tesseract 日本語 OCR） |
| `POST /embed` | Ruri v3 埋め込み（`検索クエリ: `/`検索文書: ` プレフィックスはここで付与） |
| `POST /rerank` | 日本語 cross-encoder の関連度スコア |
| `POST /embed/image` | 画像 1 枚 → ベクタ（`WORKER_ROLE=image` のときだけ） |
| `POST /embed/image-query` | 画像を探す問いの文 → 同じ空間のベクタ（`WORKER_ROLE=image` のときだけ） |
| `GET /healthz` | プロセス生存＋モデルロード状態 |

## 開発

```bash
uv sync                 # 依存インストール（torch は CPU ホイール固定）
uv run ruff check .     # lint
uv run pytest           # 高速テスト（フェイクモデル・CI 常時実行）
uv run pytest -m slow   # Docling 実走（重い・opt-in。PDF は WORKER_MODEL_TESTS=1 も必要）
uv run uvicorn ingestion_worker.main:app --reload  # ローカル起動
```

モデルは**起動時にバックグラウンドで** `HF_HOME`（compose では `hf-cache` volume）へダウンロードし、読み込んで 1 回空打ちする
（`/healthz` は待たせない・`loaded` で状態が分かる）。`/parse` や `/edit` しか使わない構成やネットワークに出られない環境では
`WARMUP_MODELS=false` で止められる（その場合は従来どおり初回リクエスト時に読み込む）。
埋め込みモデルを変えるときは Rust 側 `SHIKI__RAG__EMBEDDING_MODEL_VERSION` も揃えること
（不一致はインジェスト時に version 突合ガードで拒否 → インデックスは shadow 再構築で移行。
docs/design.md §4.3 PIT-8）。

## 画像の埋め込み（`WORKER_ROLE=image`）

画像検索用の口。同じプログラムを、画像専用のプロセスとしてもう 1 つ動かす。既定（`WORKER_ROLE=document`）では画像の口が
無く、画像のモデルも読み込まない。`image` では逆に、`/parse`・`/embed`・`/rerank`・`/edit` が無い。1 つのプロセスで両方は
出せない（画像の推論が、文書の検索の CPU を奪わないようにするため）。

```bash
cd deploy/compose
docker compose --profile image-search up -d image-embedding-worker   # 127.0.0.1:8001
```

compose では `cpu_shares: 2` と `chrt --idle 0`（SCHED_IDLE）で、ほぼ CPU が空いているときだけ進む。compose を使わずに動かす
ときも、両方にあたる設定を付ける（`nice` だけでは、コンテナをまたぐと効かない）。メモリの上限は 5 GB。

### モデルを前もって置く

置かなければ、起動時に `HF_HOME`（`hf-cache` volume）へ約 1.5 GB をダウンロードする。前もって置くには、外に出られる所で
次を流す（版は `settings.py` の `image_embed_revision` と同じものにする）。

```bash
docker compose --profile image-search build image-embedding-worker
docker compose --profile image-search run --rm --no-deps image-embedding-worker \
  uv run --no-sync hf download google/embeddinggemma-2 --revision f9972ac22e696a105c482202646979e33e4b5a1e
```

外に出られない環境へは、この volume の中身（`hub/models--google--embeddinggemma-2`）を写す。置いたあとは `.env` に
`IMAGE_EMBED_OFFLINE=1` を書くと、配布元へ一切つながずに起動する。読み込めたかは `/healthz` の `image_embed.loaded` で分かる。

### 応答と失敗

- 応答は `vector`（長さ 1）・`dimension`・`model_version`。版の名前は `google/embeddinggemma-2@f9972ac2:768d:70t`（モデル@配布元の版:次元:画像の
  トークン数）で、どれが変わっても比べられないベクタになる。呼び出し側はこの名前で突合する。計算の精度
  （`IMAGE_EMBED_DTYPE`）は名前に入らないので、途中で変えない。
- 問いは 1,000 字まで受け、先頭の 512 トークンを使う。
- 画像は `source_url`（許可ホストの presigned URL）か `content_base64` で 1 枚ずつ渡す。形式は中身の先頭のバイトで決め、拡張子や
  content type は見ない。PNG・JPEG・GIF・WebP に対応し、動く画像は最初の 1 枚を使う
  （APNG に、動きに含まれない静止画が付いていても、動きの 1 枚目）。EXIF の向きを直し、透明な所は白で埋める。
- 展開は 1 枚ごとに使い捨ての子プロセスで行う。壊れた画像で落ちても、worker と次の画像には響かない。

| 状態 | `detail.error` | 意味 |
|---|---|---|
| 422 | `empty_image` / `unsupported_image_type` / `invalid_image` | 0 バイト / 対応しない形式 / 壊れている |
| 422 | `source_too_large` / `image_too_large` | ファイルが 20 MB 超 / 1 辺 20,000・6,400 万画素超か、展開のメモリが多すぎる |
| 422 | `image_decode_timeout` | 展開に CPU 時間で 10 秒を超えてかかる |
| 422 | `source_url_not_allowed` / `source_fetch_failed` ほか | 許可外の URL / 取得元に無い（400・404・410） |
| 413 | `request_too_large` | 要求の本文が大きすぎる（読み込む前に断る）。送り直しても直らない |
| 408 | `request_timeout` | 要求の本文が 60 秒間届かない。後で送り直せる |
| 503 | `image_embedder_busy` | 別の画像を処理中、または問いが混んでいる。後で送り直せる |
| 503 | `source_fetch_failed` | 取得元の障害（接続できない・5xx・応答が壊れているなど）か、期限切れの署名（403） |
| 503 | `source_fetch_stalled` / `image_decode_stalled` / `image_decoder_failed` | 60 秒待っても終わらない / 展開の処理が環境の側の理由で落ちた |
| 503 | `image_model_unavailable` | モデルを読み込めない（置いていない・取得できない） |

上限と次元・トークン数は `settings.py` の `image_*` と `max_image_*` を同じ名前の環境変数（大文字）で変えられる。
