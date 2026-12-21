/// スライドの画像（ドライブのファイルを参照する `<img data-shiki-node="…">`）の解決（#1605）。
///
/// スライドの HTML には画像の中身を入れず、ドライブのファイルの id だけを持つ（`src` は保存しない）。
/// 描く側が**閲覧者本人の権限で**読み込み（`downloadUrl` は本人のセッション経由で ReBAC の read を確かめる）、
/// data URL にして差し込む。読めない人（共有されていない・消された）には画像の代わりの印を出し、
/// ファイル名も中身も見せない。
///
/// 描画面（閲覧の srcdoc・エディタの砂箱・pptx / PDF の書き出し）はどれも CSP で `img-src data: blob:` に
/// 絞っていて外の URL を読めないので、読み込みはアプリのオリジン（この親）で行い、data URL を渡す。
/// 読み込みと縮小は drive-image-load.ts。ここは覚えておく画像（キャッシュ）と描画面への受け渡し。
///
/// キャッシュは描画中の面が使っている画像（retain）を捨てない。使われていない画像だけを、数の上限を
/// 超えた分から古い順に捨てる（多くの画像を並べたデッキで、読み込みと破棄を繰り返さない）。

import * as React from "react";

import type { SlideData } from "@/lib/slides-api";
import { type ImageVariant, loadDriveImage } from "@/lib/slides/drive-image-load";
import { storageScopeGeneration, subscribeStorageScope } from "@/lib/user-storage";

export type { ImageVariant };

/// 画像がドライブのどのファイルかを持つ属性（サーバのサニタイザ・DOMPurify とも残す）。
export const DRIVE_IMAGE_ATTR = "data-shiki-node";

const UUID = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i;

/// ドライブのファイルの id として受け付ける形か。
export function isDriveImageId(v: unknown): v is string {
  return typeof v === "string" && UUID.test(v);
}

/// 使われていない画像を覚えておく数（data URL は 1 枚数百 KB になるので、超えた分は古い順に捨てる）。
const MAX_IDLE = 32;
/// 読めなかった画像を読み直すまでの間（一時的な失敗のまま固まらないように）。
const RETRY_MS = 30_000;
/// 同時に読み込む数。
const CONCURRENCY = 4;

type Entry =
  | { state: "loading" }
  | { state: "ok"; url: string }
  | { state: "error"; at: number };

/// キー（`id:段`）→ 状態。Map の順は「最後に変わった順」（捨てるときは先頭から）。
const cache = new Map<string, Entry>();
/// キーごとの使用数（描画中の面・書き出し中の処理）。
const retained = new Map<string, number>();
const listeners = new Set<() => void>();
let generation = storageScopeGeneration();
let version = 0;
let active = 0;
/// 読み込み待ち。描画面・書き出しの画像（high）を、ピッカーのサムネイル（low）より先に読む
/// （ピッカーで多くの画像を見た後でも、スライドに入れた画像を待たせない）。
const queue: string[] = [];
const lowQueue: string[] = [];

const keyOf = (id: string, variant: ImageVariant) => `${id}:${variant}`;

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
  lowQueue.length = 0;
  notify();
}
if (typeof window !== "undefined") subscribeStorageScope(checkScope);

function evict() {
  let idle = 0;
  for (const [key, entry] of cache) if (entry.state !== "loading" && !retained.get(key)) idle += 1;
  for (const [key, entry] of cache) {
    if (idle <= MAX_IDLE) break;
    if (entry.state === "loading" || retained.get(key)) continue;
    cache.delete(key);
    idle -= 1;
  }
}

function pump() {
  while (active < CONCURRENCY && queue.length + lowQueue.length > 0) {
    const key = (queue.shift() ?? lowQueue.shift()) as string;
    // 待っている間に誰も使わなくなった（ピッカーのタイルが画面から外れた・閉じた）なら読まない。
    if (!retained.get(key)) {
      if (cache.get(key)?.state === "loading") cache.delete(key);
      continue;
    }
    const [id, variant] = key.split(":") as [string, ImageVariant];
    const startedAt = generation;
    active += 1;
    loadDriveImage(id, variant)
      .then(
        (url): Entry => ({ state: "ok", url }),
        (): Entry => ({ state: "error", at: Date.now() }),
      )
      .then((entry) => {
        active -= 1;
        // 読んでいる間にログインし直していたら、前の人の結果は捨てる。
        if (startedAt === generation && cache.get(key)?.state === "loading") {
          cache.delete(key);
          cache.set(key, entry);
          evict();
          notify();
        }
        pump();
      });
  }
}

