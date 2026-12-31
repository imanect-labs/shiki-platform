"""両方の OS で画面を撮る（一時的なもの）。"""
import json, os, pathlib, platform, subprocess, sys, time
exe = sys.argv[1]; WIN = platform.system() == "Windows"
d = pathlib.Path(os.environ["RUNNER_TEMP"]) / "shots-app"; d.mkdir()
out = pathlib.Path("shots"); out.mkdir()
(d / "settings.json").write_text(json.dumps({"address": "http://127.0.0.1:3000"}))
def shot(name):
    f = str(out / f"{name}.png")
    if WIN:
        ps = ("Add-Type -AssemblyName System.Windows.Forms,System.Drawing;$b=[Windows.Forms.Screen]::PrimaryScreen.Bounds;"
              "$i=New-Object Drawing.Bitmap $b.Width,$b.Height;[Drawing.Graphics]::FromImage($i).CopyFromScreen(0,0,0,0,$i.Size);$i.Save('%s')" % f)
        subprocess.run(["powershell", "-NoProfile", "-Command", ps])
    else:
        subprocess.run(["screencapture", "-x", f])
n = 0
def cmd(c, wait=True):
    global n; n += 1
    (d / "c.partial").write_text(json.dumps(c)); (d / "c.partial").rename(d / f"command-{n}.json")
    r = d / f"result-{n}.json"
    for _ in range(600 if wait else 0):
        if r.exists(): return json.loads(r.read_text())
        time.sleep(0.1)
def theme(dark):
    if WIN:
        for k in ("AppsUseLightTheme", "SystemUsesLightTheme"):
            subprocess.run(["reg", "add", r"HKCU\Software\Microsoft\Windows\CurrentVersion\Themes\Personalize", "/v", k, "/t", "REG_DWORD", "/d", "0" if dark else "1", "/f"])
        subprocess.run(["powershell", "-Command", "Stop-Process -Name explorer -Force"]); time.sleep(8)
    else:
        subprocess.run(["osascript", "-e", f'tell app "System Events" to tell appearance preferences to set dark mode to {str(dark).lower()}']); time.sleep(3)
if WIN:
    subprocess.run(["reg", "add", r"HKCU\Software\Microsoft\Windows\CurrentVersion\Explorer", "/v", "EnableAutoTray", "/t", "REG_DWORD", "/d", "0", "/f"])
theme(False)
subprocess.Popen([exe], env={**os.environ, "SHIKI_DESKTOP_E2E_DIR": str(d), "NO_PROXY": "127.0.0.1"})
time.sleep(20); print(cmd("windows")); shot("1-open-light")
cmd({"eval": {"window": "web", "js": "location.href='/auth/login';1"}}); time.sleep(15); shot("2-home-light")
cmd({"close": {"window": "web"}}); time.sleep(3); shot("3-hidden-light")
cmd("tray_menu", wait=False); time.sleep(4); shot("4-menu-light")
if WIN: subprocess.run(["powershell", "-Command", "Add-Type -AssemblyName System.Windows.Forms;[System.Windows.Forms.SendKeys]::SendWait('{ESC}')"])
else: subprocess.run(["osascript", "-e", 'tell app "System Events" to key code 53'])
time.sleep(2); theme(True); shot("5-hidden-dark")
subprocess.run([exe], env={**os.environ, "SHIKI_DESKTOP_E2E_DIR": str(d)}, timeout=60); time.sleep(4); shot("6-reopened-dark")
