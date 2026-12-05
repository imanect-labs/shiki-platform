#!/usr/bin/env bash
# Next.js の画像最適化 API（/_next/image）が閉じていることを確かめる。
#   使い方: bash scripts/check-next-image-closed.sh <起動中の Web のベース URL>
#   例:     bash scripts/check-next-image-closed.sh http://127.0.0.1:3000
#
# web/next.config.mjs の images.unoptimized で閉じている。画面は画像最適化を使わないので、
# 設定が外れても画面のテストでは気付けない。15.1 系には画像最適化の RCE 勧告
# （GHSA-2xp9-vwfh-vxw4・GHSA-2464-fhr4-w9xw）の修正版が無い。
# 閉じていれば url の種類によらず 404。開いていると検証や取得まで進んで 400 などになる。
# ci.yml（PR・マージキューの web ジョブ）と images.yml（公開前のイメージのスモーク）の両方から呼ぶ。
set -euo pipefail

base="${1:?ベース URL を渡す（例: http://127.0.0.1:3000）}"
for q in 'url=%2Fx.png&w=64&q=75' 'url=https%3A%2F%2Fexample.com%2Fa.png&w=64&q=75'; do
  code=$(curl -s -o /dev/null -w '%{http_code}' "${base}/_next/image?${q}")
  echo "GET /_next/image?${q} => $code"
  [ "$code" = "404" ] || { echo "::error::画像最適化 API が開いている（web/next.config.mjs の images.unoptimized を確かめる）"; exit 1; }
done
echo "  /_next/image は閉じている"
