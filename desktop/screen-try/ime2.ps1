. $PSScriptRoot/lib.ps1
& $PSScriptRoot/../app/tests/windows_screen/setup.ps1 -Japanese
Add-Type @'
using System; using System.Runtime.InteropServices;
public static class I {
  [DllImport("imm32.dll")] public static extern IntPtr ImmGetDefaultIMEWnd(IntPtr h);
  [DllImport("user32.dll")] public static extern IntPtr SendMessage(IntPtr h, uint m, IntPtr w, IntPtr l);
  public static string Mode(){ var w=ImmGetDefaultIMEWnd(W.GetForegroundWindow()); return "imewnd "+w+" open "+SendMessage(w,0x283,(IntPtr)5,IntPtr.Zero)+" conv "+SendMessage(w,0x283,(IntPtr)1,IntPtr.Zero)+" sentence "+SendMessage(w,0x283,(IntPtr)3,IntPtr.Zero); }
  public static void Set(int what,int v){ SendMessage(ImmGetDefaultIMEWnd(W.GetForegroundWindow()),0x283,(IntPtr)what,(IntPtr)v); }
}
'@
(New-Object -ComObject Shell.Application).MinimizeAll(); Start-Sleep 1
$edge="${env:ProgramFiles(x86)}\Microsoft\Edge\Application\msedge.exe"
function T($s){ foreach($c in $s.ToUpper().ToCharArray()){ [W]::Key([byte]$c) }; Start-Sleep -Milliseconds 800 }
function Attempt($name, [scriptblock]$on) {
  "=== $name"
  Start-Process $edge "--app=file:///$($PSScriptRoot -replace '\\','/')/page.html --user-data-dir=$PWD\prof-$name --no-first-run --window-size=900,650 --window-position=50,50"
  Start-Sleep 8
  "before: " + [I]::Mode(); & $on; Start-Sleep 1; "after: " + [I]::Mode()
  T "kyounotenki"; Shot "$name-1typed"; "typed: " + [I]::Mode()
  [W]::Key(0x20); Start-Sleep 1; [W]::Key(0x20); Start-Sleep 2; Shot "$name-2cand"; Info cand
  [W]::Key(0x0D); Start-Sleep 1; Shot "$name-3enter"
  Get-Process msedge -ea 0 | ? { $_.MainWindowTitle -eq 't' } | % { $_.CloseMainWindow() | Out-Null }; Start-Sleep 2
}
Attempt sentence8 { [W]::Key(0x16); Start-Sleep 1; [I]::Set(4, 8) }
Attempt hiragana { [W]::Key(0xF2) }
Attempt kanji { [W]::Key(0x19) }
Attempt imeon { [W]::Key(0x16) }
Get-ItemProperty "HKCU:\Software\Microsoft\IME\15.0\IMEJP\MSIME" -ea 0 | fl
