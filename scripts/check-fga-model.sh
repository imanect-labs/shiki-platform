#!/usr/bin/env bash
# authorization model の振る舞いテスト（crates/authz/model/authorization-model.fga.yaml）を
# `fga model test` で流す CI ゲート。OpenFGA サーバ不要（CLI が組み込みの評価器で check / list_objects を解く）。
#
# fga CLI は版とチェックサムを固定して取得する。PATH にある `fga` は版が分からないので使わない
# （Linux x86_64 以外では、同じ版を入れて FGA_BIN で指定する）。
# 構造の不変条件（付与できる subject 型・admin を参照しないこと等）は crates/authz/tests/model_invariants.rs。
set -euo pipefail

FGA_VERSION=0.7.8
FGA_SHA256=daa5a42d41ee4647df5474449cd53ebdeafb3d7cb7442e064f5733b32de91510 # fga_0.7.8_linux_amd64.tar.gz

cd "$(git rev-parse --show-toplevel)"

fga=${FGA_BIN:-}
if [ -z "$fga" ]; then
  case "$(uname -s)-$(uname -m)" in
    Linux-x86_64) ;;
    *) echo "この環境では fga CLI を自動で取得できません。https://github.com/openfga/cli から v$FGA_VERSION を入れて FGA_BIN で指定してください" >&2; exit 1 ;;
  esac
  dir=$(mktemp -d)
  trap 'rm -rf "$dir"' EXIT
  tarball="fga_${FGA_VERSION}_linux_amd64.tar.gz"
  curl -fsSL --connect-timeout 15 --max-time 60 --retry 3 --retry-all-errors -o "$dir/$tarball" \
    "https://github.com/openfga/cli/releases/download/v${FGA_VERSION}/${tarball}"
  echo "$FGA_SHA256  $dir/$tarball" | sha256sum -c --quiet -
  tar -xzf "$dir/$tarball" -C "$dir" fga
  fga="$dir/fga"
fi

"$fga" version
# model_file はテストファイルからの相対パスで解決される。
"$fga" model test --tests crates/authz/model/authorization-model.fga.yaml
