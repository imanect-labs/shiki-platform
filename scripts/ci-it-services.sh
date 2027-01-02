#!/usr/bin/env bash
# CI で結合テストを流すジョブ（coverage・mutants）の依存サービスを起動し、全部が healthy になるまで待つ。
#
# 2 つのジョブは同じ結合テストを流すので、起動するサービスと設定をここの 1 か所に置く。サービスを足すときは
# SERVICES に足し、接続先の環境変数を ci.yml の両方のジョブに足す（scripts/check-it-job-parity.py が比べる）。
#
# 使い方: bash scripts/ci-it-services.sh [--fast-postgres]
#   --fast-postgres  postgres を fsync 無効・tmpfs で起動する（理由は docker-compose.ci-test.yml の頭）。
#                    1 回だけ流す coverage 用。変異ごとにテストを繰り返す mutants では、テストが作る DB が
#                    メモリに溜まり、ビルドと取り合うおそれがあるので付けない。
#
# deploy/compose/.env を作り直すので、CI の使い捨ての環境でだけ使う。
set -euo pipefail

SERVICES=(postgres rustfs openfga redis qdrant keycloak)
# ci.yml は keycloak の guid-mapper を Maven Central のミラーから取ってビルドするため（429 対策）。
# shiki-server の差し替えも入るが、ここでは shiki-server を起こさないので影響しない。
files=docker-compose.yml:docker-compose.ci.yml
case "${1:-}" in
  "") ;;
  --fast-postgres) files=$files:docker-compose.ci-test.yml ;;
  *) echo "ci-it-services: 知らない引数: $1" >&2; exit 2 ;;
esac

cd "$(dirname "$0")/../deploy/compose"
cp .env.example .env
# .env に書くと、後のステップの docker compose（失敗時のログの採取）も同じファイルの組で動く。
printf '\nCOMPOSE_FILE=%s\n' "$files" >> .env
unset COMPOSE_FILE

docker compose up -d "${SERVICES[@]}"
for svc in "${SERVICES[@]}"; do
  ok=""
  for i in $(seq 1 60); do
    s=$(docker compose ps "$svc" --format '{{.Health}}' || true)
    echo "[$svc] attempt $i: health=$s"
    [ "$s" = "healthy" ] && { ok=1; break; }
    sleep 5
  done
  [ -n "$ok" ] || { echo "$svc が healthy になりませんでした"; exit 1; }
done