/// 画像を読み始める（読み込み済み・読み込み中なら何もしない。失敗は時間を置いて読み直す）。
function request(id: string, variant: ImageVariant, priority: "high" | "low" = "high") {
  checkScope();
  const key = keyOf(id, variant);
  const entry = cache.get(key);
  if (entry && (entry.state !== "error" || Date.now() - entry.at < RETRY_MS)) return;
  cache.set(key, { state: "loading" });
  (priority === "high" ? queue : lowQueue).push(key);
  pump();
}

function retain(keys: readonly string[]) {
  for (const k of keys) retained.set(k, (retained.get(k) ?? 0) + 1);
}
function release(keys: readonly string[]) {
  for (const k of keys) {
    const n = (retained.get(k) ?? 0) - 1;
    if (n > 0) retained.set(k, n);
    else retained.delete(k);
  }
  evict();
}

/// HTML に出てくるドライブ参照の画像の id（小文字・重複なし・出てくる順）。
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

/// 画像の今の表示（読めたら data URL、読み込み中・読めなければ代わりの印）。小さい段を求められて
/// 大きい段だけ読めているときは大きい段を使う（逆は粗くなるので使わない）。
function urlOf(id: string, variant: ImageVariant): string {
  const own = cache.get(keyOf(id, variant));
  if (own?.state === "ok") return own.url;
  if (variant === "thumb") {
    const full = cache.get(keyOf(id, "full"));
    if (full?.state === "ok") return full.url;
  }
  if (own?.state === "error") return IMAGE_UNAVAILABLE;
  return IMAGE_LOADING;
}

/// id → 表示する data URL。HTML に出てくる画像をすべて含む。
export type DriveImageMap = ReadonlyMap<string, string>;
const EMPTY: DriveImageMap = new Map();

