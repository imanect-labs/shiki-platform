/// スライド一覧のコピー＆ペーストで、クリップボードに載せる形式。
///
/// 専用の MIME 型に、正規化スライド JSON（`parseSlideDocJson` と同じワイヤ形式）を載せる。別のデッキ・
/// 別のタブへも写せる。読むときは JSON の型・件数・大きさだけを確かめ、HTML は解釈しない（文字列のまま
/// 文書へ入れ、描画直前の DOMPurify と保存時のサーバのサニタイズを通す・PIT-40）。クリップボードは
/// ほかのページやアプリも書けるので、中身は共同編集者の書き込みと同じく信用しない。

import type { SlideData } from "@/lib/slides-api";
import { parseSlideDocJson, type SlideJsonItem } from "@/lib/slides-doc";

export const SLIDES_CLIP_MIME = "application/x-shiki-slides+json";

/// 一度に貼り付けるスライドの上限（大きなデッキ全体でも収まる）。
const MAX_SLIDES = 200;
/// クリップボードの中身の上限（文字数）。これを超えるものは読まない。
const MAX_CHARS = 4_000_000;

/// スライドをクリップボードの形式にする（id は持たない。貼り付け先で新しく振る）。読む側の上限を
/// 超えるなら null（コピーできたように見えて貼り付けで黙って無視される形にしない）。
export function encodeSlidesClip(slides: SlideData[]): string | null {
  if (slides.length === 0 || slides.length > MAX_SLIDES) return null;
  const items: SlideJsonItem[] = slides.map((s) => ({
    html: s.html,
    notes: s.notes,
    ...(s.bg ? { bg: s.bg } : {}),
    ...(s.hidden ? { hidden: true } : {}),
  }));
  const raw = JSON.stringify({ version: 1, slides: items });
  return raw.length > MAX_CHARS ? null : raw;
}

/// クリップボードの中身をスライド列として読む。形式が違う・大きすぎる・空なら null。
export function decodeSlidesClip(raw: string): SlideJsonItem[] | null {
  if (raw.length === 0 || raw.length > MAX_CHARS) return null;
  const parsed = parseSlideDocJson(raw);
  if (!parsed || parsed.slides.length === 0 || parsed.slides.length > MAX_SLIDES) return null;
  return parsed.slides;
}
