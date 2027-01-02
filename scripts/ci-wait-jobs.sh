#!/usr/bin/env bash
# 同じ workflow run の別のジョブが終わるのを待つ（ci.yml の coverage の shard 1 と web-e2e が使う）。
#
# 待つ間も実行枠を持ったままなので、needs で済むならそちらを使う。ここで待つのは、needs にすると
# ビルドのやり直しなどで大きく遅れるときだけ。coverage の shard 1 は、自分の計装ビルドとテストを済ませてから、他の shard を待つ。
#
# 名前が PREFIX で始まるジョブ（EXCLUDE と同名のものを除く）が
# EXPECT 個そろって完了するまで待ち、どれかが成功以外（失敗・中断・skip）で終わったら 1 で抜ける。
# 失敗したジョブだけを再実行したときは、各ジョブの最新の試行（filter=latest）を見る。
#
# 使い方: GH_TOKEN=… REPO=owner/name RUN_ID=… bash scripts/ci-wait-jobs.sh <PREFIX> <EXPECT> [EXCLUDE]
# 待つ上限はステップの timeout-minutes で切る。
set -euo pipefail

PREFIX=$1
EXPECT=$2
EXCLUDE=${3:-}
export PREFIX EXCLUDE

while :; do
  # ジョブは 1 ページ 100 件まで。全部のページを読む（--paginate は黙って 1 ページで止まることがあるので自分でめくる）。
  jobs='[]'
  page=1
  while :; do
    got=$(gh api "repos/$REPO/actions/runs/$RUN_ID/jobs?filter=latest&per_page=100&page=$page" \
      --jq '{n: (.jobs | length), hit: [.jobs[] | select((.name | startswith(env.PREFIX)) and .name != env.EXCLUDE)]}')
    jobs=$(jq -c --argjson add "$(jq -c .hit <<< "$got")" '. + $add' <<< "$jobs")
    [ "$(jq .n <<< "$got")" -lt 100 ] && break
    page=$((page + 1))
  done
  n=$(jq length <<< "$jobs")
  done_n=$(jq '[.[] | select(.status == "completed")] | length' <<< "$jobs")
  bad=$(jq -r '[.[] | select(.status == "completed" and .conclusion != "success") | "\(.name)=\(.conclusion)"] | join(", ")' <<< "$jobs")
  echo "「${PREFIX}」: ${done_n}/${n} 完了（待つ数 ${EXPECT}）"
  if [ -n "$bad" ]; then
    echo "::error::待っていたジョブが成功しなかった: $bad"
    exit 1
  fi
  if [ "$n" -eq "$EXPECT" ] && [ "$done_n" -eq "$n" ]; then
    exit 0
  fi
  sleep 15
done
