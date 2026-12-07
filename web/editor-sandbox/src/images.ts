/// スライドの画像（ドライブ参照 `<img data-shiki-node="…">`）のキャンバス表示（砂箱側・#1605）。
///
/// 砂箱は API に届かない（別オリジン・CSP で通信を遮断）。画像は親が閲覧者本人の権限で読んで
/// data URL にして送ってくる（`images`）。ここではそれを画像の部品の src に入れて見せるだけで、
/// **保存する HTML には src を書かない**（`stripImageSrc`）。src を保存すると、画像を読めない人にも
/// 中身が渡り、スライドも重くなる。
///
/// 親からの値も検証する（id は UUID、URL は `data:image/` だけ）。

import type { Component, Editor } from "grapesjs";

export const DRIVE_IMAGE_ATTR = "data-shiki-node";
const ATTR = DRIVE_IMAGE_ATTR;
const UUID = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i;
/// 1 枚の data URL の上限（親は長辺 1920px に縮めて送る・SVG は 2MB まで）。
const MAX_URL_CHARS = 12_000_000;
/// 覚えておく画像の数（スライドを切り替えても読み直さずに出せるように）。
const MAX_ENTRIES = 64;

/// ドライブ参照の画像の部品なら、その id（小文字）。
export function driveImageId(cmp: Component): string | null {
  if (String(cmp.get("tagName") ?? "").toLowerCase() !== "img") return null;
  const id = cmp.getAttributes()[ATTR];
  return typeof id === "string" && UUID.test(id) ? id.toLowerCase() : null;
}

/// 選択状態として親へ伝える画像の情報（ドライブ参照の画像でなければ null）。
export function imageState(cmp: Component): { alt: string; node: string } | null {
  const node = driveImageId(cmp);
  return node ? { alt: String(cmp.getAttributes().alt ?? "").slice(0, 200), node } : null;
}

/// 差し替えの対象（選ぶ操作を始めたときに選んでいた画像の部品）を、親が決めた合札で覚えておく。
/// 同じファイルを 2 か所に入れていても、選んだ方の部品だけを差し替える（ファイルの参照では区別できない）。
const TOKEN = /^[0-9a-f-]{8,64}$/i;
/// 覚えておく数（差し替えを続けて始めても溢れさせない）。
const MAX_PINS = 8;

/// `accept` は覚えてよい部品（既定はドライブの画像）。
export function imagePins(editor: Editor, accept: (cmp: Component) => boolean = (c) => driveImageId(c) !== null) {
  const pins = new Map<string, Component>();
  const keep = (token: string, cmp: Component) => {
    pins.delete(token);
    pins.set(token, cmp);
    while (pins.size > MAX_PINS) {
      const oldest = pins.keys().next().value;
      if (oldest === undefined) break;
      pins.delete(oldest);
    }
  };
  /// 部品がまだキャンバスにあるか（消した・スライドを切り替えた部品は親を持たない）。
  const attached = (cmp: Component) => {
    const wrapper = editor.getWrapper();
    for (let c: Component | undefined = cmp; c; c = c.parent()) if (c === wrapper) return true;
    return false;
  };
  return {
    /// いま選んでいる部品を `token` で覚える（覚えてよい部品を選んでいなければ覚えない）。
    pin(token: unknown) {
      const selected = editor.getSelected();
      if (typeof token !== "string" || !TOKEN.test(token) || !selected || !accept(selected)) return;
      keep(token, selected);
    },
    /// 砂箱が決めた部品（ドロップした先など）を覚え、その合札を返す。`token` を渡すと、その合札で覚え直す。
    hold(cmp: Component, token: string = crypto.randomUUID()): string | null {
      if (!accept(cmp) || !TOKEN.test(token)) return null;
      keep(token, cmp);
      return token;
    },
    /// `token` で覚えた部品（1 度だけ取り出せる）。もうキャンバスに無ければ null。
    take(token: unknown): Component | null {
      if (typeof token !== "string") return null;
      const cmp = pins.get(token);
      pins.delete(token);
      return cmp && attached(cmp) && accept(cmp) ? cmp : null;
    },
  };
}

