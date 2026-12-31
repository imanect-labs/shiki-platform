. $PSScriptRoot/lib.ps1
Get-ComputerInfo OsName,OsVersion,WindowsVersion,OsLanguage | Format-List
"user $(whoami) session $((Get-Process -Id $PID).SessionId)"; query session
Get-Process explorer,ShellExperienceHost,StartMenuExperienceHost,ctfmon,svchost -ea 0 | group Name,SessionId | ft Name,Count
Get-Service WpnService, "WpnUserService*", TabletInputService, TextInputManagementService -ea 0 | ft Name,Status,StartType
Get-ItemProperty HKCU:\Software\Microsoft\Windows\CurrentVersion\PushNotifications, HKLM:\SOFTWARE\Policies\Microsoft\Windows\Explorer, HKCU:\Software\Policies\Microsoft\Windows\Explorer -ea 0 | fl
Info start; Shot start
@'
[void][Windows.UI.Notifications.ToastNotificationManager, Windows.UI.Notifications, ContentType=WindowsRuntime]
[void][Windows.Data.Xml.Dom.XmlDocument, Windows.Data.Xml.Dom, ContentType=WindowsRuntime]
$id='{1AC14E77-02E7-4E5D-B744-2EB1AE5198B7}\WindowsPowerShell\v1.0\powershell.exe'
$x=New-Object Windows.Data.Xml.Dom.XmlDocument
$x.LoadXml('<toast duration="long"><visual><binding template="ToastGeneric"><text>Shiki</text><text>承認待ちが 1 件あります</text></binding></visual></toast>')
$n=[Windows.UI.Notifications.ToastNotificationManager]::CreateToastNotifier($id)
"setting before: $($n.Setting)"
$n.Show([Windows.UI.Notifications.ToastNotification]::new($x))
"setting after: $($n.Setting)"
Start-Sleep 2
"history: " + [Windows.UI.Notifications.ToastNotificationManager]::History.GetHistory($id).Count
'@ | Set-Content -Encoding utf8BOM t.ps1
powershell -NoProfile -File t.ps1
Shot toast2; Start-Sleep 3; Shot toast5; Info toast
if (-not (Get-Process explorer -ea 0)) { "starting explorer"; Start-Process explorer; Start-Sleep 15; Shot explorer; powershell -NoProfile -File t.ps1; Shot toast-explorer2; Start-Sleep 3; Shot toast-explorer5; Info after }
Get-WinEvent -LogName Microsoft-Windows-PushNotification-Platform/Operational -MaxEvents 25 -ea 0 | fl TimeCreated,Id,Message
