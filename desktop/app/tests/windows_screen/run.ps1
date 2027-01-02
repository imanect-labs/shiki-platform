# 試しを 1 つずつ、続けて REPEAT 回動かし、回ごとの結果を表にする。1 回でも落ちたら、全部終えてから失敗にする。
param([Parameter(Mandatory)] [string[]] $Tests)
if ($env:GITHUB_ACTIONS -ne "true" -or $env:RUNNER_ENVIRONMENT -ne "github-hosted") {
  throw "GitHub の使い捨てのランナーだけで動かす（アプリの設定を消し、ほかの窓を閉じる）"
}
$shots = $env:SHIKI_DESKTOP_SHOTS
$rows = @("| 試し | 回 | 結果 | 秒 |", "| --- | --- | --- | --- |")
$failed = 0
foreach ($test in $Tests) {
  foreach ($round in 1..[int]$env:REPEAT) {
    $env:SHIKI_DESKTOP_SHOTS = Join-Path $shots "$round"
    New-Item -ItemType Directory -Force $env:SHIKI_DESKTOP_SHOTS | Out-Null
    $clock = [Diagnostics.Stopwatch]::StartNew()
    cargo test --locked -p shiki-desktop --features e2e --test windows_screen -- --ignored --exact $test --nocapture 2>&1 |
      Tee-Object -FilePath (Join-Path $env:SHIKI_DESKTOP_SHOTS "$test.log") | Tee-Object -Variable output
    # 名前が合わないと 0 件のまま成功で終わる。ちょうど 1 件が動いて通ったことまで見る。
    $ok = $LASTEXITCODE -eq 0 -and ($output -match "^test result: ok\. 1 passed; 0 failed;")
    if (-not $ok) { $failed++ }
    $rows += "| $test | $round | $(if ($ok) { '通った' } else { '落ちた' }) | $([int]$clock.Elapsed.TotalSeconds) |"
  }
}
# 項目ごとに分けて呼ばれるので、足していく。
$rows | Tee-Object -Append -FilePath (Join-Path $shots "result.md")
if ($env:GITHUB_STEP_SUMMARY) { $rows | Add-Content -Encoding utf8 $env:GITHUB_STEP_SUMMARY }
if ($failed) { throw "$failed 回落ちた" }
