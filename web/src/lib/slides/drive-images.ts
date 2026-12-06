/// スライドの画像（ドライブのファイルを参照する `<img data-shiki-node="…">`）の解決（#1605）。
///
/// スライドの HTML には画像の中身を入れず、ドライブのファイルの id だけを持つ（`src` は保存しない）。
/// 描く側が**閲覧者本人の権限で**読み込み（`downloadUrl` は本人のセッション経由で ReBAC の read を確かめる）、
/// data URL にして差し込む。読めない人（共有されていない・消された）には画像の代わりの印を出し、
/// ファイル名も中身も見せない。
///
/// 描画面（閲覧の srcdoc・エディタの砂箱・pptx / PDF の書き出し）はどれも CSP で `img-src data: blob:` に
/// 絞っていて外の URL を読めないので、読み込みはアプリのオリジン（この親）で行い、data URL を渡す。
/// 読んだ中身は MIME を先頭のバイトで確かめる（サーバの Content-Type は信じない）。大きい画像は長辺を
/// 縮めてから渡す（スライドに 1920px を超える解像度は要らない・メッセージと pptx を軽くする）。

import * as React from "react";

import type { SlideData } from "@/lib/slides-api";
import { downloadUrl } from "@/lib/storage";
import { storageScopeGeneration } from "@/lib/user-storage";

/// 画像がドライブのどのファイルかを持つ属性（サーバのサニタイザ・DOMPurify とも残す）。
export const DRIVE_IMAGE_ATTR = "data-shiki-node";

const UUID = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i;

/// ドライブのファイルの id として受け付ける形か。
export function isDriveImageId(v: unknown): v is string {
  return typeof v === "string" && UUID.test(v);
}

/// 読み込むファイルの大きさの上限（これより大きい画像はスライドに貼らない）。
const MAX_FETCH_BYTES = 25 * 1024 * 1024;
/// 縮めずにそのまま渡す上限（GIF のアニメーションや PNG の画質を保つ）。
const KEEP_BYTES = 1_500_000;
/// スライドに渡す画像の長辺（16:9 の 1280×720 を 1.5 倍で描いても粗くならない大きさ）。
const MAX_EDGE = 1920;
/// SVG の上限（縮められないので、そのままの大きさで抑える）。
const MAX_SVG_BYTES = 2_000_000;
/// 覚えておく画像の数（data URL は 1 枚数百 KB になるので、多すぎる分は古い順に捨てる）。
const MAX_ENTRIES = 64;
/// 読めなかった画像を読み直すまでの間（一時的な失敗のまま固まらないように）。
const RETRY_MS = 30_000;
/// 同時に読み込む数。
const CONCURRENCY = 4;

type Entry =
  | { state: "loading" }
  | { state: "ok"; url: string }
  | { state: "error"; at: number };

const cache = new Map<string, Entry>();
const listeners = new Set<() => void>();
let generation = -1;
let version = 0;
let active = 0;
const queue: string[] = [];

function notify() {
  version += 1;
  for (const l of listeners) l();
}

/// ログインし直したら（別の人・別の組織になり得る）前の人が読めた画像を出さない。
function checkScope() {
  const g = storageScopeGeneration();
  if (g === generation) return;
  generation = g;
  cache.clear();
  queue.length = 0;
}

/// 先頭のバイトから画像の MIME を決める。画像でなければ null。
export function sniffImageType(bytes: Uint8Array): string | null {
  const at = (i: number, ...v: number[]) => v.every((b, k) => bytes[i + k] === b);
  if (at(0, 0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a)) return "image/png";
  if (at(0, 0xff, 0xd8, 0xff)) return "image/jpeg";
  if (at(0, 0x47, 0x49, 0x46, 0x38)) return "image/gif";
  if (at(0, 0x52, 0x49, 0x46, 0x46) && at(8, 0x57, 0x45, 0x42, 0x50)) return "image/webp";
  // SVG は文字。先頭（BOM・XML 宣言・コメントの後）に <svg があるかで見る。
  const head = new TextDecoder("utf-8", { fatal: false }).decode(bytes.subarray(0, 2048));
  if (/^﻿?\s*(<\?xml[^>]*>\s*)?(<!--[\s\S]*?-->\s*)*(<!DOCTYPE svg[^>]*>\s*)?<svg[\s>]/i.test(head)) {
    return "image/svg+xml";
  }
  return null;
}

function blobToDataUrl(blob: Blob): Promise<string> {
  return new Promise((resolve, reject) => {
    const reader = new FileReader();
    reader.onload = () => (typeof reader.result === "string" ? resolve(reader.result) : reject(new Error("read")));
    reader.onerror = () => reject(reader.error ?? new Error("read"));
    reader.readAsDataURL(blob);
  });
}

