"""1 つのアプリの中で、同梱画面を開いてつなぎ直す（閉じる）のを繰り返す（一時的なもの）。"""
import runpy, sys, os
sys.argv = ["launch.py", sys.argv[1], "0", "1"]
g = runpy.run_path("tmp-soak/launch.py")
import json, pathlib, subprocess, tempfile, threading, time
exe = sys.argv[1]; lock = threading.Lock(); done = 0; crashes = []
end = time.time() + 14 * 60
def worker(i):
    global done
    while time.time() < end:
        d = pathlib.Path(tempfile.mkdtemp(prefix=f"cycle-{i}-")); n = 0
        (d / "settings.json").write_text(json.dumps({"address": f"http://127.0.0.1:{g['shiki'].server_port}"}))
        p = subprocess.Popen([exe], env={**os.environ, "SHIKI_DESKTOP_E2E_DIR": str(d), "NO_PROXY": "127.0.0.1"}, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        def cmd(c):
            nonlocal n; n += 1
            (d / "c.partial").write_text(json.dumps(c)); (d / "c.partial").rename(d / f"command-{n}.json")
            r = d / f"result-{n}.json"; t = time.time()
            while time.time() - t < 20:
                if p.poll() is not None: raise EOFError
                if r.exists(): return json.loads(r.read_text())
                time.sleep(0.01)
            raise TimeoutError
        def until(f):
            t = time.time()
            while not f():
                if time.time() - t > 20: raise TimeoutError
                time.sleep(0.02)
        try:
            until(lambda: list(cmd("windows")["value"]) == ["web"])
            while time.time() < end:
                cmd({"menu": {"id": "change-address"}})
                until(lambda: cmd({"eval": {"window": "setup", "js": "document.getElementById('form')?.hidden === false"}}).get("value") is True)
                cmd({"eval": {"window": "setup", "js": "document.querySelector('[type=submit]').click(); 1"}})
                until(lambda: list(cmd("windows")["value"]) == ["web"])
                with lock: done += 1
        except EOFError:
            with lock: crashes.append((p.returncode, n))
        except TimeoutError:
            with lock: crashes.append(("timeout", n))
        p.kill(); p.wait()
ts = [threading.Thread(target=worker, args=(i,)) for i in range(3)]
[t.start() for t in ts]; [t.join() for t in ts]
print(f"RESULT {os.environ['VARIANT']} cycle: {len(crashes)}/{done} 落ちた {crashes[:12]}")
