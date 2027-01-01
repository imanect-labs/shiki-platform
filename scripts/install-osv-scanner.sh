#!/usr/bin/env bash
# OSV-Scanner（依存の脆弱性の検査・scripts/deps-audit.py が使う）を、版と SHA-256 を固定して入れる。
# 使い方: scripts/install-osv-scanner.sh <置くディレクトリ>
# 版を上げるときは、リリースの osv-scanner_SHA256SUMS の linux_amd64 の値も一緒に変える。
set -euo pipefail

VERSION="2.8.1"
SHA256="57f5f728d1d2e5fe74c38e9e900d3ce707316b206360cfc3a798eb997d183b1f"

dest="${1:?置くディレクトリを渡す}"
mkdir -p "$dest"
tmp="$(mktemp)"
trap 'rm -f "$tmp"' EXIT
curl -fsSL --retry 5 --retry-all-errors --retry-delay 5 --connect-timeout 20 --max-time 180 -o "$tmp" \
  "https://github.com/google/osv-scanner/releases/download/v${VERSION}/osv-scanner_linux_amd64"
echo "${SHA256}  ${tmp}" | sha256sum --check --quiet
install -m 0755 "$tmp" "$dest/osv-scanner"
"$dest/osv-scanner" --version