/// 長辺を MAX_EDGE に縮めた画像を作る（写真は JPEG、透過があり得るものは PNG）。
async function downscale(blob: Blob, mime: string): Promise<Blob> {
  const bitmap = await createImageBitmap(blob);
  try {
    const { width, height } = bitmap;
    const keep = Math.max(width, height) <= MAX_EDGE && blob.size <= KEEP_BYTES && mime !== "image/webp";
    if (keep) return blob;
    const scale = Math.min(1, MAX_EDGE / Math.max(width, height));
    const w = Math.max(1, Math.round(width * scale));
    const h = Math.max(1, Math.round(height * scale));
    const canvas = document.createElement("canvas");
    canvas.width = w;
    canvas.height = h;
    const g = canvas.getContext("2d");
    if (!g) throw new Error("canvas");
    g.imageSmoothingQuality = "high";
    g.drawImage(bitmap, 0, 0, w, h);
    // pptx に入れられる形（PNG / JPEG）にする（WebP は PowerPoint の版によって開けない）。
    const type = mime === "image/jpeg" ? "image/jpeg" : "image/png";
    const out = await new Promise<Blob | null>((resolve) => canvas.toBlob(resolve, type, 0.9));
    if (!out) throw new Error("encode");
    return out;
  } finally {
    bitmap.close();
  }
}

/// 1 枚を閲覧者本人の権限で読み、data URL にする。読めない・画像でなければ例外。
async function fetchImage(id: string): Promise<string> {
  const { url } = await downloadUrl(id);
  // 署名付き URL は資格情報を要らない（cookie を付けて別のオリジンへ送らない）。
  const res = await fetch(url, { credentials: "omit", referrerPolicy: "no-referrer" });
  if (!res.ok) throw new Error(`HTTP ${res.status}`);
  const declared = Number(res.headers.get("content-length") ?? "0");
  if (declared > MAX_FETCH_BYTES) throw new Error("too large");
  const buffer = await res.arrayBuffer();
  if (buffer.byteLength === 0 || buffer.byteLength > MAX_FETCH_BYTES) throw new Error("size");
  const bytes = new Uint8Array(buffer);
  const mime = sniffImageType(bytes);
  if (!mime) throw new Error("not an image");
  const blob = new Blob([bytes], { type: mime });
  if (mime === "image/svg+xml") {
    if (blob.size > MAX_SVG_BYTES) throw new Error("svg too large");
    return blobToDataUrl(blob);
  }
  return blobToDataUrl(await downscale(blob, mime));
}

function pump() {
  while (active < CONCURRENCY && queue.length > 0) {
    const id = queue.shift() as string;
    const startedAt = generation;
    active += 1;
    fetchImage(id)
      .then(
        (url) => ({ state: "ok", url }) as Entry,
        () => ({ state: "error", at: Date.now() }) as Entry,
      )
      .then((entry) => {
        active -= 1;
        // 読んでいる間にログインし直していたら、前の人の結果は捨てる。
        if (startedAt === generation) {
          cache.delete(id);
          cache.set(id, entry);
          evict();
          notify();
        }
        pump();
      });
  }
}

function evict() {
  if (cache.size <= MAX_ENTRIES) return;
  for (const [id, entry] of cache) {
    if (cache.size <= MAX_ENTRIES) break;
    if (entry.state !== "loading") cache.delete(id);
  }
}

/// 画像を読み始める（読み込み済み・読み込み中なら何もしない。失敗は時間を置いて読み直す）。
function request(id: string) {
  checkScope();
  const entry = cache.get(id);
  if (entry && (entry.state !== "error" || Date.now() - entry.at < RETRY_MS)) return;
  cache.set(id, { state: "loading" });
  queue.push(id);
  pump();
}

