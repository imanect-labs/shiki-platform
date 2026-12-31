# 試しを 1 つずつ、続けて REPEAT 回動かし、回ごとの結果を表にする。1 回でも落ちたら、全部終えてから失敗にする。
param([Parameter(Mandatory)] [string[]] $Tests)
$shots = $env:SHIKI_DESKTOP_SHOTS
$rows = @("| 試し | 回 | 結果 | 秒 |", "| --- | --- | --- | --- |")
$failed = 0
foreach ($test in $Tests) {
  foreach ($round in 1..[int]$env:REPEAT) {
    $env:SHIKI_DESKTOP_SHOTS = Join-Path $shots "$round"
    New-Item -ItemType Directory -Force $env:SHIKI_DESKTOP_SHOTS | Out-Null
    $clock = [Diagnostics.Stopwatch]::StartNew()
    cargo test --locked -p shiki-desktop --features e2e --test windows_screen -- --ignored --exact $test --nocapture 2>&1 |
      Tee-Object -FilePath (Join-Path $env:SHIKI_DESKTOP_SHOTS "$test.log")
    $ok = $LASTEXITCODE -eq 0
    if (-not $ok) { $failed++ }
    $rows += "| $test | $round | $(if ($ok) { '通った' } else { '落ちた' }) | $([int]$clock.Elapsed.TotalSeconds) |"
  }
}
$rows | Tee-Object -FilePath (Join-Path $shots "result.md")
if ($env:GITHUB_STEP_SUMMARY) { $rows | Add-Content -Encoding utf8 $env:GITHUB_STEP_SUMMARY }
if ($failed) { throw "$failed 回落ちた" }
