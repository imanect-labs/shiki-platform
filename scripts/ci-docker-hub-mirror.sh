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

# 失敗してもジョブは止めない（ミラーはあくまで 429 対策。Docker Hub から直接取る元の動きに戻すだけ）。
# ただし dockerd が元の設定でも動かないときは、後続の compose / build が意味を成さないので失敗にする。
warn() { echo "::warning::Docker Hub のミラー（$mirror）を設定できなかったので、Docker Hub から直接取る: $*"; }
applied() { docker info --format '{{json .RegistryConfig.Mirrors}}' 2>/dev/null | grep -Fq "${mirror%/}"; }
docker_up() { for _ in $(seq 1 30); do docker info >/dev/null 2>&1 && return 0; sleep 1; done; return 1; }

# ACL の道具（acl パッケージ）が無い環境では ACL を写せないので、ACL が付いたファイルは扱わない（has_acl で見る）。
have_acl_tools() { command -v getfacl >/dev/null 2>&1 && command -v setfacl >/dev/null 2>&1; }
copy_acl() { have_acl_tools || return 0; sudo getfacl -p "$1" | sudo setfacl --set-file=- "$2"; }
strip_acl() { have_acl_tools || return 0; sudo setfacl -b "$1"; }
# ls -l のモード欄の 11 文字目が + なら拡張 ACL が付いている（ACL の道具が無くても見られる）。
has_acl() { [ "$(sudo ls -ld -- "$1" | cut -c11)" = "+" ]; }

# daemon.json を置き換える。途中で切れたファイルを残さず、途中でも第三者に読ませないため、
# 同じファイルシステム上のモード 0700 の非公開ディレクトリで内容・所有者・モード・ACL を整えてから mv する。
# 元のファイルがあればその権限・所有者・ACL を引き継ぎ、無ければ 600（dockerd は root で読むので足りる）。
# ACL を正しく引き継げない（道具が無いのに元のファイルか一時ファイルに ACL が付いている）ときは置き換えない。
write_conf() {
  local dir tmp
  dir=$(sudo mktemp -d "$(dirname "$conf")/.daemon-json.XXXXXX") || return 1
  tmp="$dir/daemon.json"
  if ! {
    sudo tee "$tmp" >/dev/null <<<"$1" &&
    if sudo test -e "$conf"; then
      sudo chmod --reference="$conf" "$tmp" && sudo chown --reference="$conf" "$tmp" && copy_acl "$conf" "$tmp" &&
      { have_acl_tools || ! has_acl "$conf"; }
    else
      sudo chmod 600 "$tmp" && strip_acl "$tmp"
    fi &&
    { have_acl_tools || ! has_acl "$tmp"; } &&
    sudo mv -f "$tmp" "$conf"
  }; then
    sudo rm -rf "$dir"; return 1
  fi
  sudo rmdir "$dir" 2>/dev/null || true
}

had_conf=""
backup=""
if sudo test -e "$conf"; then
  had_conf=1
  backup=$(sudo cat "$conf") || { warn "daemon.json を読めない（元の設定のまま）"; exit 0; }
fi

# 元の設定に戻す。systemd の起動回数制限（StartLimitBurst）に達していると restart が拒まれるので先に解除する。
restore() {
  # 元に戻せなければ、ミラー入りの設定が残ったまま後続が走るので失敗にする。
  if [ -n "$had_conf" ]; then
    write_conf "$backup" || { echo "::error::daemon.json を元に戻せない"; exit 1; }
  else
    sudo rm -f "$conf" || { echo "::error::daemon.json を消して元に戻せない"; exit 1; }
  fi
  sudo systemctl reset-failed docker 2>/dev/null || true
  sudo systemctl restart docker || true
  if ! docker_up; then
    echo "::error::dockerd が元の設定でも起動しない"
    exit 1
  fi
}

if ! next=$(jq --arg m "$mirror" '."registry-mirrors" = ([$m] + ((."registry-mirrors" // []) - [$m]))' <<<"${backup:-"{}"}"); then
  warn "daemon.json を読めない"; exit 0
fi

# 反映する前に dockerd 自身に検証させる（不正な設定で再起動して落とさない）。
if command -v dockerd >/dev/null 2>&1; then
  if ! vtmp=$(mktemp) || ! printf '%s\n' "$next" >"$vtmp"; then
    rm -f "${vtmp:-}" || true
    warn "検証用の一時ファイルを書けない（元の設定のまま）"; exit 0
  fi
  if ! verr=$(sudo dockerd --validate --config-file "$vtmp" 2>&1); then
    rm -f "$vtmp" || true
    warn "dockerd --validate が拒否: $verr"; exit 0
  fi
  rm -f "$vtmp" || true
fi

sudo mkdir -p "$(dirname "$conf")" || { warn "設定のディレクトリを作れない（元の設定のまま）"; exit 0; }
if ! write_conf "$next"; then
  warn "daemon.json を書けない（元の設定のまま）"; exit 0
fi

# registry-mirrors は SIGHUP で読み直せる（再起動より速く、動いているコンテナも止めない）。
sudo systemctl reload docker || true
for _ in $(seq 1 10); do applied && break; sleep 1; done
if ! applied; then
  sudo systemctl restart docker || true
  docker_up || true
fi
if ! applied; then
  warn "dockerd に反映されない"
  restore
  exit 0
fi
echo "registry-mirrors: $(docker info --format '{{json .RegistryConfig.Mirrors}}')"
