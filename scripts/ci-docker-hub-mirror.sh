#!/usr/bin/env bash
# CI の runner の dockerd に Docker Hub のプルスルーミラー（既定 mirror.gcr.io）を設定する。
#
# Docker Hub が runner に 429（auth.docker.io の token 取得）を返すと、compose の pull と
# docker build の FROM が全部落ちる（並列のジョブがそれぞれ同じ image を取るため）。
# registry-mirrors は docker.io の pull だけに効き、ミラーに無い image は dockerd が docker.io へ
# フォールバックするので、ミラーが落ちても今より悪くはならない。digest 指定の image は
# ミラー経由でも digest で検証される。dockerd の内蔵 BuildKit（compose の --build）も同じ設定を使う。
set -euo pipefail

mirror="${DOCKER_HUB_MIRROR:-https://mirror.gcr.io}"
conf="${DOCKER_DAEMON_JSON:-/etc/docker/daemon.json}"

cur='{}'
if [ -s "$conf" ]; then cur=$(sudo cat "$conf"); fi
next=$(jq --arg m "$mirror" '."registry-mirrors" = ([$m] + ((."registry-mirrors" // []) - [$m]))' <<<"$cur")
sudo mkdir -p "$(dirname "$conf")"
sudo tee "$conf" >/dev/null <<<"$next"

applied() { docker info --format '{{json .RegistryConfig.Mirrors}}' 2>/dev/null | grep -Fq "${mirror%/}"; }

# registry-mirrors は SIGHUP で読み直せる（再起動より速く、動いているコンテナも止めない）。
sudo systemctl reload docker || true
for _ in $(seq 1 10); do applied && break; sleep 1; done
if ! applied; then
  sudo systemctl restart docker
  for _ in $(seq 1 30); do applied && break; sleep 1; done
fi
applied || { echo "::error::dockerd に registry-mirrors（$mirror）が入らない"; exit 1; }
echo "registry-mirrors: $(docker info --format '{{json .RegistryConfig.Mirrors}}')"
