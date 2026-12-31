Add-Type -AssemblyName System.Drawing, System.Windows.Forms
Add-Type @'
using System; using System.Runtime.InteropServices; using System.Text;
public static class W {
  [DllImport("user32.dll")] public static extern bool SetProcessDPIAware();
  [DllImport("user32.dll")] public static extern IntPtr GetForegroundWindow();
  [DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr h);
  [DllImport("user32.dll",CharSet=CharSet.Unicode)] public static extern int GetWindowText(IntPtr h, StringBuilder s, int n);
  [DllImport("user32.dll",CharSet=CharSet.Unicode)] public static extern int GetClassName(IntPtr h, StringBuilder s, int n);
  [DllImport("user32.dll")] public static extern IntPtr GetKeyboardLayout(uint t);
  [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr h, out uint p);
  [DllImport("user32.dll")] public static extern void keybd_event(byte vk, byte scan, uint flags, UIntPtr x);
  [DllImport("user32.dll")] public static extern uint MapVirtualKey(uint c, uint t);
  [DllImport("user32.dll")] public static extern bool SetCursorPos(int x, int y);
  [DllImport("user32.dll")] public static extern void mouse_event(uint f, uint x, uint y, uint d, UIntPtr e);
  public delegate bool P(IntPtr h, IntPtr l);
  [DllImport("user32.dll")] public static extern bool EnumWindows(P p, IntPtr l);
  [DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr h);
  public struct R { public int l,t,r,b; }
  [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr h, out R r);
  public static string D(IntPtr h){ var a=new StringBuilder(256); var b=new StringBuilder(256); GetWindowText(h,a,256); GetClassName(h,b,256); uint p; uint t=GetWindowThreadProcessId(h,out p); R r; GetWindowRect(h,out r); return b+" | "+a+" | pid "+p+" | hkl "+GetKeyboardLayout(t).ToString("x")+" | "+r.l+","+r.t+","+r.r+","+r.b; }
  public static void Key(byte vk){ byte s=(byte)MapVirtualKey(vk,0); keybd_event(vk,s,0,UIntPtr.Zero); System.Threading.Thread.Sleep(40); keybd_event(vk,s,2,UIntPtr.Zero); System.Threading.Thread.Sleep(80); }
  public static string All(){ var o=new StringBuilder(); EnumWindows((h,l)=>{ if(IsWindowVisible(h)) o.AppendLine(D(h)); return true; }, IntPtr.Zero); return o.ToString(); }
}
'@
[W]::SetProcessDPIAware() | Out-Null
New-Item -ItemType Directory -Force out | Out-Null
function Shot($name) {
  $b = [System.Windows.Forms.SystemInformation]::VirtualScreen
  $bmp = New-Object System.Drawing.Bitmap $b.Width, $b.Height
  $g = [System.Drawing.Graphics]::FromImage($bmp)
  try { $g.CopyFromScreen($b.Left, $b.Top, 0, 0, $bmp.Size) } catch { "Shot failed: $_" }
  $bmp.Save("$PWD/out/$name.png"); "shot $name $($b.Width)x$($b.Height)"
}
function Info($t) { "--- $t"; "fg: " + [W]::D([W]::GetForegroundWindow()); [W]::All() }
