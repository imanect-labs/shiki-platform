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

Markdown は、Docling に渡す前に次の上限を別プロセスで確かめる。上限を超えた文書は平文として読み、品質の `fallback` を
`plain_text` にする。

- 入れ子の深さ: 引用とリスト項目の合計で 12 段
- CPU 時間: 3 秒＋1 MiB あたり 60 秒。最長は `MARKDOWN_CHECK_TIMEOUT_SECS`（1 以上の整数秒・既定 120 秒）
- 経過時間: CPU 時間の上限の 2 倍

時間の上限は確かめのプロセスにかかるもので、その後の Docling の変換は含まない。確かめのプロセスが起動・準備の失敗や
時間切れ、メモリの不足で判定を返せないときは、平文にせず 503（`parser_unavailable`）を返す（呼び出し側が再試行する）。

モデルは**起動時にバックグラウンドで** `HF_HOME`（compose では `hf-cache` volume）へダウンロードし、読み込んで 1 回空打ちする
（`/healthz` は待たせない・`loaded` で状態が分かる）。`/parse` や `/edit` しか使わない構成やネットワークに出られない環境では
`WARMUP_MODELS=false` で止められる（その場合は従来どおり初回リクエスト時に読み込む）。
埋め込みモデルを変えるときは Rust 側 `SHIKI__RAG__EMBEDDING_MODEL_VERSION` も揃えること
（不一致はインジェスト時に version 突合ガードで拒否 → インデックスは shadow 再構築で移行。
docs/design.md §4.3 PIT-8）。