/// getHtml / toHTML の attributes フック: ドライブ参照の画像から src を外す（GrapesJS が src の無い
/// 画像に付ける既定の絵も含めて、保存する HTML には残さない）。
export function stripImageSrc(cmp: Component, attrs: Record<string, unknown>): Record<string, unknown> {
  if (!driveImageId(cmp) || !("src" in attrs)) return attrs;
  const rest = { ...attrs };
  delete rest.src;
  return rest;
}

/// 挿入する画像の HTML（id は UUID のみ・代替テキストはエスケープ）。形が合わなければ null。
export function imageBlockHtml(node: unknown, alt: unknown): string | null {
  if (typeof node !== "string" || !UUID.test(node)) return null;
  const text = typeof alt === "string" ? alt.slice(0, 200) : "";
  const esc = text.replace(/&/g, "&amp;").replace(/"/g, "&quot;").replace(/</g, "&lt;").replace(/>/g, "&gt;");
  return `<img ${ATTR}="${node.toLowerCase()}" alt="${esc}">`;
}

export interface CanvasImages {
  /// 親から届いた id → data URL を覚え、キャンバスの画像に入れる。
  accept: (images: unknown) => void;
  /// キャンバス（または部品の下）の画像に、覚えている data URL を入れる。
  apply: (root?: Component) => void;
}

/// `quiet` は、src の差し替えを保存・元に戻すの履歴に乗せずに行うためのラッパ（親へ変更を返さない）。
export function canvasImages(editor: Editor, quiet: (fn: () => void) => void): CanvasImages {
  const urls = new Map<string, string>();

  const apply = (root?: Component) => {
    const top = root ?? editor.getWrapper();
    if (!top || urls.size === 0) return;
    const targets: [Component, string][] = [];
    // 元に戻す・やり直すは属性を丸ごと戻すので、部品の src・属性の src・描いた要素がずれることがある
    // （参照は新しい画像なのに古い絵が出る）。どれか 1 つでも違えば入れ直す。
    const shows = (cmp: Component, url: string) => {
      const attr = cmp.getAttributes().src;
      return (
        cmp.get("src") === url &&
        (attr === undefined || attr === url) &&
        (cmp.getEl()?.getAttribute("src") ?? url) === url
      );
    };
    const visit = (cmp: Component) => {
      const id = driveImageId(cmp);
      const url = id ? urls.get(id) : undefined;
      if (url && !shows(cmp, url)) targets.push([cmp, url]);
      cmp.components().forEach(visit);
    };
    visit(top);
    if (targets.length === 0) return;
    quiet(() => {
      editor.UndoManager.skip(() => {
        for (const [cmp, url] of targets) {
          cmp.set("src", url);
          if (cmp.getAttributes().src !== undefined) cmp.addAttributes({ src: url });
          const el = cmp.getEl();
          if (el && el.getAttribute("src") !== url) el.setAttribute("src", url);
        }
      });
    });
  };

  const accept = (images: unknown) => {
    if (typeof images !== "object" || images === null) return;
    let changed = false;
    for (const [id, url] of Object.entries(images as Record<string, unknown>).slice(0, MAX_ENTRIES)) {
      if (!UUID.test(id) || typeof url !== "string" || url.length > MAX_URL_CHARS) continue;
      if (!url.startsWith("data:image/")) continue;
      const key = id.toLowerCase();
      if (urls.get(key) === url) continue;
      urls.delete(key);
      urls.set(key, url);
      changed = true;
    }
    while (urls.size > MAX_ENTRIES) {
      const oldest = urls.keys().next().value;
      if (oldest === undefined) break;
      urls.delete(oldest);
    }
    if (changed) apply();
  };

  return { accept, apply };
}
