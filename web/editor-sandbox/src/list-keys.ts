/// 箇条書きの項目を書いている最中のキー操作（スライドエディタの砂箱）。
///
/// GrapesJS は項目（li）を 1 つずつ別のテキスト部品として編集するので、既定のままだと Enter は
/// 項目の中の改行（<br>）になり、次の項目を作れない。スライドのツールと同じく:
/// - Enter: キャレットの位置で項目を分け、後ろ半分を次の項目にして続けて書く
///   （Shift+Enter は従来どおり項目の中の改行。IME の変換確定の Enter には触らない）
/// - 空の項目で Enter: その項目を消して書くのを終える（空の黒丸を残さない）
/// - 項目の先頭で Backspace: 前の項目の末尾へつなげる
///
/// 文字の移動とキャレットの移動はキー操作の中で同期的に済ませる。GrapesJS の編集の切り替え
/// （確定・次の項目での編集開始）は非同期なので、その完了を待ってからキャレットを動かすと、
/// 続けて打った文字が前の項目に入ったり、打った後でキャレットが先頭へ戻ったりする（実測）。
/// 編集の切り替えは後から順番に追いかけ、DOM に入った文字は確定の時に部品へ読み込まれる。
///
/// ここでの部品の追加・削除・確定には `noCount` を付ける。GrapesJS は部品が変わるたびに
/// 次のタスクで「書いている部品の中身を DOM から読み直す」（子の描き直し）ので、付けないと
/// 置いたキャレットが先頭へ飛ぶ（実測）。親への変更通知は部品のイベントで別に届く。
/// （`avoidStore` でも読み直しは止まるが、元に戻すの履歴からも外れるので使わない。）
import type { Component, ComponentView, Editor } from "grapesjs";

type Deps = {
  /// 書き込みできるか（閲覧のみのときは何もしない）。
  editable: () => boolean;
  /// 項目の中身（HTML）をキャンバスへ入れる前に通すサニタイズ。
  sanitize: (html: string) => string;
};

/// 要素に対応する部品（GrapesJS は描画した要素にビューを結び付けている）。
const componentOf = (el: Element | null | undefined): Component | undefined =>
  (el as (Element & { __gjsv?: ComponentView }) | null | undefined)?.__gjsv?.model;

const isListItem = (cmp: Component | undefined | null): cmp is Component =>
  String(cmp?.get("tagName") ?? "").toLowerCase() === "li";

/// 部品の変更を GrapesJS の変更数に数えない（上の説明）。
/// GrapesJS の型は部品の操作の options に noCount を持たないので、広い型で渡す。
const QUIET = { noCount: true } as Record<string, unknown>;

const TRAILING_BR = /(<br\s*\/?>\s*)+$/i;
/// 文字も画像も無いか（GrapesJS が描いた <br> は属性付きなので、HTML の文字列ではなく DOM で見る）。
const isBlank = (node: ParentNode) =>
  (node.textContent ?? "").trim() === "" && !node.querySelector("img, svg, video");
/// 入れ子のリストを持つ項目は扱わない（外側の項目がリストごと 1 つのテキスト部品になっていて、
/// 分ける・つなぐの位置が入れ子の中と外で食い違う）。既定の動きに任せる。
const hasNestedList = (el: Element) => el.querySelector("ul, ol") !== null;

/// キャンバスの DOM から取り出した断片には GrapesJS が描画のために付けた属性（部品の id・
/// draggable・data-gjs-*・選択枠のクラス）が付いている。そのまま部品にすると保存される HTML に
/// 残るので剥がす。ただし元の HTML に書かれていた id（SVG のグラデーションの参照先など）は残す
/// （部品の attributes に id があるものが元の HTML の id。描画用の id は attributes に無い）。
/// 途中で分けた要素の複製は、元の要素が前半に残って同じ id になるので、元の id でも外す。
const CANVAS_ATTR = /^(draggable|contenteditable|data-gjs-.*)$/i;
function stripCanvasAttrs(root: ParentNode, doc: Document) {
  for (const node of root.querySelectorAll("*")) {
    for (const { name } of [...node.attributes]) {
      if (CANVAS_ATTR.test(name)) node.removeAttribute(name);
    }
    if (node.id) {
      const own = componentOf(node);
      const keep = own !== undefined && own.get("attributes")?.id === node.id && !doc.getElementById(node.id);
      if (!keep) node.removeAttribute("id");
    }
    for (const cls of [...node.classList]) {
      if (cls.startsWith("gjs-")) node.classList.remove(cls);
    }
    if (node.getAttribute("class") === "") node.removeAttribute("class");
  }
}

