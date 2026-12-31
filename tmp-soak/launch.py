"""何度も起動して、異常終了の回数を数える（一時的なもの）。使い方: launch.py <exe> <回数> <同時>"""
import concurrent.futures as cf, glob, http.server, json, os, pathlib, subprocess, sys, tempfile, threading, time
exe, total, width = sys.argv[1], int(sys.argv[2]), int(sys.argv[3])
seen = set()
class Login(http.server.BaseHTTPRequestHandler):
    def log_message(self, *a): pass
    def do_GET(self): self.send_response(200); self.end_headers()
class Shiki(Login):
    def do_GET(self):
        if self.path == "/auth/login":
            self.send_response(302); self.send_header("Location", f"http://127.0.0.1:{login.server_port}/realms/shiki/protocol/openid-connect/auth?response_type=code&redirect_uri=http://127.0.0.1:{shiki.server_port}/auth/callback"); self.end_headers(); return
        if "User-Agent" in self.headers: seen.add(self.client_address)
        self.send_response(200); self.send_header("Content-Type", "text/html"); self.end_headers(); self.wfile.write(b"<h1>ok</h1>")
login = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Login)
shiki = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Shiki)
for s in (login, shiki): threading.Thread(target=s.serve_forever, daemon=True).start()
def once(i):
    d = pathlib.Path(tempfile.mkdtemp(prefix=f"launch-{i}-"))
    (d / "settings.json").write_text(json.dumps({"address": f"http://127.0.0.1:{shiki.server_port}"}))
    p = subprocess.Popen([exe], env={**os.environ, "SHIKI_DESKTOP_E2E_DIR": str(d), "NO_PROXY": "127.0.0.1"}, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    start = time.time()
    while time.time() - start < 5:
        if p.poll() is not None: return p.returncode, round(time.time() - start, 2)
        time.sleep(0.02)
    p.kill(); p.wait(); return None, None
with cf.ThreadPoolExecutor(width) as pool: results = list(pool.map(once, range(total)))
bad = [r for r in results if r[0] is not None]
print(f"RESULT {os.environ.get('VARIANT')}: {len(bad)}/{total} 落ちた {bad[:12]} 画面の要求 {len(seen)}")
