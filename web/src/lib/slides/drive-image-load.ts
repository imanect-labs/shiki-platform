/// スライドの画像（ドライブ参照）の読み込みと縮小（#1605）。キャッシュと描画面への受け渡しは drive-images.ts。
///
/// 読んだ中身は敵対的な入力として扱う: MIME は先頭のバイトで決め（サーバの Content-Type は信じない）、
/// 画素数はデコードする前にヘッダから読んで上限を超えるものは開かない（小さなファイルで巨大な画素数を
/// 名乗る画像で、アプリのタブのメモリを使い果たさせない）。

import { downloadUrl } from "@/lib/storage";

/// 読み込むファイルの大きさの上限（これより大きい画像はスライドに出さない）。
export const MAX_FETCH_BYTES = 25 * 1024 * 1024;
/// デコードしてよい画素数の上限（8000×6000 程度。デコードは幅×高さ×4 バイトを使う）。
const MAX_PIXELS = 48_000_000;
/// 縮めずにそのまま渡す上限（GIF のアニメーションや PNG の画質を保つ）。
const KEEP_BYTES = 1_500_000;
/// 書き出した画像の上限（data URL にすると 4/3 倍。砂箱が受け取る上限の内に収める）。
const MAX_OUTPUT_BYTES = 6_000_000;
/// SVG の上限（縮められないので、そのままの大きさで抑える）。
const MAX_SVG_BYTES = 2_000_000;
/// 1 枚の読み込みの上限時間（詰まった接続で後の画像まで止めない）。
const LOAD_TIMEOUT_MS = 30_000;

/// 画像の大きさの段（一覧のサムネイルは小さい画像で足りる）。
export type ImageVariant = "thumb" | "full";
/// 段ごとの長辺（full は 1280×720 のスライドを 1.5 倍で描いても粗くならない大きさ）。
const EDGE: Record<ImageVariant, number> = { thumb: 640, full: 1920 };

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

/// ヘッダに書かれた画像の幅と高さ（デコードせずに読む）。読めなければ null。
export function imageDimensions(bytes: Uint8Array, mime: string): { w: number; h: number } | null {
  const dv = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  const has = (n: number) => bytes.byteLength >= n;
  switch (mime) {
    case "image/png":
      return has(24) ? { w: dv.getUint32(16), h: dv.getUint32(20) } : null;
    case "image/gif":
      return has(10) ? { w: dv.getUint16(6, true), h: dv.getUint16(8, true) } : null;
    case "image/webp": {
      if (!has(30)) return null;
      const chunk = String.fromCharCode(...bytes.subarray(12, 16));
      if (chunk === "VP8X") {
        const u24 = (i: number) => bytes[i] | (bytes[i + 1] << 8) | (bytes[i + 2] << 16);
        return { w: u24(24) + 1, h: u24(27) + 1 };
      }
      if (chunk === "VP8 ") return { w: dv.getUint16(26, true) & 0x3fff, h: dv.getUint16(28, true) & 0x3fff };
      if (chunk === "VP8L") {
        const b = dv.getUint32(21, true);
        return { w: (b & 0x3fff) + 1, h: ((b >> 14) & 0x3fff) + 1 };
      }
      return null;
    }
    case "image/jpeg": {
      // マーカーを辿り、SOF（フレームの始まり）にある幅と高さを読む。
      let i = 2;
      while (i + 9 < bytes.byteLength) {
        if (bytes[i] !== 0xff) return null;
        const marker = bytes[i + 1];
        if (marker === 0xd8 || marker === 0x01 || (marker >= 0xd0 && marker <= 0xd7)) {
          i += 2;
          continue;
        }
        const len = dv.getUint16(i + 2);
        const sof = marker >= 0xc0 && marker <= 0xcf && marker !== 0xc4 && marker !== 0xc8 && marker !== 0xcc;
        if (sof) return { w: dv.getUint16(i + 7), h: dv.getUint16(i + 5) };
        i += 2 + len;
      }
      return null;
    }
    default:
      return null;
  }
}

function blobToDataUrl(blob: Blob): Promise<string> {
  return new Promise((resolve, reject) => {
    const reader = new FileReader();
    reader.onload = () => (typeof reader.result === "string" ? resolve(reader.result) : reject(new Error("read")));
    reader.onerror = () => reject(reader.error ?? new Error("read"));
    reader.readAsDataURL(blob);
  });
}

