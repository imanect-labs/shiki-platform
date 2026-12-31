# tests/windows_screen のために、使い捨ての Windows を整える。手元の PC では動かさない。
#   -Notifications: 「応答不可」を、設定の画面のスイッチで切る（最初からオンで、通知が画面に出ない）。
#   -Japanese:      日本語と Microsoft IME を入れ、入力の方式をそれだけにする。
# 保護の機能（Defender・SmartScreen・証明書の検査）には触らない。
param([switch] $Notifications, [switch] $Japanese)
$ErrorActionPreference = "Stop"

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
