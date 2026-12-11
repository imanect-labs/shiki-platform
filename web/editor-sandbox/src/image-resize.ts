/// ドライブの画像をハンドルで大きさを変えるときの制限（砂箱側）。
///
/// 画像は縦横比を保ったまま枠に収める描き方（`object-fit: contain`・design.ts）なので、
/// 置ける場所より大きな値や、縦横比の崩れた値を保存すると、選択の枠と絵がずれる（枠だけが
/// 広がり、絵は枠の中に余白付きで縮んで見える）。ここで、引いた大きさを「絵の縦横比のまま、
/// 置ける場所に収まる大きさ」に直してから保存させる。辺のハンドルで片方だけを引いたときも、
/// もう片方を比に合わせて動かす。

import type { Editor } from "grapesjs";
import { driveImageId } from "./images";

/// 小さくしすぎて掴めなくならないための下限（スライドの px）。
const MIN_SIDE = 24;

/// 画像が置ける最大の幅と高さ（スライドの px）。親の中身の幅と、レイアウトの残りの高さ
/// （縦に並べるレイアウトは画像を残りの高さまで縮める）とスライドの下端までの高さで決まる。
function room(img: HTMLImageElement): { width: number; height: number } {
  const parent = img.parentElement;
  const section = img.closest("section");
  if (!parent || !section) return { width: Infinity, height: Infinity };
  const px = (v: string) => Number.parseFloat(v) || 0;
  const pcs = getComputedStyle(parent);
  const width = parent.clientWidth - px(pcs.paddingLeft) - px(pcs.paddingRight);
  // 一時的に高さを大きく取って、レイアウトがどこまで縮めるかを測る（同期で戻すので描かれない）。
  // ほかの画像は縮められる（min-height: 0）ので、測る間は今の大きさに留める（留めないと、ほかの画像を
  // 潰した分まで置ける高さに数えてしまい、戻したときに縦だけ縮んで比がずれる）。
  const others = Array.from(section.querySelectorAll<HTMLElement>("img[data-shiki-node]"))
    .filter((o) => o !== img)
    .map((o) => [o, o.style.flexShrink] as const);
  for (const [o] of others) o.style.flexShrink = "0";
  const saved = img.style.cssText;
  img.style.width = `${width}px`;
  img.style.height = "100000px";
  let height = img.offsetHeight;
  const scale = section.getBoundingClientRect().height / (section.offsetHeight || 1) || 1;
  const toBottom =
    (section.getBoundingClientRect().bottom - img.getBoundingClientRect().top) / scale -
    px(getComputedStyle(section).paddingBottom);
  img.style.cssText = saved;
  for (const [o, shrink] of others) o.style.flexShrink = shrink;
  height = Math.min(height, toBottom);
  return { width: Math.max(MIN_SIDE, width), height: Math.max(MIN_SIDE, height) };
}

/// 写真のレイアウト（写真と説明・全面写真）の写真は、レイアウトが大きさを決める（ハンドルを出さない）。
const LAID_OUT = ":is(.layout-photo, .layout-cover) > img";

export function limitImageResize(editor: Editor) {
  editor.on("component:resize:init", (opts) => {
    const el = opts.component.getEl();
    if (driveImageId(opts.component) && el?.matches(LAID_OUT)) opts.resizable = false;
  });
  let start: { width: number; height: number } | null = null;
  // GrapesJS は引いている間も resize:start を出し直すので、引き始めの大きさは最初の 1 回だけ覚える。
  editor.on("component:resize:start", ({ component, el }) => {
    if (start === null && driveImageId(component)) start = { width: el.offsetWidth, height: el.offsetHeight };
  });
  editor.on("component:resize:end", () => {
    start = null;
  });
  editor.on("component:resize:update", ({ component, el, style, updateStyle }) => {
    if (!start || !driveImageId(component) || !(el instanceof HTMLImageElement)) return;
    const ratio =
      el.naturalWidth > 0 && el.naturalHeight > 0 ? el.naturalWidth / el.naturalHeight : start.width / start.height;
    if (!Number.isFinite(ratio) || ratio <= 0) return;
    // 辺のハンドルは片方の辺しか渡さない。渡らなかった辺は比から出す（前に保存した値を残さない）。
    const given = (v: unknown) => {
      const n = Number.parseFloat(String(v ?? ""));
      return Number.isFinite(n) && n > 0 ? n : null;
    };
    const w = given(style.width);
    const h = given(style.height);
    if (w === null && h === null) return;
    // 幅が動いたら幅に合わせる（角と左右の辺）。高さだけが動いたら（上下の辺）高さに合わせる。
    // 角を引いたときに幅と高さのどちらに合わせるかが動くたびに入れ替わらないよう、比べずに決める。
    const byWidth = h === null || (w !== null && Math.abs(w - start.width) >= 0.5);
    const max = room(el);
    let width = byWidth && w !== null ? w : (h ?? 0) * ratio;
    // 小さくしすぎない下限より、置ける場所の上限を優先する（極端に細長い画像でもはみ出さない）。
    width = Math.max(width, MIN_SIDE * Math.max(1, ratio));
    width = Math.min(width, max.width, max.height * ratio);
    // 上限で短い辺が 1px 未満になっても、0px に丸めて消さない（比はわずかに崩れても見えることを優先する）。
    const side = (v: number) => `${Math.max(1, Math.round(v))}px`;
    updateStyle({ ...style, width: side(width), height: side(width / ratio) });
  });
}
