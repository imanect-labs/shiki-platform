// 描画の検査で使う共通の値。アプリと同じ CSP を tauri.conf.json から読む。
import { readFileSync } from "node:fs";
import { extname, join, normalize } from "node:path";
import { fileURLToPath } from "node:url";

export const UI = fileURLToPath(new URL("../ui/", import.meta.url));
export const CSP = JSON.parse(readFileSync(new URL("../tauri.conf.json", import.meta.url), "utf8")).app.security.csp;
const TYPES = { ".html": "text/html", ".js": "text/javascript", ".css": "text/css", ".svg": "image/svg+xml" };

export function file(pathname) {
  const target = join(UI, normalize(decodeURIComponent(pathname)));
  if (!target.startsWith(UI)) throw new Error(pathname);
  return {
    body: readFileSync(target),
    headers: {
      "content-type": `${TYPES[extname(target)] ?? "application/octet-stream"}; charset=utf-8`,
      "content-security-policy": CSP,
    },
  };
}
