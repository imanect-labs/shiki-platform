#!/bin/sh
# Langfuse をホストの外へ公開する配備（LANGFUSE_BIND がループバック以外）で、dev 用の固定資格情報の
# まま起動するのを拒む。Langfuse にはチャットの入力・応答のプレビューが保存されるため。
# 既定（127.0.0.1）では何もせず、そのまま本来の entrypoint に渡す。
# 接続元の制限（FW・VPN 等）は compose から強制できないので、運用者が別途設定する。
set -eu

bind="${SHIKI_LANGFUSE_BIND:-127.0.0.1}"
case "$bind" in
  127.0.0.1 | localhost | ::1 | "[::1]") ;;
  *)
    bad=""
    [ "${NEXTAUTH_SECRET:-}" = "langfuse-dev-secret" ] && bad="$bad NEXTAUTH_SECRET"
    [ "${SALT:-}" = "langfuse-dev-salt" ] && bad="$bad SALT"
    [ "${LANGFUSE_INIT_PROJECT_SECRET_KEY:-}" = "sk-lf-shiki-dev" ] && bad="$bad LANGFUSE_INIT_PROJECT_SECRET_KEY"
    [ "${LANGFUSE_INIT_USER_PASSWORD:-}" = "langfuse-dev-pass" ] && bad="$bad LANGFUSE_INIT_USER_PASSWORD"
    if [ -n "$bad" ]; then
      echo "langfuse: LANGFUSE_BIND=$bind でホストの外へ公開するには、dev 用の既定値のままの次の値を配備固有の値に変えてください:$bad" >&2
      echo "langfuse: あわせて接続元の制限（FW・VPN 等）を設定してください（会話のプレビューが保存されます）。" >&2
      exit 1
    fi
    ;;
esac

exec "$@"
