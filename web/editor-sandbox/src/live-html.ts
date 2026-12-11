/// 文字を書いている要素の、画面上の中身を書き出しに写す。
///
/// GrapesJS は書いている要素の中身を、編集の確定（要素を離れる・別の要素を選ぶ）でしかモデルへ写さない。
/// そのままでは書いている最中に再読込・タブを閉じると、画面は「同期済み」のまま文字が失われる。
/// 書いている最中にモデルを入れ替えると、DOM が描き直されてキャレットとブラウザの取り消し履歴が失われ、
/// 黙って入れ替えるとアプリの取り消しが編集前に戻れなくなる（どちらも実測）。そこでモデルには触れず、
/// 書き出した HTML のうち書いている要素（印の属性を付けて書き出す）の中身だけを、画面の DOM で置き換える。
/// 置き換えるのはその要素の中身の文字列だけで、ほかは GrapesJS の書き出しのまま残す（スライド全体を
/// 書き直すと、共同編集の差分が要素の外まで広がる）。編集を確定すれば、GrapesJS の写しで同じ中身が
/// モデルに入る。

const LIVE_ATTR = "data-shiki-live";

type ViewedElement = Element & {
  __gjsv?: { model?: { getAttrToHTML?: () => Record<string, unknown> } };
};

/// 書き出しで書いている要素に付ける印（属性名と、呼ぶたびに変わる値）。読み込んだ HTML に同じ名前の
/// 属性があっても、値が一致しないので取り違えない。
export function liveMark(): { name: string; value: string } {
  const bytes = new Uint8Array(12);
  crypto.getRandomValues(bytes);
  return { name: LIVE_ATTR, value: Array.from(bytes, (b) => b.toString(16).padStart(2, "0")).join("") };
}

/// 画面の要素の写しから、キャンバスが描画のために付けた属性（id・種別・ドラッグ可否・編集可否・
/// 選択などのクラス）を落とす。id は書き出しに出る要素（スタイルの付いた要素など）だけ残す。
function strip(live: Element, copy: Element) {
  const model = (live as ViewedElement).__gjsv?.model;
  if (model) {
    const exported = model.getAttrToHTML?.() ?? {};
    if (!("id" in exported)) copy.removeAttribute("id");
    if (!("contenteditable" in exported)) copy.removeAttribute("contenteditable");
    if (!("draggable" in exported)) copy.removeAttribute("draggable");
    copy.removeAttribute("data-gjs-type");
  }
  if (copy.hasAttribute("class")) {
    for (const cls of Array.from(copy.classList)) if (cls.startsWith("gjs-")) copy.classList.remove(cls);
    if (copy.classList.length === 0) copy.removeAttribute("class");
  }
  const lives = live.children;
  const copies = copy.children;
  for (let i = 0; i < lives.length && i < copies.length; i++) strip(lives[i], copies[i]);
}

/// `html`（書いている要素に `mark` を付けて書き出したもの）の、その要素の中身 `modelInner`（モデルの
/// 中身の書き出し）を、`el`（画面の要素）の中身で置き換える。印が 1 つに定まらない・中身が書き出しと
/// 食い違うときは、印だけを外して返す（確定時の写しに任せる）。
export function liveHtml(
  html: string,
  mark: { name: string; value: string },
  modelInner: string,
  el: Element,
): string {
  const attr = ` ${mark.name}="${mark.value}"`;
  const at = html.indexOf(attr);
  if (at < 0 || html.indexOf(attr, at + attr.length) >= 0) return html;
  const without = html.slice(0, at) + html.slice(at + attr.length);
  const openEnd = without.indexOf(">", at);
  if (openEnd < 0 || !without.startsWith(modelInner, openEnd + 1)) return without;
  const copy = el.cloneNode(true) as Element;
  strip(el, copy);
  return without.slice(0, openEnd + 1) + copy.innerHTML + without.slice(openEnd + 1 + modelInner.length);
}