/// キャレット位置の単位: 文字は 1 字ずつ、画像などの埋め込みは 1 つで 1（文字を持たないので）。
const ATOMIC = "img, svg, video";
const isAtomic = (node: Node): node is Element =>
  node.nodeType === Node.ELEMENT_NODE && (node as Element).matches(ATOMIC);

/// 要素の中身の長さ（上の単位）。
function caretUnits(el: Element): number {
  let units = 0;
  const walk = (node: Node) => {
    for (const child of node.childNodes) {
      if (child.nodeType === Node.TEXT_NODE) units += child.textContent?.length ?? 0;
      else if (isAtomic(child)) units += 1;
      else walk(child);
    }
  };
  walk(el);
  return units;
}

/// 要素の中の offset（caretUnits の単位）の位置へキャレットを置く。
export function placeCaret(el: HTMLElement, offset: number) {
  const doc = el.ownerDocument;
  const sel = doc.getSelection();
  if (!sel) return;
  const range = doc.createRange();
  let left = offset;
  const find = (node: Node): boolean => {
    for (const child of node.childNodes) {
      if (child.nodeType === Node.TEXT_NODE) {
        const len = child.textContent?.length ?? 0;
        if (left <= len) {
          range.setStart(child, left);
          return true;
        }
        left -= len;
      } else if (isAtomic(child)) {
        if (left === 0) {
          range.setStartBefore(child);
          return true;
        }
        left -= 1;
        if (left === 0) {
          // 直後に文字があれば文字の頭に置く（画像の要素は描画の後で差し替わることがあり、
          // 要素の直後という位置だと画像の前へずれる・実測）。
          const after = child.nextSibling;
          if (after?.nodeType === Node.TEXT_NODE) range.setStart(after, 0);
          else range.setStartAfter(child);
          return true;
        }
      } else if (find(child)) {
        return true;
      }
    }
    return false;
  };
  if (!find(el)) {
    range.selectNodeContents(el);
    if (offset > 0) range.collapse(false);
  }
  range.collapse(true);
  sel.removeAllRanges();
  sel.addRange(range);
}

/// 要素を書ける状態にして、キャレットを置く（GrapesJS の編集開始を待たない）。
function focusAt(el: HTMLElement, offset: number) {
  el.contentEditable = "true";
  el.focus();
  placeCaret(el, offset);
}

const htmlOf = (doc: Document, frag: DocumentFragment): string => {
  const holder = doc.createElement("div");
  holder.appendChild(frag);
  return holder.innerHTML;
};

