# Test machines only: set the display scale (100, 125, 150, ...) of the first active display.
# Windows has no public API for this, so it uses the same request as the Settings app.
param([int]$Percent = 150)
Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
public static class Scale {
  [DllImport("user32.dll")] static extern int GetDisplayConfigBufferSizes(uint flags, out uint paths, out uint modes);
  [DllImport("user32.dll")] static extern int QueryDisplayConfig(uint flags, ref uint paths, byte[] path, ref uint modes, byte[] mode, IntPtr topology);
  [DllImport("user32.dll")] static extern int DisplayConfigGetDeviceInfo(int[] request);
  [DllImport("user32.dll")] static extern int DisplayConfigSetDeviceInfo(int[] request);
  [DllImport("user32.dll", CharSet = CharSet.Unicode)] static extern int ChangeDisplaySettingsW(byte[] mode, uint flags);
  // Large scales are only offered on large screens.
  public static int Enlarge() {
    byte[] mode = new byte[220];
    BitConverter.GetBytes((short)220).CopyTo(mode, 68);
    BitConverter.GetBytes(0x180000).CopyTo(mode, 72);
    BitConverter.GetBytes(1920).CopyTo(mode, 172);
    BitConverter.GetBytes(1080).CopyTo(mode, 176);
    return ChangeDisplaySettingsW(mode, 0);
  }
  public static string Set(int percent) {
    uint paths, modes;
    int error = GetDisplayConfigBufferSizes(2, out paths, out modes);
    if (error != 0) return "sizes " + error;
    byte[] path = new byte[72 * paths], mode = new byte[64 * modes];
    error = QueryDisplayConfig(2, ref paths, path, ref modes, mode, IntPtr.Zero);
    if (error != 0) return "query " + error;
    int low = BitConverter.ToInt32(path, 0), high = BitConverter.ToInt32(path, 4), id = BitConverter.ToInt32(path, 8);
    int[] get = { -3, 32, low, high, id, 0, 0, 0 };
    error = DisplayConfigGetDeviceInfo(get);
    if (error != 0) return "get " + error;
    int[] steps = { 100, 125, 150, 175, 200, 225, 250, 300, 350 };
    int[] set = { -4, 24, low, high, id, Array.IndexOf(steps, percent) + get[5] };
    error = DisplayConfigSetDeviceInfo(set);
    return "min " + get[5] + " now " + get[6] + " max " + get[7] + " set " + set[5] + " error " + error;
  }
}
'@
"resize $([Scale]::Enlarge())"
Start-Sleep 3
[Scale]::Set($Percent)
