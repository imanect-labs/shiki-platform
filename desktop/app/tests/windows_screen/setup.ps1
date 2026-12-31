# tests/windows_screen のために、使い捨ての Windows を整える。手元の PC では動かさない。
#   -Notifications: 「応答不可」を、設定の画面のスイッチで切る（最初からオンで、通知が画面に出ない）。
#   -Japanese:      日本語と Microsoft IME を入れ、入力の方式をそれだけにする。
# 保護の機能（Defender・SmartScreen・証明書の検査）には触らない。
param([switch] $Notifications, [switch] $Japanese)
$ErrorActionPreference = "Stop"
[Console]::OutputEncoding = [Text.UTF8Encoding]::new()

if ($Notifications) {
  Add-Type -AssemblyName UIAutomationClient, UIAutomationTypes
  $id = "SystemSettings_Notifications_QuietHours_MuteNotification_Enabled_ToggleSwitch"
  $named = [System.Windows.Automation.PropertyCondition]::new(
    [System.Windows.Automation.AutomationElement]::AutomationIdProperty, $id)
  Start-Process "ms-settings:notifications"
  $switch = $null
  foreach ($try in 1..60) {
    Start-Sleep -Milliseconds 500
    $switch = [System.Windows.Automation.AutomationElement]::RootElement.FindFirst("Descendants", $named)
    if ($switch) { break }
  }
  if (-not $switch) { throw "「応答不可」のスイッチが見つからない" }
  $toggle = $switch.GetCurrentPattern([System.Windows.Automation.TogglePattern]::Pattern)
  "「応答不可」: $($toggle.Current.ToggleState)"
  if ($toggle.Current.ToggleState -eq "On") { $toggle.Toggle(); Start-Sleep 1 }
  if ($toggle.Current.ToggleState -ne "Off") { throw "「応答不可」を切れない" }
  "「応答不可」を切った"
  Get-Process SystemSettings -ErrorAction SilentlyContinue | Stop-Process
}

if ($Japanese) {
  $clock = [Diagnostics.Stopwatch]::StartNew()
  # 言語パック全体（Install-Language）は要らない。入力方式は「基本の入力」に入っている。
  $added = Add-WindowsCapability -Online -Name "Language.Basic~~~ja-JP~0.0.1.0"
  "日本語の基本の入力を足した（$([int]$clock.Elapsed.TotalSeconds) 秒・再起動が要るか: $($added.RestartNeeded)）"
  Set-WinUserLanguageList -LanguageList (New-WinUserLanguageList ja-JP) -Force
  $list = Get-WinUserLanguageList
  "入力の方式: $($list.InputMethodTips)"
  if ("$($list.InputMethodTips)" -notmatch "03B5835F-F03C-411B-9CE2-AA23E1171E36") { throw "Microsoft IME が選ばれていない" }
  if (-not (Get-Process ctfmon -ErrorAction SilentlyContinue)) { Start-Process ctfmon.exe }
  "日本語入力の準備ができた"
}
