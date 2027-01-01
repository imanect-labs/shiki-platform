# shiki web (Next.js BFF) のコンテナイメージ。
#
# **`pnpm gen:api` の生成物が web/src/generated/ に揃っている前提。**
# あれは Rust 定義から型を生成する処理で cargo を 4 回走らせる（CLAUDE.md の
# 「codegen が正」）。イメージの中で走らせると Rust のフルビルド（30 分級）を
# web のために二重に回すことになるので、**ビルド前に外で生成してから** ここへ
# 渡す（CI では既に Web ジョブが同じことをしている）。
#
# 生成物が無ければ**明示的に失敗させる**。黙って古い型でビルドすると、API と
# 食い違った BFF が出来上がって原因が分かりにくい。
#
# build context は web/。リポジトリルートではない。
FROM node:22-bookworm-slim AS builder
WORKDIR /app
RUN npm install -g pnpm@9

# 依存だけ先に入れてレイヤキャッシュを効かせる。
# .npmrc（Takumi Guard registry）もコピーして悪性パッケージをブロックする。
COPY package.json pnpm-lock.yaml .npmrc ./
RUN pnpm install --frozen-lockfile

COPY . .

# 生成物の存在確認。`pnpm build` は prebuild で gen:api を呼ぶが、それには cargo が
# 要るのでここでは走らせない（`pnpm exec next build` で prebuild を飛ばす）。
RUN set -eu; \
    for f in src/generated/openapi.json src/generated/api.d.ts src/generated/authz-vocab.ts; do \
      [ -s "$f" ] || { echo "ERROR: $f が無い。先に \`pnpm gen:api\` を実行してからビルドすること。" >&2; exit 1; }; \
    done

# このイメージのコミット。画面のエラーの記録の `release` に載る（src/lib/web-error.ts）。未指定なら載らない。
ARG SHIKI_BUILD_COMMIT=
ENV SHIKI_BUILD_COMMIT=${SHIKI_BUILD_COMMIT}

# 0 を渡すと対応表（source map）を作らない（next.config.mjs）。エラーの記録は圧縮後の位置だけになる。
ARG SHIKI_SOURCE_MAPS=1
ENV SHIKI_SOURCE_MAPS=${SHIKI_SOURCE_MAPS}

ENV NODE_ENV=production
# prebuild(gen:api) を飛ばして next build だけ走らせる。対応表を作らないときも、下の COPY のために置き場所だけは作る。
RUN pnpm exec next build && mkdir -p .next/source-maps

# ----------------------------------------------------------------
FROM node:22-bookworm-slim AS runner
WORKDIR /app
ENV NODE_ENV=production
# **非 root で動かす。** PodSecurity "restricted" を満たすため。
# node イメージには uid 1000 の node ユーザが居る。
USER node

# standalone 出力は実際に使う node_modules だけを含む自己完結セット。
COPY --from=builder --chown=node:node /app/.next/standalone ./
COPY --from=builder --chown=node:node /app/.next/static ./.next/static
# エラーの記録の位置を元の行に戻す対応表（src/lib/source-position.ts）。**`.next/static` の下に置かない**（公開される）。
COPY --from=builder --chown=node:node /app/.next/source-maps ./.next/source-maps
# **接続先は起動時の環境変数で決まる**（src/lib/runtime-config.ts・src/middleware.ts）。同じイメージを、ホスト名の違う
# 環境でそのまま使える。下の ARG は、環境変数を渡さずに起動したときの既定値で、JS のバンドルには入らない。
#   BACKEND_ORIGIN                … shiki-server（サーバー側の中継先。k8s ではクラスタ内 DNS）
#   NEXT_PUBLIC_GATEWAY_ORIGIN    … ゲートウェイ。ここから下はブラウザが直接つなぐ公開の宛先
#   NEXT_PUBLIC_B1_ORIGIN         … B1 ミニアプリとスライドエディタの配信
#   NEXT_PUBLIC_OIDC_ISSUER       … Keycloak realm の issuer
#   NEXT_PUBLIC_COLLAB_WS_ORIGIN  … 共同編集の WebSocket の直結先（空なら web が中継する）
ARG BACKEND_ORIGIN=http://localhost:8080
ARG NEXT_PUBLIC_GATEWAY_ORIGIN=http://localhost:8090
ARG NEXT_PUBLIC_B1_ORIGIN=http://localhost:8091
ARG NEXT_PUBLIC_OIDC_ISSUER=http://localhost:8081/realms/shiki
ARG NEXT_PUBLIC_COLLAB_WS_ORIGIN=
ENV BACKEND_ORIGIN=${BACKEND_ORIGIN} \
    NEXT_PUBLIC_GATEWAY_ORIGIN=${NEXT_PUBLIC_GATEWAY_ORIGIN} \
    NEXT_PUBLIC_B1_ORIGIN=${NEXT_PUBLIC_B1_ORIGIN} \
    NEXT_PUBLIC_OIDC_ISSUER=${NEXT_PUBLIC_OIDC_ISSUER} \
    NEXT_PUBLIC_COLLAB_WS_ORIGIN=${NEXT_PUBLIC_COLLAB_WS_ORIGIN}
# web/public は存在しないので COPY しない（作ったら足すこと。無い状態で COPY すると
# ビルドが失敗する）。

EXPOSE 3000
ENV PORT=3000 HOSTNAME=0.0.0.0
# トレース（src/instrumentation.ts）は実行時の env で有効にする。OTEL_EXPORTER_OTLP_ENDPOINT に
# collector の OTLP/HTTP（例: http://otel-collector:4318）を渡す。未設定ならエクスポートしない。
# standalone は `next start` ではなく server.js を直接起動する。
CMD ["node", "server.js"]
