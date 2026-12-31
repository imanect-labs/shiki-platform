. $PSScriptRoot/lib.ps1
Add-Type -AssemblyName UIAutomationClient, UIAutomationTypes
$A=[System.Windows.Automation.AutomationElement]; $TS=[System.Windows.Automation.TreeScope]; $any=[System.Windows.Automation.Condition]::TrueCondition
(New-Object -ComObject Shell.Application).MinimizeAll(); Start-Sleep 2; Shot min
function Dump($root,$max=150){ $n=0; foreach($e in $root.FindAll($TS::Descendants,$any)){ if($n++ -ge $max){break}; $c=$e.Current; "{0} | {1} | {2} | {3}" -f $c.ControlType.ProgrammaticName,$c.Name,$c.AutomationId,$c.BoundingRectangle } }
function Toast(){ & powershell -NoProfile -File t.ps1 }
$src = Get-Content $PSScriptRoot/toast.ps1 -Raw
$src -match "(?s)@'\r?\n(.*?)\r?\n'@" | Out-Null; $Matches[1] | Set-Content -Encoding utf8BOM t.ps1
Start-Process ms-settings:notifications; Start-Sleep 8; Shot settings
$w=$A::RootElement.FindAll($TS::Children,$any) | ? { $_.Current.Name -match 'Settings' }
foreach($x in $w){ "window $($x.Current.Name)"; Dump $x }
$cond=New-Object System.Windows.Automation.PropertyCondition($A::NameProperty,'Do not disturb')
foreach($x in $w){ foreach($e in $x.FindAll($TS::Descendants,$cond)){ $p=$null
  if($e.TryGetCurrentPattern([System.Windows.Automation.TogglePattern]::Pattern,[ref]$p)){ "toggle state $($p.Current.ToggleState)"; if($p.Current.ToggleState -eq 'On'){ $p.Toggle(); Start-Sleep 1; "now $($p.Current.ToggleState)" } } } }
Start-Sleep 1; Shot settings-after
(New-Object -ComObject Shell.Application).MinimizeAll(); Start-Sleep 1
Toast; Shot toast2; Start-Sleep 1
"--- children"; $A::RootElement.FindAll($TS::Children,$any) | % { "$($_.Current.ClassName) | $($_.Current.Name) | $($_.Current.BoundingRectangle)" }
foreach($x in ($A::RootElement.FindAll($TS::Children,$any) | ? { $_.Current.Name -match 'notification' })){ Dump $x }
Info toast
Start-Sleep 6
# 通知の一覧（Win+N）
[W]::keybd_event(0x5B,0,0,[UIntPtr]::Zero); [W]::Key(0x4E); [W]::keybd_event(0x5B,0,2,[UIntPtr]::Zero); Start-Sleep 3; Shot center
foreach($x in ($A::RootElement.FindAll($TS::Children,$any) | ? { $_.Current.Name -match 'otification' })){ "win $($x.Current.Name)"; Dump $x }