/// HTML に出てくるドライブ参照の画像の id（重複なし・出てくる順）。
export function driveImageIds(html: string): string[] {
  if (!html.includes(DRIVE_IMAGE_ATTR)) return [];
  const out = new Set<string>();
  const re = /<img\b[^>]*?\bdata-shiki-node\s*=\s*["']?([0-9a-fA-F-]{36})/gi;
  for (let m = re.exec(html); m; m = re.exec(html)) {
    if (isDriveImageId(m[1])) out.add(m[1].toLowerCase());
  }
  return [...out];
}

/// 読み込み中・読めない画像の代わりに出す印（画像の大きさが分からないので 16:9 の枠）。
function placeholder(text: string, tone: "muted" | "warn"): string {
  const fg = tone === "warn" ? "#8a6d3b" : "#8b93a1";
  const svg =
    `<svg xmlns="http://www.w3.org/2000/svg" width="640" height="360" viewBox="0 0 640 360">` +
    `<rect width="640" height="360" fill="#eef0f4"/>` +
    `<g transform="translate(296 126)" fill="none" stroke="${fg}" stroke-width="3" stroke-linejoin="round">` +
    `<rect x="1.5" y="1.5" width="45" height="37" rx="5"/><circle cx="15" cy="14" r="4.5"/>` +
    `<path d="M3 34 17 22l9 8 7-6 12 10"/></g>` +
    `<text x="320" y="214" text-anchor="middle" font-family="system-ui, sans-serif" font-size="20" fill="${fg}">${text}</text>` +
    `</svg>`;
  return `data:image/svg+xml;charset=utf-8,${encodeURIComponent(svg)}`;
}

export const IMAGE_LOADING = placeholder("画像を読み込んでいます", "muted");
export const IMAGE_UNAVAILABLE = placeholder("この画像は表示できません", "warn");

/// 画像の今の表示（読めたら data URL、読み込み中・読めなければ代わりの印）。
function urlOf(id: string): string {
  const entry = cache.get(id);
  if (entry?.state === "ok") return entry.url;
  if (entry?.state === "error") return IMAGE_UNAVAILABLE;
  return IMAGE_LOADING;
}

/// id → 表示する data URL。HTML に出てくる画像をすべて含む。
export type DriveImageMap = Readonly<Record<string, string>>;

/// HTML の画像（ドライブ参照）に、表示する data URL を差し込む。参照の無い HTML はそのまま返す。
/// 呼ぶ前にサニタイズを済ませておくこと（ここは src を足すだけ）。
export function applyDriveImages(html: string, images: DriveImageMap): string {
  if (!html.includes(DRIVE_IMAGE_ATTR)) return html;
  const tpl = document.createElement("template");
  tpl.innerHTML = html;
  for (const img of tpl.content.querySelectorAll<HTMLImageElement>(`img[${DRIVE_IMAGE_ATTR}]`)) {
    const id = (img.getAttribute(DRIVE_IMAGE_ATTR) ?? "").toLowerCase();
    img.setAttribute("src", images[id] ?? IMAGE_UNAVAILABLE);
  }
  return tpl.innerHTML;
}

/// 保存する HTML から、ドライブ参照の画像に付いた src（差し込んだ data URL）を外す。
/// 付いていなければ文字列をそのまま返す（書き出しを作り直さない）。
export function stripDriveImageSrc(html: string): string {
  if (!/<img\b[^>]*\bdata-shiki-node\b[^>]*\bsrc\s*=|<img\b[^>]*\bsrc\s*=[^>]*\bdata-shiki-node\b/i.test(html)) {
    return html;
  }
  const tpl = document.createElement("template");
  tpl.innerHTML = html;
  for (const img of tpl.content.querySelectorAll(`img[${DRIVE_IMAGE_ATTR}]`)) img.removeAttribute("src");
  return tpl.innerHTML;
}

function snapshot(ids: readonly string[]): DriveImageMap {
  const out: Record<string, string> = {};
  for (const id of ids) out[id] = urlOf(id);
  return out;
}

/// 書き出し（pptx・PDF）用: HTML の画像をすべて読み終えてから、data URL を差し込んだ HTML を返す。
/// 読めない画像は代わりの印になる（閲覧者が読めない画像は書き出しにも入らない）。
export async function resolveDriveImages(htmls: readonly string[]): Promise<DriveImageMap> {
  checkScope();
  const ids = [...new Set(htmls.flatMap(driveImageIds))];
  if (ids.length === 0) return {};
  for (const id of ids) request(id);
  await new Promise<void>((resolve) => {
    const check = () => {
      if (ids.every((id) => cache.get(id)?.state !== "loading")) {
        listeners.delete(check);
        resolve();
      }
    };
    listeners.add(check);
    check();
  });
  return snapshot(ids);
}

/// 書き出す前に、スライドの画像を読み込んで差し込む（書き出しの砂箱は API に届かない）。
/// 差し込んだ HTML は書き出しの砂箱がサニタイズする。
export async function withDriveImages(slides: readonly SlideData[]): Promise<SlideData[]> {
  const images = await resolveDriveImages(slides.map((s) => s.html));
  return slides.map((s) => ({ ...s, html: applyDriveImages(s.html, images) }));
}

function subscribe(cb: () => void): () => void {
  listeners.add(cb);
  return () => listeners.delete(cb);
}

/// HTML に出てくる画像を読み、id → 表示する data URL を返す（読み終わるたびに描き直す）。
/// 中身が変わらなければ同じオブジェクトを返す（描画面の作り直しを避ける）。
export function useDriveImages(html: string): DriveImageMap {
  const ids = React.useMemo(() => driveImageIds(html), [html]);
  const key = ids.join(",");
  const v = React.useSyncExternalStore(
    subscribe,
    () => version,
    () => 0,
  );
  // 覚えておく数を超えて捨てられた画像（状態が none になる）も読み直す。
  const sig = ids.map((id) => `${id}=${cache.get(id)?.state ?? "none"}`).join(",");
  React.useEffect(() => {
    for (const id of ids) request(id);
    // ids は key と同じ内容なので key（と状態の sig）だけで見る。
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [key, sig]);
  // v（全体の版）が進んでも、この HTML の画像の状態が同じなら作り直さない。
  void v;
  // eslint-disable-next-line react-hooks/exhaustive-deps
  return React.useMemo(() => snapshot(ids), [sig]);
}