/// HTML の画像（ドライブ参照）に、表示する data URL を差し込む。参照の無い HTML はそのまま返す。
/// 呼ぶ前にサニタイズを済ませておくこと（ここは src を足すだけ）。表に無い画像は「表示できません」にする
/// （保存に紛れた src は信じない）。
export function applyDriveImages(html: string, images: DriveImageMap): string {
  if (!html.includes(DRIVE_IMAGE_ATTR)) return html;
  const tpl = document.createElement("template");
  tpl.innerHTML = html;
  for (const img of tpl.content.querySelectorAll<HTMLImageElement>(`img[${DRIVE_IMAGE_ATTR}]`)) {
    const id = (img.getAttribute(DRIVE_IMAGE_ATTR) ?? "").toLowerCase();
    img.setAttribute("src", (isDriveImageId(id) && images.get(id)) || IMAGE_UNAVAILABLE);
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

function snapshot(ids: readonly string[], variant: ImageVariant): DriveImageMap {
  return new Map(ids.map((id) => [id, urlOf(id, variant)]));
}

/// 書き出し（pptx・PDF）用: HTML の画像をすべて読み終えるまで待ち、id → data URL を返す。
/// 読めない画像は代わりの印になる（閲覧者が読めない画像は書き出しにも入らない）。
export async function resolveDriveImages(htmls: readonly string[]): Promise<DriveImageMap> {
  const ids = [...new Set(htmls.flatMap(driveImageIds))];
  if (ids.length === 0) return EMPTY;
  const keys = ids.map((id) => keyOf(id, "full"));
  retain(keys);
  try {
    for (const id of ids) request(id, "full");
    await new Promise<void>((resolve) => {
      const check = () => {
        if (keys.every((k) => cache.get(k)?.state !== "loading")) {
          listeners.delete(check);
          resolve();
        }
      };
      listeners.add(check);
      check();
    });
    return snapshot(ids, "full");
  } finally {
    release(keys);
  }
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
/// 中身が変わらなければ同じ Map を返す（描画面の作り直しを避ける）。
export function useDriveImages(html: string, variant: ImageVariant = "full"): DriveImageMap {
  const ids = React.useMemo(() => driveImageIds(html), [html]);
  const key = ids.join(",");
  React.useSyncExternalStore(
    subscribe,
    () => version,
    () => 0,
  );
  // 描画中は捨てさせない。
  React.useEffect(() => {
    const keys = ids.map((id) => keyOf(id, variant));
    retain(keys);
    for (const id of ids) request(id, variant);
    return () => release(keys);
    // ids は key と同じ内容なので key で見る。
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [key, variant]);
  // 失敗は時刻も含める（読み直しがまた失敗したら、次の読み直しを予約し直す）。
  const sig = ids
    .map((id) => {
      const entry = cache.get(keyOf(id, variant));
      const state = entry?.state === "error" ? `error@${entry.at}` : (entry?.state ?? "none");
      return `${id}=${urlOf(id, variant).length}:${state}`;
    })
    .join(",");
  // 読めなかった画像は時間を置いて読み直す（一時的な失敗のまま固まらない）。
  React.useEffect(() => {
    if (!sig.includes(":error")) return;
    const t = window.setTimeout(() => {
      for (const id of ids) request(id, variant);
    }, RETRY_MS + 100);
    return () => window.clearTimeout(t);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [sig, variant]);
  // eslint-disable-next-line react-hooks/exhaustive-deps
  return React.useMemo(() => (ids.length === 0 ? EMPTY : snapshot(ids, variant)), [sig, variant]);
}

/// 1 枚の画像の今の状態（ピッカーのサムネイル用）。
export type DriveImageState = { state: "idle" | "loading" | "error" } | { state: "ok"; url: string };

function imageState(id: string | null, variant: ImageVariant): DriveImageState {
  if (!id || !isDriveImageId(id)) return { state: "idle" };
  const own = cache.get(keyOf(id, variant));
  if (own?.state === "ok") return own;
  const full = variant === "thumb" ? cache.get(keyOf(id, "full")) : undefined;
  if (full?.state === "ok") return full;
  return { state: own?.state === "error" ? "error" : "loading" };
}

/// ピッカーで画面に入っているタイルの画像を読み、状態を返す。`id` が null（画面の外）の間は読まず、
/// 使用も外す（待ち行列に残った分は読まれず、キャッシュは数の上限で捨てられる）。
/// 読み込みはスライドの画像と同じキャッシュで、閲覧者本人の権限で行う。スライドの画像より後に読む。
export function useDriveImage(id: string | null, variant: ImageVariant = "thumb"): DriveImageState {
  const key = id && isDriveImageId(id) ? keyOf(id, variant) : null;
  // この画像の状態が変わったときだけ描き直す（他の画像の読み込みでは描き直さない）。
  const sig = React.useSyncExternalStore(
    subscribe,
    () => {
      if (!key) return "idle";
      const e = cache.get(key);
      const full = variant === "thumb" && id ? cache.get(keyOf(id, "full"))?.state : undefined;
      return `${e?.state ?? "none"}${e?.state === "error" ? `@${e.at}` : ""}/${full ?? ""}`;
    },
    () => "idle",
  );
  React.useEffect(() => {
    if (!key || !id) return;
    retain([key]);
    return () => release([key]);
  }, [key, id]);
  // 無い（初回・ログインし直してキャッシュが空になった）ときは読み始め、読めなかったら時間を置いて読み直す。
  React.useEffect(() => {
    if (!key || !id) return;
    if (sig.startsWith("none")) {
      request(id, variant, "low");
      return;
    }
    if (!sig.startsWith("error")) return;
    const t = window.setTimeout(() => request(id, variant, "low"), RETRY_MS + 100);
    return () => window.clearTimeout(t);
  }, [key, id, variant, sig]);
  return imageState(id, variant);
}