/// 透ける画素があるか（無ければ写真として JPEG にできる）。
function hasAlpha(g: CanvasRenderingContext2D, w: number, h: number): boolean {
  const data = g.getImageData(0, 0, w, h).data;
  for (let i = 3; i < data.length; i += 4) if (data[i] < 255) return true;
  return false;
}

function encode(canvas: HTMLCanvasElement, type: string): Promise<Blob> {
  return new Promise((resolve, reject) =>
    canvas.toBlob((b) => (b ? resolve(b) : reject(new Error("encode"))), type, 0.88),
  );
}

/// 長辺を段の大きさに縮めた画像を作る。透ける画素が無ければ JPEG、あれば PNG（pptx に入れられる形。
/// WebP は PowerPoint の版によって開けない）。大きすぎる結果は辺を縮めて作り直す。
async function downscale(blob: Blob, mime: string, variant: ImageVariant): Promise<Blob> {
  const bitmap = await createImageBitmap(blob);
  try {
    const { width, height } = bitmap;
    let edge = EDGE[variant];
    const small = Math.max(width, height) <= edge && blob.size <= (variant === "thumb" ? 200_000 : KEEP_BYTES);
    if (small && mime !== "image/webp") return blob;
    for (;;) {
      const scale = Math.min(1, edge / Math.max(width, height));
      const w = Math.max(1, Math.round(width * scale));
      const h = Math.max(1, Math.round(height * scale));
      const canvas = document.createElement("canvas");
      canvas.width = w;
      canvas.height = h;
      const g = canvas.getContext("2d", { willReadFrequently: true });
      if (!g) throw new Error("canvas");
      g.imageSmoothingQuality = "high";
      g.drawImage(bitmap, 0, 0, w, h);
      const type = mime === "image/jpeg" || !hasAlpha(g, w, h) ? "image/jpeg" : "image/png";
      const out = await encode(canvas, type);
      if (out.size <= MAX_OUTPUT_BYTES || edge <= 640) return out;
      edge = Math.round(edge * 0.7);
    }
  } finally {
    bitmap.close();
  }
}

function withTimeout<T>(p: Promise<T>, ms: number, onTimeout?: () => void): Promise<T> {
  return new Promise<T>((resolve, reject) => {
    const t = window.setTimeout(() => {
      onTimeout?.();
      reject(new Error("timeout"));
    }, ms);
    p.then(
      (v) => {
        window.clearTimeout(t);
        resolve(v);
      },
      (e: unknown) => {
        window.clearTimeout(t);
        reject(e instanceof Error ? e : new Error(String(e)));
      },
    );
  });
}

/// 1 枚を閲覧者本人の権限で読み、段の大きさの data URL にする。読めない・画像でない・大きすぎれば例外。
export async function loadDriveImage(id: string, variant: ImageVariant): Promise<string> {
  const abort = new AbortController();
  const bytes = await withTimeout(
    (async () => {
      const { url } = await downloadUrl(id);
      // 署名付き URL は資格情報を要らない（cookie を付けて別のオリジンへ送らない）。
      const res = await fetch(url, { credentials: "omit", referrerPolicy: "no-referrer", signal: abort.signal });
      if (!res.ok) throw new Error(`HTTP ${res.status}`);
      const declared = Number(res.headers.get("content-length") ?? "0");
      if (declared > MAX_FETCH_BYTES) throw new Error("too large");
      const buffer = await res.arrayBuffer();
      if (buffer.byteLength === 0 || buffer.byteLength > MAX_FETCH_BYTES) throw new Error("size");
      return new Uint8Array(buffer);
    })(),
    LOAD_TIMEOUT_MS,
    () => abort.abort(),
  );
  const mime = sniffImageType(bytes);
  if (!mime) throw new Error("not an image");
  const blob = new Blob([bytes], { type: mime });
  if (mime === "image/svg+xml") {
    if (blob.size > MAX_SVG_BYTES) throw new Error("svg too large");
    return blobToDataUrl(blob);
  }
  const dim = imageDimensions(bytes, mime);
  if (!dim || dim.w <= 0 || dim.h <= 0 || dim.w * dim.h > MAX_PIXELS) throw new Error("dimensions");
  return blobToDataUrl(await downscale(blob, mime, variant));
}
