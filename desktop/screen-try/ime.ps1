. $PSScriptRoot/lib.ps1
Get-WinUserLanguageList | ft LanguageTag,InputMethodTips
Get-WindowsCapability -Online -Name "Language*ja-JP*" | ft Name,State
$sw=[Diagnostics.Stopwatch]::StartNew()
try { Install-Language ja-JP -ErrorAction Stop | ft } catch { "Install-Language failed: $_"
  try { Add-WindowsCapability -Online -Name "Language.Basic~~~ja-JP~0.0.1.0" -ErrorAction Stop | fl } catch { "Add-WindowsCapability failed: $_" } }
"install took $($sw.Elapsed)"
Get-WindowsCapability -Online -Name "Language*ja-JP*" | ft Name,State
"reboot pending: " + (Test-Path 'HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\Component Based Servicing\RebootPending')
Get-ChildItem C:\Windows\System32\IME\IMEJP -ea 0 | ft Name,Length
$l = New-WinUserLanguageList ja-JP
"tips: $($l[0].InputMethodTips)"
Set-WinUserLanguageList $l -Force
Get-WinUserLanguageList | ft LanguageTag,InputMethodTips
Get-Process ctfmon,TextInputHost,explorer -ea 0 | ft Name,Id,SessionId
if (-not (Get-Process ctfmon -ea 0)) { "start ctfmon"; Start-Process ctfmon.exe; Start-Sleep 3 }
$edge="${env:ProgramFiles(x86)}\Microsoft\Edge\Application\msedge.exe"
Start-Process $edge "--app=file:///$($PSScriptRoot -replace '\\','/')/page.html --user-data-dir=$PWD\prof --no-first-run --window-size=900,650 --window-position=50,50"
Start-Sleep 12; Info edge; Shot edge
function Click($x,$y){ [W]::SetCursorPos($x,$y)|Out-Null; [W]::mouse_event(2,0,0,0,[UIntPtr]::Zero); [W]::mouse_event(4,0,0,0,[UIntPtr]::Zero); Start-Sleep 1 }
Click 200 180
function T($s){ foreach($c in $s.ToUpper().ToCharArray()){ [W]::Key([byte]$c) }; Start-Sleep -Milliseconds 800 }
T "abc"; Shot plain
[W]::Key(0x16); Start-Sleep 1; T "kyounotenki"; Shot ime-on; Info typed
[W]::Key(0x20); Start-Sleep 1; [W]::Key(0x20); Start-Sleep 1; Shot candidates; Info candidates
[W]::Key(0x0D); Start-Sleep 1; Shot committed
[W]::Key(0xF3); Start-Sleep 1; T "nihongo"; Shot kanji-key; Info end
Get-Process ctfmon,TextInputHost -ea 0 | ft Name,Id
