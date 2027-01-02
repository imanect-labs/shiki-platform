# ingestion-worker

shiki-platform のインジェスト推論サービス（Python / FastAPI）。ステートレスで、
shiki-server の `DocumentParser` / `EmbeddingProvider` / `Reranker` トレイト（HTTP 実装）
から呼ばれる。**全リクエスト DTO に `tenant_id` が必須**（docs/design.md §4.3）。

| エンドポイント | 役割 |
|---|---|
| `POST /parse` | Docling で PDF/docx/pptx/xlsx/md 等を構造化ブロック列へ（表は Markdown 化・スキャン PDF は Tesseract 日本語 OCR） |
| `POST /embed` | Ruri v3 埋め込み（`検索クエリ: `/`検索文書: ` プレフィックスはここで付与） |
| `POST /rerank` | 日本語 cross-encoder の関連度スコア |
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

### 使うモデルの固定と、外につながらない環境

使うモデルの一覧は `src/ingestion_worker/models.lock.json`（名前・版・ライセンス・ファイルのハッシュ）。取得する版はこれで決まる。

外につながらない環境では、つながる所で置き場を作って運び、`MODELS_DIR` で渡す。指定すると外へは取りに行かず、
足りないモデルがあれば名前を出して起動を止める。

```bash
uv run python -m ingestion_worker.models fetch --dir ./models    # 取得して検証する（もう一度動かすと、足りない分だけ取る）
uv run python -m ingestion_worker.models verify --dir ./models   # 運んだ先でハッシュを確かめる
uv run python -m ingestion_worker.models list                    # 一覧を JSON で出す
docker run --network none -v "$PWD/models:/models:ro" -e MODELS_DIR=/models <イメージ>
```

これまで `HF_HOME` のキャッシュを配って外につながらない環境で動かしていたときは、`MODELS_DIR` に移す。版を固定したので、
キャッシュの中の版が一覧と違うと読み込めない。

`EMBED_MODEL` / `RERANK_MODEL` を一覧に無いものへ変えて `MODELS_DIR` を使うときは、同じ置き場に足す。ファイルの一覧
（`shiki-model.json`）も作るので、配布が途中で止まっていれば起動時に分かる。

```bash
uv run python -m ingestion_worker.models fetch --dir ./models --model <組織>/<名前>@<版>
```

埋め込みモデルを変えるときは Rust 側 `SHIKI__RAG__EMBEDDING_MODEL_VERSION` も揃えること
（不一致はインジェスト時に version 突合ガードで拒否 → インデックスは shadow 再構築で移行。
docs/design.md §4.3 PIT-8）。
