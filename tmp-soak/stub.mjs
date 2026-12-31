// 計測用の代役の API。空の一覧だけを返す（一時的なもの。PR には入れない）。
import { createServer } from "node:http";
const web = "http://127.0.0.1:3000";
const login = "http://127.0.0.1:8081";
createServer((req, res) => {
  const url = new URL(req.url, "http://x");
  const send = (status, headers, body = "") => { res.writeHead(status, headers); res.end(body); };
  if (url.pathname === "/auth/login")
    return send(302, { location: `${login}/realms/shiki/protocol/openid-connect/auth?response_type=code&redirect_uri=${web}/auth/callback` });
  if (url.pathname === "/auth/callback")
    return send(302, { location: `${web}/`, "set-cookie": ["shiki_session=x; Path=/; HttpOnly", "shiki_csrf=y; Path=/"] });
  const json = (value) => send(200, { "content-type": "application/json" }, JSON.stringify(value));
  console.log(req.method, url.pathname);
  if (url.pathname.endsWith("/me")) return json({ id: "u1", email: "user@example.com", roles: [], org: "o", tenant_id: "t", is_admin: false, can_view_audit: false });
  if (url.pathname.endsWith("/workflow-runs")) return json({ window_hours: 24, succeeded: 0, failed: 0, recent_failures: [] });
  if (url.pathname.endsWith("/count")) return json({ count: 0, more: false });
  json({ items: [], next_cursor: null });
}).listen(8080, "127.0.0.1");
createServer((req, res) => {
  const to = new URL(req.url, login).searchParams.get("redirect_uri");
  res.writeHead(302, { location: `${to}?code=1` });
  res.end();
}).listen(8081, "127.0.0.1");
