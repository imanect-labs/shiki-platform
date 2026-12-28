# shiki-server マルチステージビルド。
# build context はリポジトリルート（deploy/compose/docker-compose.yml から指定）。

FROM rust:1.96-bookworm AS builder
WORKDIR /app
COPY . .
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/app/target \
    cargo build --release --bin shiki-server --bin shiki-admin && \
    cp /app/target/release/shiki-server /app/target/release/shiki-admin /usr/local/bin/

# CSV クエリの隔離 DuckDB ランナー（Task 11P.7・workspace 除外クレート・別 target）。
# メインとは別ビルドで、bundled DuckDB を含む非特権バイナリを作る。
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/app/crates/tabular/runner/target \
    cargo build --release --manifest-path crates/tabular/runner/Cargo.toml && \
    cp /app/crates/tabular/runner/target/release/shiki-tabular-runner /usr/local/bin/shiki-tabular-runner

# スライドエディタ砂箱（Task 11.2・単一 self-contained HTML）。app-gateway 第3リスナが
# /builtin/ で配信するため、ビルド成果物をイメージへ同梱する（SHIKI__GATEWAY__BUILTIN_DIR）。
FROM node:22-bookworm-slim AS editor-sandbox
WORKDIR /web
RUN npm install -g pnpm@9
# .npmrc（Takumi Guard registry）もコピーして悪性パッケージをブロックする。
COPY web/package.json web/pnpm-lock.yaml web/.npmrc ./
RUN pnpm install --frozen-lockfile
COPY web/editor-sandbox ./editor-sandbox
# 描画 CSS・テーマ・レイアウトはビューア（web 本体）と単一定義を共有する（相対 import）。
COPY web/src/lib/slides ./src/lib/slides
RUN node editor-sandbox/build.mjs

# 本文は CI で準備する。ローカル build は空ディレクトリでも起動できる。
FROM debian:bookworm-slim
ARG HELP_CORPUS_DIGEST=none
LABEL app.imanect.shiki.help-corpus.digest=$HELP_CORPUS_DIGEST
COPY deploy/help-corpus/ /opt/shiki/help/
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates curl && \
    rm -rf /var/lib/apt/lists/*
COPY --from=builder /usr/local/bin/shiki-server /usr/local/bin/shiki-server
# 運用の CLI（docs/guides/tenant-ops.md）。サーバーと同じ設定で、同じコンテナから実行する。
COPY --from=builder /usr/local/bin/shiki-admin /usr/local/bin/shiki-admin
# 隔離ランナーを PATH に置く（SHIKI__TABULAR__RUNNER_PATH の既定 `shiki-tabular-runner`）。
COPY --from=builder /usr/local/bin/shiki-tabular-runner /usr/local/bin/shiki-tabular-runner
# スライドエディタ砂箱 dist（compose の SHIKI__GATEWAY__BUILTIN_DIR 既定 /opt/shiki/builtin）。
COPY --from=editor-sandbox /web/editor-sandbox/dist /opt/shiki/builtin
# 動いている版を外から確かめる値（`GET /version`）。images.yml がイメージのタグと同じコミットを渡す。
# 最終段の末尾で入れるので、値が毎回変わっても Rust のビルドや上の COPY のキャッシュは壊さない。
# 未指定（ローカルの素の build）なら空で、/version は null を返す。
ARG SHIKI_BUILD_COMMIT=
ARG SHIKI_BUILD_TIME=
ENV SHIKI_BUILD_COMMIT=${SHIKI_BUILD_COMMIT} \
    SHIKI_BUILD_TIME=${SHIKI_BUILD_TIME}
EXPOSE 8080
ENTRYPOINT ["shiki-server"]
