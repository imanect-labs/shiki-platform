# shiki-platform

権限考慮 RAG・自律エージェント・ミニアプリ基盤を備えるエンタープライズ AI プラットフォーム
（Rust モジュラモノリス ＋ Next.js ＋ Python ワーカー）。

設計・要件・実装順の正本は [`docs/`](./docs/) を参照:
[設計書](./docs/design.md) ・ [要件定義](./docs/requirements.md) ・ [ROADMAP](./docs/roadmap.md)。

## リポジトリ構成

```
crates/        Rust ワークスペース（api / authz / chat / agent-core / llm-gateway /
               storage / rag / sandbox-client / sandbox-orchestrator / fuse）
web/           Next.js (App Router, TypeScript) — フロント・OIDC ログイン
ingestion-worker/  Python ワーカー（文書の解析・埋め込み・リランク）
deploy/        docker compose / Keycloak realm / OTel スタック設定
scripts/       型生成などの補助スクリプト
docs/          設計・要件・ロードマップ
```

## 必要環境

- Rust（`rust-toolchain.toml` 固定版）, Docker / docker compose, Node.js + pnpm（`corepack enable pnpm`）。
- Rust のテストには [cargo-nextest](https://nexte.st/)（`cargo install cargo-nextest --locked`）。

## クイックスタート

`docker compose up` 一発で全依存（Postgres / Keycloak / OpenFGA / RustFS / Qdrant /
ingestion-worker）と shiki-server が起動する。

```sh
cd deploy/compose
cp .env.example .env        # 必要に応じて値を編集
docker compose up --build
```

- ingestion-worker（Docling パース・Ruri 埋め込み・reranker）は初回起動時にモデルを
  `hf-cache` volume へダウンロードする（数百 MB・以後は再利用）。
- 監視スタック（OTel / Tempo / Loki / Prometheus / Grafana）は既定で起動しない
  （開発機の RAM 節約）。使う時: `OTLP_ENDPOINT=http://otel-collector:4317 docker compose --profile observability up -d`

起動後の確認:

- ヘルスチェック: `curl http://localhost:8080/healthz` → 200
- 文書検索（RAG）: Drive にファイルをアップロード → 自動索引 → `http://localhost:3000/search`（要: 下記フロント起動）
- 監視（observability profile 起動時）: Grafana `http://localhost:3001`。

フロント（OIDC ログイン → `/me` 表示）は別途起動する:

```sh
cd web
pnpm install
cp .env.example .env.local
pnpm gen:api            # Rust 定義から型を生成（初回・API 変更時）
pnpm dev                # http://localhost:3000
```

ブラウザで `http://localhost:3000` を開き Keycloak（テストユーザー `alice` / `password`）で
ログインすると `/me` に自分の情報（org=acme, dept=engineering）が表示される。

Keycloak 管理コンソール `http://localhost:8081`、RustFS コンソール `http://localhost:9001`。

## 開発コマンド（CI の正）

```sh
# Rust
cargo fmt --check
cargo clippy --all-targets --all-features -- -D warnings
cargo nextest run --workspace --all-features
cargo test --workspace --all-features --doc                       # doctest（nextest は実行しない）
cargo test -p shiki-workflow-engine --all-features --example ir_lint  # example のテスト（同上）
cargo build

# Web
cd web
pnpm install
pnpm gen:api      # Rust 定義から OpenAPI/TS 型・認可語彙を再生成
pnpm lint
pnpm build
```

`cargo nextest run` は、DB などの接続先を環境変数で渡さないと、外部サービスを使う結合テストをスキップする。
結合テストは nextest ではなく `cargo test` で回す（同じプロセスの中で共有するテスト用のデータに頼るものがあり、
テストごとにプロセスを分ける nextest では競合する）。Postgres と OpenFGA は、クイックスタートの compose とは別の、
使い捨てのテスト専用コンテナを使う:

```sh
docker run -d --name pg-test -p 127.0.0.1:55432:5432 \
  -e POSTGRES_PASSWORD=postgres -e POSTGRES_DB=shiki postgres:16-alpine
docker run -d --name fga-test -p 127.0.0.1:58080:8080 openfga/openfga:v1.8.0 \
  run --grpc-addr 127.0.0.1:8081   # Docker がプロキシ設定を渡す環境でも、内部の gRPC 接続がプロキシを通らない

# 両方が接続を受け付けるまで待つ（60 秒で打ち切る）
timeout 60 sh -c 'until docker exec pg-test pg_isready -q -h 127.0.0.1 -U postgres -d shiki &&
  curl --noproxy "*" -fsS http://localhost:58080/healthz; do sleep 1; done'

# 例: Postgres と OpenFGA だけを使う結合テスト（SHIKI_REQUIRE_IT=1 は、接続先が未設定のテストを失敗にする）
SHIKI_REQUIRE_IT=1 \
STORAGE_TEST_DATABASE_URL=postgres://postgres:postgres@localhost:55432/shiki \
OPENFGA_TEST_URL=http://localhost:58080 \
cargo test -p shiki-artifact --test artifact_it
```

ほかの依存（RustFS・Redis・Qdrant・Keycloak など）を使うテストの環境変数は
[結合テストの手順](./.claude/skills/pr/references/gates.md#結合テストitをローカルで回す)を参照。

詳細な開発フロー（ブランチ → issue → 実装 → PR）は `.claude/skills/dev-workflow` を参照。