/// キャンバス文書へキー操作を付ける（文書ごとに 1 度だけ呼ぶ）。
export function watchListKeys(doc: Document, editor: Editor, deps: Deps) {
  /// GrapesJS の編集の切り替えを、キー操作の順に 1 本ずつ追いかける。
  let chain: Promise<void> = Promise.resolve();
  const later = (step: () => Promise<void> | void) => {
    chain = chain.then(step).catch((e: unknown) => console.error("list-keys", e));
  };
  /// 書いている途中の文字を部品へ確定させる（その部品を書いている最中のときだけ）。
  const commit = async (cmp: Component) => {
    if (editor.getEditing() !== cmp) return;
    const view = cmp.getView() as unknown as { disableEditing?: (opts: object) => Promise<void> } | undefined;
    await view?.disableEditing?.(QUIET);
  };
  /// 部品で編集を始める（消された部品・書き込めない状態なら何もしない）。
  const activate = (cmp: Component) => {
    if (!cmp.parent() || !deps.editable()) return;
    editor.select(cmp);
    cmp.trigger("active");
  };

  /// Enter: 項目を分けて次の項目へ。空の項目なら消して終える。
  const split = (cmp: Component, el: HTMLElement, range: Range) => {
    const list = cmp.parent();
    if (!list) return;
    if (isBlank(el)) {
      if (cmp.get("removable") === false) return;
      el.contentEditable = "false";
      el.style.display = "none";
      later(async () => {
        await commit(cmp);
        cmp.remove(QUIET);
        // 項目が 1 つも無くなったリストは見えないまま残るので、リストごと消す。
        const host = list.parent();
        if (list.components().length === 0 && list.get("removable") !== false && host) {
          list.remove(QUIET);
          editor.select(host.get("selectable") === false ? undefined : host);
        } else {
          editor.select(list);
        }
      });
      return;
    }
    range.deleteContents();
    const tail = doc.createRange();
    tail.setStart(range.endContainer, range.endOffset);
    tail.setEnd(el, el.childNodes.length);
    const restFrag = tail.extractContents();
    const restBlank = isBlank(restFrag);
    stripCanvasAttrs(restFrag, doc);
    const rest = htmlOf(doc, restFrag);
    // 分けた前半の末尾に残る改行は、次の項目へ移ったので要らない。
    while (el.lastChild?.nodeName === "BR") el.lastChild.remove();
    // 色・クラスなど項目の見た目は引き継ぐ（複製して中身を空にする）。後ろ半分はまず DOM にだけ入れ、
    // 前半の確定の後で部品へ読み込む（前半の部品が持っている元の id と重なって改名されないように）。
    const next = cmp.clone();
    next.components("", QUIET);
    const added: Component | Component[] = list.components().add(next, { at: cmp.index() + 1, ...QUIET });
    const item = Array.isArray(added) ? added[0] : added;
    const nextEl = item?.getEl() as HTMLElement | undefined;
    if (!item || !nextEl) return;
    if (!restBlank) nextEl.innerHTML = deps.sanitize(rest);
    focusAt(nextEl, 0);
    later(async () => {
      // 分けた前半を部品へ確定する（DOM はもう前半だけになっている）。
      await commit(cmp);
      if (!restBlank) {
        // 読み込むと子が描き直されるので、キャレットを置き直す（このキー操作のタスクの中なので、
        // その間に打たれた文字は無い）。
        const view = item.getView() as unknown as { syncContent?: (opts: object) => Promise<void> } | undefined;
        await view?.syncContent?.({ force: true, ...QUIET });
        const el2 = item.getEl() as HTMLElement | undefined;
        if (el2) placeCaret(el2, 0);
      }
      activate(item);
    });
  };

  /// Backspace（項目の先頭）: 前の項目の末尾へつなげる。前の項目の文字をいま書いている項目の
  /// 頭へ移し、前の項目を消す（書いている項目のまま続けられるので、編集の切り替えが要らない。
  /// 別の部品で編集を始め直すと、開始直後の描き直しでキャレットが先頭へ飛ぶ・実測）。
  const join = (cmp: Component, el: HTMLElement, prev: Component) => {
    const prevEl = prev.getEl() as HTMLElement | undefined;
    if (!prevEl || prev.get("removable") === false) return;
    // 前の項目の中身は部品から取る（描画用の属性が付かない）。
    const head = prev.getInnerHTML().replace(TRAILING_BR, "");
    // 移すかどうかは中身の有無で決める（画像だけの項目は文字数 0 でも中身がある）。
    const joinAt = isBlank(prevEl) ? 0 : caretUnits(prevEl);
    if (!isBlank(prevEl)) el.insertAdjacentHTML("afterbegin", deps.sanitize(head));
    prevEl.style.display = "none";
    placeCaret(el, joinAt);
    later(async () => {
      // 部品も同じように、前の項目の子を書いている項目の頭へ移す（HTML から読み直さず、部品そのものを
      // 移す）。読み直すと、前の項目の部品が持つ元の id と重なって GrapesJS に改名され、SVG の
      // url(#id) などの参照が切れる。移した子は書いている項目の id として数えられるので、下の写しでも
      // 改名されず同じ部品が使い回される（元に戻すでも同じ部品が前の項目へ戻る）。
      const html = el.innerHTML;
      const kids = isBlank(prevEl) ? [] : prev.components().models.slice();
      if (kids.length) {
        prev.components().remove(kids, { temporary: true, ...QUIET } as never);
        cmp.components().add(kids, { at: 0, ...QUIET });
      }
      // 部品を移すと GrapesJS が子を描き直すので、キー操作の時点の中身（その後に打たれた文字を含む）へ戻す。
      if (el.innerHTML !== html) el.innerHTML = html;
      // 前の項目を消し、つないだ中身を部品へ写す（同じタスクの中で両方を済ませ、保存・元に戻すで
      // 前の項目だけが消えた状態を作らない）。写すと子が描き直されるので、キャレットを置き直す。
      prev.remove(QUIET);
      const view = cmp.getView() as unknown as { syncContent?: (opts: object) => Promise<void> } | undefined;
      await view?.syncContent?.({ force: true, ...QUIET });
      placeCaret(el, joinAt);
      // 書いている項目は選んだまま（消した前の項目が選ばれていた場合に備えて選び直す）。
      if (cmp.parent()) editor.select(cmp);
      // 画像を含む中身は、GrapesJS が次のタスクでもう一度描き直し、キャレットが頭へ戻る（実測）。
      // その後でも、まだ何も打たれていなければ継ぎ目へ置き直す。
      const settled = el.textContent;
      window.setTimeout(() => {
        if (el.isConnected && el.textContent === settled) placeCaret(el, joinAt);
      }, 0);
    });
  };

  doc.addEventListener(
    "keydown",
    (ev) => {
      // IME の変換確定（日本語入力の Enter）は文字の確定であって改行ではない。
      if (ev.isComposing || ev.keyCode === 229) return;
      if (ev.key !== "Enter" && ev.key !== "Backspace") return;
      if (ev.shiftKey || ev.altKey || ev.metaKey || ev.ctrlKey || !deps.editable()) return;
      const sel = doc.getSelection();
      if (!sel || sel.rangeCount === 0) return;
      const range = sel.getRangeAt(0);
      const at = range.startContainer;
      // キャンバスの要素は、GrapesJS が作ったものはこの窓の、ブラウザが作ったものはキャンバスの iframe の
      // HTMLElement になる。instanceof は窓をまたぐと成り立たないので使わない（closest("li") は HTML の li）。
      const el = (at.nodeType === Node.ELEMENT_NODE ? (at as Element) : at.parentElement)?.closest<HTMLElement>("li");
      // 書いている最中の項目だけを扱う（GrapesJS の編集の切り替えを待たずに DOM で判定する）。
      if (!el || el.contentEditable !== "true" || !el.contains(range.endContainer)) return;
      const cmp = componentOf(el);
      if (!isListItem(cmp) || hasNestedList(el)) return;

      if (ev.key === "Enter") {
        ev.preventDefault();
        ev.stopPropagation();
        split(cmp, el, range);
        return;
      }
      // Backspace は、文字を選んでおらず、キャレットが項目の先頭にあるときだけ扱う。
      if (!range.collapsed) return;
      const before = doc.createRange();
      before.setStart(el, 0);
      before.setEnd(range.startContainer, range.startOffset);
      // 字下げの空白（整形された HTML）は見えないので先頭とみなす。改行・画像・図・動画が前にあれば先頭ではない。
      if (before.toString().trim() !== "" || before.cloneContents().querySelector(`${ATOMIC}, br`)) return;
      const prev = cmp.index() > 0 ? cmp.parent()?.components().at(cmp.index() - 1) : undefined;
      const prevEl = prev?.getEl();
      // 図（SVG）・動画を含む項目へはつながない。その部品は描画用の属性を持つ作りで、書いている
      // 項目へ移すと保存結果に混ざる（GrapesJS もそうした項目を文字の部品にしない）。
      if (!isListItem(prev) || !prevEl || hasNestedList(prevEl) || prevEl.querySelector("svg, video")) return;
      ev.preventDefault();
      ev.stopPropagation();
      join(cmp, el, prev);
    },
    true,
  );
}
