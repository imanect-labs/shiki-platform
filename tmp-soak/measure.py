"""隠してから指定の分数の後の、メモリと 1 分平均の CPU を測る（一時的なもの。PR には入れない）。"""
import json, os, pathlib, platform, re, subprocess, sys, time
exe, minutes = sys.argv[1], float(sys.argv[2])
WIN = platform.system() == "Windows"
d = pathlib.Path(os.environ.get("RUNNER_TEMP", "/tmp")) / f"soak-{os.getpid()}"
d.mkdir(parents=True)
(d / "settings.json").write_text(json.dumps({"address": "http://127.0.0.1:3000"}))
if WIN:
    import psutil

def webviews():
    if WIN:
        return {p.pid for p in psutil.process_iter(["name"]) if p.info["name"] == "msedgewebview2.exe"}
    out = subprocess.run(["ps", "-axo", "pid=,comm="], capture_output=True, text=True).stdout
    return {int(l.split()[0]) for l in out.splitlines() if "WebKit" in l}

n = 0
def cmd(c):
    global n
    n += 1
    (d / "c.partial").write_text(json.dumps(c))
    (d / "c.partial").rename(d / f"command-{n}.json")
    r = d / f"result-{n}.json"
    for _ in range(1200):
        if r.exists():
            return json.loads(r.read_text())
        time.sleep(0.1)
    raise SystemExit("答えが無い")

def memory(pids):
    total, each = 0, {}
    for pid in pids:
        if WIN:
            v = psutil.Process(pid).memory_info().private
        else:
            out = subprocess.run(["footprint", "-p", str(pid), "-f", "bytes"], capture_output=True, text=True)
            m = re.search(r"phys_footprint:\s*(\d+)", out.stdout) or re.search(r"Footprint:\s*(\d+)", out.stdout)
            if not m:
                print("footprint が読めない:", out.stdout[:500], out.stderr[:500]); continue
            v = int(m.group(1))
        each[pid] = round(v / 2**20, 1); total += v
    return round(total / 2**20, 1), each

def cpu(pids):
    """プロセスごとの CPU の秒数。途中で終わったものは入れない（WebKit は先回りして作ったプロセスを後で終わらせる）。"""
    each = {}
    for pid in pids:
        try:
            if WIN:
                c = psutil.Process(pid).cpu_times(); each[pid] = c.user + c.system
            else:
                v = 0.0
                for part in subprocess.run(["ps", "-o", "time=", "-p", str(pid)], capture_output=True, text=True).stdout.strip().split(":"):
                    v = v * 60 + float(part)
                each[pid] = v
        except Exception:
            pass
    return each

before = webviews()
app = subprocess.Popen([exe], env={**os.environ, "SHIKI_DESKTOP_E2E_DIR": str(d), "NO_PROXY": "127.0.0.1"})
def report(what):
    pids = [app.pid, *sorted(webviews() - before)]
    a, t = cpu(pids), time.time()
    time.sleep(60)
    b, u = cpu(pids), time.time()
    pids = [p for p in pids if p in a and p in b]
    used = sum(b[p] - a[p] for p in pids)
    total, each = memory(pids)
    line = f"{what}: メモリ {total} MiB / CPU {used/(u-t)*100:.2f}%（1 コア＝100%） / {len(pids)} プロセス {each}"
    print(line, flush=True)
    s = os.environ.get("GITHUB_STEP_SUMMARY")
    if s: open(s, "a", encoding="utf-8").write(line + "\n\n")
for _ in range(120):
    w = cmd("windows")["value"]
    if "web" in w and w["web"].startswith("http://127.0.0.1:3000") and "setup" not in w: break
    time.sleep(1)
print(w)
cmd({"eval": {"window": "web", "js": "document.cookie='shiki_csrf=y';location.href='/auth/login';1"}})
time.sleep(30)
print(cmd("windows"), cmd({"eval": {"window": "web", "js": "location.pathname+' '+document.body.innerText.slice(0,300)"}}), flush=True)
report("出している間")
cmd({"close": {"window": "web"}}); time.sleep(2)
print(cmd({"look": {"window": "web"}}))
report("隠した直後")
time.sleep(max(0, minutes * 60 - 65))
report(f"隠して {minutes:g} 分後")
print(cmd({"menu": {"id": "open"}})); time.sleep(5)
print(cmd({"look": {"window": "web"}}), cmd({"eval": {"window": "web", "js": "location.pathname+' '+document.visibilityState"}}))
cmd({"menu": {"id": "quit"}}); app.wait(60); time.sleep(5)
print("残った WebView:", webviews() - before)
