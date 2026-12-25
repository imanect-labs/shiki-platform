/// GrapesJS スライドエディタ（砂箱バンドル本体・Task 11.2・design §4.8.3）。
///
/// 役割は「選択中の 1 枚の HTML をキャンバス上で編集する」ことに限定する。スライド一覧・
/// 並べ替え・Yjs 同期・保存・ツールバー（挿入・書式・元に戻す）はすべて親（アプリオリジン）の
/// 責務。GrapesJS 既定のパネル UI は出さず、親のツールバーからのコマンド（`cmd`/`insert`/
/// `format`/`style`/`text-kind`）を実行し、選択と書式の状態（`state`）を親へ返す。
/// 編集結果はデバウンスして `slide:changed` で親へ返し、親が Yjs へ差分適用する。
///
/// 設定方針:
/// - `avoidInlineStyle: false`・`forceClass: false` — スタイルはインライン style 属性に書き、
///   読み込んだ style 属性もそのまま持つ（スライド HTML の自己完結性・サニタイズ・pptx 変換のため。
///   CSS ルールの別持ちをしない）
/// - キャンバスは 1280×720 固定。描画 CSS はデザインシステム（src/lib/slides/design.ts）の
///   単一定義をビューア・pptx 計測と共有する（WYSIWYG）
/// - スクリプト実行はしない（GrapesJS 既定で component script は無効・allowScripts 未設定）

import createDOMPurify from "dompurify";
import grapesjs, { type Component, type Editor } from "grapesjs";

import {
  SLIDE_PURIFY_CONFIG,
  escapeHtml,
  resolveTheme,
  safeBackground,
  slideChromeCss,
  slideChromeHtml,
  slideCss,
  type SlideChrome,
  type SlideTheme,
} from "../../src/lib/slides/design";
import { colsChartFit, hbarFit, slideFit, statFit, tableCenter, tableNarrow } from "../../src/lib/slides/fit";
import { IMAGE_SLOT_CLASS, INSERT_BLOCKS, layoutOf } from "../../src/lib/slides/layouts";
import { MAX_SLIDE_HTML_CHARS } from "../../src/lib/slides/limits";
import {
  type ChartData,
  type ChartRow,
  parseChartData,
  parseChartRows,
  readChart,
  sameChart,
  writeChart,
} from "../../src/lib/slides/chart-data";
import { relayout } from "../../src/lib/slides/relayout";
import { acceptPort, type EditorState, type HostMessage, type SandboxMessage } from "./bridge";
import { readTable, registerTableCells, runTableOp, watchTableKeys } from "./table";
import { chartOfSelection, fitFigure, isFigureValue, readFigure, setMilestone, stepFigure } from "./figure";
import { watchImageFiles } from "./image-files";
import { watchPaste } from "./paste";
import { liveHtml, liveMark } from "./live-html";
import { watchListKeys } from "./list-keys";
import {
  canvasImages,
  DRIVE_IMAGE_ATTR,
  driveImageId,
  imagePins,
  imageBlockHtml,
  imageState,
  stripImageSrc,
} from "./images";
import { limitImageResize } from "./image-resize";

/// キャンバスへロードする HTML のサニタイズ（PIT-40 第2層・共同編集の WS 直伝搬は
/// サーバの書込サニタイズを通らないため、描画面へ入れる前にここでも落とす）。
const purify = createDOMPurify(window);
const sanitizeForCanvas = (html: string): string =>
  purify.sanitize(html, SLIDE_PURIFY_CONFIG) as unknown as string;

const WRAPPER = '[data-gjs-type="wrapper"]';
/// デッキの枠（ページ番号・フッター）。GrapesJS の管理外に置くため、本文（body）ではなく
/// html 直下に置く（編集の対象にも、保存する HTML にも入らない）。
const CHROME = "html > .slide-chrome";

/// 選択枠（outline）の太さと要素からの距離（キャンバス座標の px）。操作バーはこの枠の外に置く。
const SELECT_RING_WIDTH = 3;
const SELECT_RING_OFFSET = 6;

/// 選んだ要素の外にある文字の矩形（キャンバス文書の座標）。本文と、本文の外に置くデッキの枠
/// （ページ番号・フッター）を見る。操作バーの置き場所を選ぶのに使う。
function textRectsOutside(el: HTMLElement): DOMRect[] {
  const doc = el.ownerDocument;
  const rects: DOMRect[] = [];
  const range = doc.createRange();
  for (const root of [doc.body, doc.querySelector(CHROME)]) {
    if (!root) continue;
    const walker = doc.createTreeWalker(root, NodeFilter.SHOW_TEXT);
    for (let node = walker.nextNode(); node; node = walker.nextNode()) {
      if (!node.nodeValue?.trim() || el.contains(node)) continue;
      range.selectNodeContents(node);
      for (const r of range.getClientRects()) if (r.width > 0 && r.height > 0) rects.push(r);
    }
  }
  return rects;
}

/// 空の画像の枠に出す絵（写真の記号・線だけ。色は mask で付ける）。
const SLOT_ICON = `data:image/svg+xml,${encodeURIComponent(
  '<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#000" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round"><rect x="3" y="4" width="18" height="16" rx="2.5"/><circle cx="9" cy="9.5" r="1.8"/><path d="m21 16-5-5-9 9"/></svg>',
)}`;

/// 空の画像の枠か。
function isImageSlot(cmp: Component): boolean {
  const cls = String(cmp.getAttributes().class ?? "").split(/\s+/);
  return String(cmp.get("tagName") ?? "").toLowerCase() === "div" && cls.includes(IMAGE_SLOT_CLASS);
}

/// 部品のタグ名（小文字）。
function tagName(cmp: Component): string {
  return String(cmp.get("tagName") ?? "").toLowerCase();
}

/// 写真のレイアウト（写真と説明・全面写真）の最上位か。
function isPhotoLayout(cmp: Component | null | undefined): cmp is Component {
  return !!cmp && tagName(cmp) === "section" && /\blayout-(photo|cover)\b/.test(String(cmp.getAttributes().class ?? ""));
}

/// 写真のレイアウトの文の段（写真・枠でない最上位の div）。
function photoColumnOf(section: Component): Component | undefined {
  return section.components().find((c: Component) => tagName(c) === "div" && !isImageSlot(c));
}

/// キャンバス文書の CSS（テーマ・背景で作り直す）。編集時だけの補助表示もここに足す。
function canvasCss(theme: SlideTheme, bg: string | undefined): string {
  return `
  html { margin: 0; width: 1280px; height: 720px; overflow: hidden; background: transparent; }
  body { margin: 0; }
  ${slideCss(WRAPPER, theme, bg)}
  /* 空のレイアウト（白紙）には追加の手がかりを出す（編集キャンバスだけ・書き出しには出ない）。 */
  ${WRAPPER} > [class*="layout-"]:empty { align-items: center; justify-content: center; }
  ${WRAPPER} > [class*="layout-"]:empty::after {
    content: "ツールバーの「挿入」から要素を追加"; font-size: 22px; color: var(--slide-muted);
    border: 2px dashed var(--slide-border); border-radius: 16px; padding: 28px 40px;
  }
  /* 空の画像の枠（写真のレイアウト）: 編集キャンバスだけに見せる。ダブルクリック・ドロップで画像を入れる。 */
  ${WRAPPER} .${IMAGE_SLOT_CLASS} {
    display: flex; flex-direction: column; align-items: center; justify-content: center; gap: 14px;
    background: color-mix(in srgb, var(--slide-accent) 7%, var(--slide-bg));
    border: 2px dashed color-mix(in srgb, var(--slide-accent) 45%, transparent); cursor: pointer;
  }
  ${WRAPPER} .${IMAGE_SLOT_CLASS}::before {
    content: ""; width: 64px; height: 64px; background: var(--slide-accent);
    -webkit-mask: url("${SLOT_ICON}") center / contain no-repeat; mask: url("${SLOT_ICON}") center / contain no-repeat;
  }
  ${WRAPPER} .${IMAGE_SLOT_CLASS}::after {
    content: "画像を入れる\\Aダブルクリックで選ぶか、ファイルをドロップ"; white-space: pre-line; text-align: center;
    font-size: 18px; line-height: 1.7; color: var(--slide-muted);
  }
  /* 全面写真では枠が全面に敷かれ、下端に見出しの帯が重なるので、手がかりは上寄りに置く
     （描画 CSS の全面に敷く指定より強くするため、クラスを重ねる）。 */
  ${WRAPPER} .layout-cover > .${IMAGE_SLOT_CLASS}.${IMAGE_SLOT_CLASS} {
    inset: 20px; width: auto !important; height: auto !important; border-radius: 16px; justify-content: flex-start;
    padding-top: 120px; background: rgba(255, 255, 255, 0.08); border-color: rgba(255, 255, 255, 0.55);
  }
  ${WRAPPER} .layout-cover > .${IMAGE_SLOT_CLASS}::before { background: #fff; }
  ${WRAPPER} .layout-cover > .${IMAGE_SLOT_CLASS}::after { color: rgba(255, 255, 255, 0.86); }
  ${WRAPPER} [contenteditable="true"] { outline: none; caret-color: var(--slide-accent); }
  /* 選択・ホバーの枠は字に密着させず少し離す（キャンバスは縮小表示なので太さ・間隔は表示の約 1.5 倍）。 */
  /* 青い枠は色面（表紙・章扉・パネル・濃い背景）では地に溶けるので、要素の縁に白い細線を添えて
     どの地でも見えるようにする（白い地では白線は見えず、青い枠だけになる）。 */
  .gjs-selected {
    outline: ${SELECT_RING_WIDTH}px solid #3b6cf6 !important; outline-offset: ${SELECT_RING_OFFSET}px !important;
    box-shadow: 0 0 0 2px rgba(255, 255, 255, 0.85);
  }
  /* 文字を編集中は枠の内側を薄く塗り、選んだだけの状態（移動・複製・削除の対象）と見分けられるようにする。 */
  .gjs-selected[contenteditable="true"] {
    box-shadow: 0 0 0 2px rgba(255, 255, 255, 0.85), inset 0 0 0 9999px rgba(59, 108, 246, 0.07),
      0 0 0 ${SELECT_RING_OFFSET}px rgba(59, 108, 246, 0.07);
  }
  .gjs-hovered {
    outline: 2px dashed rgba(59, 108, 246, 0.6) !important; outline-offset: ${SELECT_RING_OFFSET}px !important;
  }
  .gjs-hovered:not(.gjs-selected) { box-shadow: 0 0 0 1.5px rgba(255, 255, 255, 0.6); }
  ${slideChromeCss(CHROME, theme, bg)}
  `;
}

/// 編集結果の親への通知デバウンス（タイプ中の全キーで送らない）。
const CHANGE_DEBOUNCE_MS = 300;

/// GrapesJS の UI 文言（core に ja ロケールが無いため、露出する文言を自前で供給する）。
const JA_MESSAGES = {
  domComponents: {
    names: {
      "": "ボックス",
      wrapper: "スライド",
      text: "テキスト",
      comment: "コメント",
      image: "画像",
      video: "動画",
      label: "ラベル",
      link: "リンク",
      map: "地図",
      tfoot: "表のフッター",
      tbody: "表の本体",
      thead: "表のヘッダー",
      table: "表",
      row: "行",
      cell: "セル",
    },
  },
} as const;

/// 要素の表示名（選択バッジ・親のツールバー表示）。
const TAG_LABELS: Record<string, string> = {
  h1: "タイトル",
  h2: "見出し",
  h3: "小見出し",
  h4: "小見出し",
  p: "テキスト",
  ul: "箇条書き",
  ol: "番号付きリスト",
  li: "リスト項目",
  table: "表",
  td: "セル",
  th: "見出しセル",
  blockquote: "引用",
  img: "画像",
  hr: "区切り線",
  section: "レイアウト",
  a: "リンク",
  span: "テキスト",
};

const TEXT_TAGS = new Set(["h1", "h2", "h3", "h4", "h5", "h6", "p", "li", "blockquote", "span", "td", "th", "a", "pre"]);
/// テキストの種類の切替（タイトル/見出し/小見出し/本文）を許す要素。
const RETAGGABLE = new Set(["h1", "h2", "h3", "h4", "p"]);

function boot() {
  const editor: Editor = grapesjs.init({
    container: "#gjs",
    height: "100%",
    width: "auto",
    fromElement: false,
    storageManager: false,
    // 既定パネル（ブロック・スタイル・レイヤー等）は出さない。操作は親のツールバーが持つ。
    panels: { defaults: [] },
    undoManager: { trackSelection: false },
    avoidInlineStyle: false,
    // 読み込んだ HTML の style 属性を、部品ごとのクラス（`c123`）と CSS ルールへ移さない。保存は
    // HTML だけを書き戻すので、移されたスタイルは次の編集で黙って失われる（文字色・塗り・揃え）。
    forceClass: false,
    // アイコン CSS はバンドルへ同梱済み（CDN 読み込みを発生させない・CSP で遮断される）。
    cssIcons: "",
    // 外からのドロップ（HTML・リンク・画像ファイル）を部品として入れない。GrapesJS はそれをサニタイズせず
    // 部品にする（書いている文字の中へのドロップは paste.ts が書式を落として入れる）。
    canvas: { styles: [], scripts: [], allowExternalDrop: false },
    deviceManager: { devices: [{ id: "slide", name: "スライド", width: "1280px", height: "720px" }] },
    // detectLocale は "ja-JP" を拾って messages["ja"] にヒットしない（実測）ため固定する。
    i18n: { locale: "ja", detectLocale: false, localeFallback: "en", messages: { ja: JA_MESSAGES } },
  });
  editor.setDevice("slide");
  // 保存は親が slide:changed で行う。GrapesJS は storageManager: false でも autosave が有効のままで、
  // 変更数が増えるたびに store() が編集中の文字を部品へ読み直す（sync:content）。そのたびに編集中の
  // 要素の中身が描き直されてキャレットが先頭へ飛び、打った文字の順が入れ替わる（実測）ので止める。
  editor.Storage.setAutosave(false);
  // 表のセルを文字の部品として読む（スライドの読み込みより前に）。
  registerTableCells(editor);
  // 画像のダブルクリックで GrapesJS の素材管理（URL 入力・アップロード）を開かない。画像はドライブの
  // ファイルを親の「挿入」から入れる（任意の URL を src に入れさせない）。
  editor.DomComponents.addType("image", { view: { onActive: () => undefined } });

  let theme: SlideTheme = resolveTheme(null);
  let bgOverride: string | undefined;

  // キャンバス（スライド内）へ描画 CSS を注入する。フレームは device 切替等で再生成され得る
  // ため、load 系イベントごとに冪等に差し込み、テーマ・背景の変更で中身を差し替える。
  /// キャンバス文書へのイベント登録（定義は状態通知の節。applyCanvasCss がフレームの差し替え後にも呼ぶ）。
  let watchCanvasDoc: () => void = () => undefined;
  const applyCanvasCss = () => {
    const doc = editor.Canvas.getDocument();
    if (!doc?.head) return;
    // 文節での折り返し（word-break: auto-phrase）は lang="ja" の文書でしか効かない。閲覧（srcdoc）・
    // pptx 計測と同じ折り返しにするため、キャンバス文書にも付ける（フレームの読込の前後どちらでも付くよう、
    // CSS を当てるたびに確かめる）。
    if (doc.documentElement.lang !== "ja") doc.documentElement.lang = "ja";
    watchCanvasDoc();
    let style = doc.getElementById("shiki-slide-base");
    if (!style) {
      style = doc.createElement("style");
      style.id = "shiki-slide-base";
      doc.head.appendChild(style);
    }
    style.textContent = canvasCss(theme, bgOverride);
  };
  editor.on("load canvas:frame:load", applyCanvasCss);

  // キャンバスを表示領域へフィットさせる（1280×720 の論理キャンバスを等倍縮尺＋中央寄せ）。
  // パネルの増減で Canvas 要素の実寸が確定するのはレイアウト後のため、rAF で 1 拍置いてから
  // 計測し、フレーム再生成（canvas:frame:load）でも取り直す。
  const fitCanvas = () => {
    requestAnimationFrame(() => {
      const canvas = editor.Canvas;
      if (typeof canvas.fitViewport === "function") {
        canvas.fitViewport({ gap: 28 });
      } else {
        const container = canvas.getElement();
        if (!container) return;
        const scale = Math.min(container.clientWidth / 1280, container.clientHeight / 720) * 0.94;
        if (scale > 0 && Number.isFinite(scale)) canvas.setZoom(scale * 100);
      }
      // GrapesJS は拡縮・移動のたびにクリックでの選択（既定コマンド）を止め、300ms 後に戻す（連続ズーム
      // 中のちらつき防止）。ここで合わせた直後はその間クリックしても選べない（開いた直後の操作が効かない）
      // ので、すぐ戻す。
      (editor.getModel() as unknown as { runDefault?: (opts: object) => void }).runDefault?.({ preserveSelected: 1 });
    });
  };
  editor.on("load canvas:frame:load", fitCanvas);
  window.addEventListener("resize", fitCanvas);

  // デバッグ・e2e 用の限定フック（砂箱オリジン内のみ・親からは不可達）。
  (window as unknown as { __shikiEditor?: unknown }).__shikiEditor = editor;

  let port: MessagePort | null = null;
  let currentId: string | null = null;
  let editable = true;
  /// 元に戻すの履歴を空にするたびに増える世代（親は、これが変われば履歴が作り直されたと分かる）。
  /// 砂箱を作り直すと 0 からやり直さないよう、乱数から始める（前の砂箱の控えと取り違えない）。
  let historyEpoch = Math.floor(Math.random() * 1e9);
  const clearHistory = () => {
    editor.UndoManager.clear();
    historyEpoch += 1;
  };

  // 一覧で選んだレイアウト。組み直しは図表・表を持ち越すので、HTML からは 白紙と見出しと箇条書き などを
  // 見分けられない。取り消し履歴の項目に結び付けて覚え、取り消し・やり直しで選択も一緒に戻す・進める
  // （HTML で見分けると、同じ HTML に戻ったときに取り違える）。`detected` は組み直した HTML の推定。
  type ChosenLayout = { layout: string; detected: string | null };
  const chosenAt = new WeakMap<object, ChosenLayout>();
  /// 履歴の始まりで効いている選択（スライドを開き直したときに、前の選択を引き継ぐ）。
  let chosenAtStart: ChosenLayout | null = null;
  const chosenBySlide = new Map<string, ChosenLayout>();
  /// 処理を終えた最後の組み直しの番号。
  let relayoutReq = 0;
  type HistoryStack = {
    models: object[];
    on: (event: "remove", fn: (item: object, stack: HistoryStack, opts: { index?: number }) => void) => void;
  };
  const historyStack = () => editor.UndoManager.getStack() as unknown as HistoryStack;
  const historyItems = () => historyStack().models;
  // 履歴が上限に達すると、先頭の項目から捨てられる。そこにあった選択は、残った履歴の始まりへ引き継ぐ。
  // （取り消した先を捨てるときは末尾から外れる。最後の 1 件を外すときも index は 0 なので、残りの有無で見分ける。）
  historyStack().on("remove", (item, stack, opts) => {
    const chosen = chosenAt.get(item);
    if (chosen && opts.index === 0 && stack.models.length > 0) chosenAtStart = chosen;
  });
  /// いまの本文のレイアウトの推定（undefined は求め直しが要る）。本文の書き出しは重いので、状態を知らせる
  /// たびには求めない。部品の増減・取り消しの後と、保存で本文を書き出したときに更新する。
  let detectedNow: string | null | undefined;
  editor.on("component:add component:remove undo redo", () => {
    detectedNow = undefined;
  });
  const findChosen = (): ChosenLayout | null => {
    const items = historyItems();
    for (let i = editor.UndoManager.getPointer(); i >= 0; i -= 1) {
      const chosen = items[i] && chosenAt.get(items[i]);
      if (chosen) return chosen;
    }
    return chosenAtStart;
  };
  /// いま効いている選択。その後の編集で推定が変わっていたら null。
  const currentChosen = (): ChosenLayout | null => {
    const chosen = findChosen();
    if (!chosen) return null;
    if (detectedNow === undefined) detectedNow = layoutOf(currentHtml());
    return detectedNow === chosen.detected ? chosen : null;
  };
  // ⌘Z・⇧⌘Z は親に決めさせる（スライドの追加・削除・並べ替えなどデッキの操作は親の履歴にあり、
  // どちらを先に戻すかは親が 2 つの履歴を並べて決める）。GrapesJS の既定の割り当ては外す。
  editor.Keymaps.remove("core:undo");
  editor.Keymaps.remove("core:redo");
  const historyKey = (ev: KeyboardEvent) => {
    if (ev.isComposing || ev.keyCode === 229 || ev.defaultPrevented) return;
    const mod = ev.metaKey || ev.ctrlKey;
    if (!mod || ev.altKey) return;
    // ラテン文字以外の配列でも効くよう、物理キーでも見る。
    const key = ev.key.toLowerCase();
    let op: "undo" | "redo" | null = null;
    if (key === "z" || ev.code === "KeyZ") op = ev.shiftKey ? "redo" : "undo";
    else if ((key === "y" || ev.code === "KeyY") && ev.ctrlKey && !ev.shiftKey) op = "redo";
    // 文字を書いている最中は、ブラウザの文字の取り消しに任せる（従来どおり）。
    if (!op || rteEditing()) return;
    ev.preventDefault();
    // 状態は少し遅らせて送っている。直前の操作を親が見落とさないよう、先にいまの状態を送る。
    pushStateNow();
    send({ type: "history", op });
  };
  // GrapesJS はキャンバスのキー操作を、写した事象（`_parentEvent` 付き）として外側の文書へも送る。
  // キャンバスの分はキャンバスの文書で受けるので、写しは数えない（1 回の ⌘Z で 2 つ戻さない）。
  document.addEventListener("keydown", (ev) => {
    if (!(ev as KeyboardEvent & { _parentEvent?: Event })._parentEvent) historyKey(ev);
  });

  // デッキの枠を描き直す（枠の出し方はスライドの最上位のレイアウトで決まる）。
  let chrome: SlideChrome | undefined;
  const applyChrome = () => {
    const doc = editor.Canvas.getDocument();
    if (!doc?.documentElement) return;
    doc.documentElement.querySelector(":scope > .slide-chrome")?.remove();
    // 枠の出し方はスライドの最上位の要素と、その直下の要素（左右分割の色面の位置）のタグとクラスだけで決まる
    // （本文全体を文字列にしない）。キャンバスの body の先頭には GrapesJS の style などが入るので、DOM ではなく部品の木から取る。
    // 直下の要素は中身を持たない自己終了の形で書く（img など閉じタグを持たない要素も同じ形で数える）。
    const top = editor.getWrapper()?.components().at(0)?.getEl();
    const open = (el: Element) => `<${el.tagName.toLowerCase()} class="${escapeHtml(el.getAttribute("class") ?? "")}"`;
    const head = top
      ? `${open(top)}>${Array.from(top.children, (c) => `${open(c)}/>`).join("")}</${top.tagName.toLowerCase()}>`
      : "";
    const html = currentId ? slideChromeHtml(head, chrome, Boolean(bgOverride)) : "";
    if (html) doc.documentElement.insertAdjacentHTML("beforeend", html);
  };
  editor.on("canvas:frame:load", applyChrome);
  // 段を並べ替える・色面のクラスを付け外しすると、左右分割の色面の位置が変わるので描き直す（続けて起きる分はまとめる）。
  let chromeFrame = 0;
  const queueChrome = () => {
    if (chromeFrame) return;
    chromeFrame = requestAnimationFrame(() => {
      chromeFrame = 0;
      applyChrome();
    });
  };
  editor.on("component:add component:remove component:update:classes", queueChrome);
  // 親からのロード適用中は change を親へ返さない（エコー抑制の砂箱側半分）。
  let applyingRemote = false;
  let pending: number | null = null;
  /// キャンバスで変換（IME）の最中か。未確定の文字を保存・共有しない。
  let composing = false;

  const send = (msg: SandboxMessage) => port?.postMessage(msg);
  // 画像（ドライブ参照）の表示。src の差し替えは保存・元に戻すに乗せない。
  const images = canvasImages(editor, (fn) => {
    const was = applyingRemote;
    applyingRemote = true;
    try {
      fn();
    } finally {
      applyingRemote = was;
    }
  });
  const pins = imagePins(editor);
  // 貼り付け・ドロップした画像を入れる位置（アップロードの間に選択が移っても、落とした位置に入れる）。
  const anchors = imagePins(editor, () => true);
  // 空の画像の枠（選ぶ・アップロードする間に選択が移っても、始めたときの枠に入れる）。
  const slotPins = imagePins(editor, isImageSlot);
  limitImageResize(editor);
  // 元に戻す・やり直すで参照が変わった画像（差し替えの取り消しなど）に、その参照の絵を入れ直す。
  editor.on("undo redo", () => images.apply());
  // 砂箱の文書（スライドの外の余白・GrapesJS の操作バー）のクリック・Escape も親へ知らせる。
  // スライドの中（キャンバスの文書）は watchCanvasDoc で付ける。
  // 1 回の操作で両方の文書から届くことがあるので、続けて来た合図は 1 通にまとめる。
  let dismissQueued = false;
  const dismiss = () => {
    if (dismissQueued) return;
    dismissQueued = true;
    setTimeout(() => {
      dismissQueued = false;
      send({ type: "canvas:dismiss" });
    }, 0);
  };
  const dismissOnEscape = (ev: KeyboardEvent) => {
    if (ev.key === "Escape" && !ev.isComposing) dismiss();
  };
  document.addEventListener("pointerdown", dismiss, true);
  // 画像ファイルの貼り付け・ドロップ（#1624）。ファイルは読まずに親へ渡し、親がドライブへ上げてから
  // 参照で入れる。ドロップは落とした位置の要素、貼り付けはそのときの選択の後ろに入る（その要素を合札で
  // 覚えて親へ渡し、入れるときに返してもらう）。
  const takeImageFiles = (files: File[], at: Element | null) => {
    if (!editable || !currentId) return;
    const wrapper = editor.getWrapper();
    let el = at;
    while (el) {
      const cmp = (el as Element & { __gjsv?: { model?: Component } }).__gjsv?.model;
      if (cmp && cmp !== wrapper) {
        editor.select(cmp);
        break;
      }
      el = el.parentElement;
    }
    // 空の画像の枠へ落とした・枠を選んで貼り付けたら、最初の 1 枚はその枠に入れる（残りはその画像の後ろ）。
    const target = editor.getSelected();
    const anchor = target && target !== wrapper ? anchors.hold(target) : null;
    const slot = target && isImageSlot(target) ? slotPins.hold(target) : null;
    files.forEach((file, i) => {
      const name = file.name.slice(0, 200);
      send({
        type: "image:file",
        file,
        name,
        ...(anchor ? { at: anchor } : {}),
        ...(i === 0 && slot ? { slot } : {}),
      });
    });
  };
  // 外からファイルを運んでいる間は受け口を見せる。dragover は運んでいる間ずっと届くので、途切れたら
  // （画面の外へ出た・やめた）少し待って隠す（dragleave は子要素の出入りでも届き、当てにならない）。
  const dropCue = document.createElement("div");
  dropCue.className = "shiki-drop";
  dropCue.setAttribute("aria-hidden", "true");
  dropCue.append(Object.assign(document.createElement("span"), { textContent: "ドロップして画像を入れる" }));
  document.body.append(dropCue);
  let cueTimer: number | null = null;
  const dragging = (on: boolean) => {
    if (cueTimer !== null) window.clearTimeout(cueTimer);
    cueTimer = null;
    if (!on) {
      dropCue.removeAttribute("data-on");
      return;
    }
    dropCue.setAttribute("data-on", "");
    cueTimer = window.setTimeout(() => dragging(false), 250);
  };
  // スライドの外の余白へ落としたファイルも受ける（受けないとブラウザが砂箱の画面でファイルを開く）。
  watchImageFiles(document, { editable: () => editable, files: takeImageFiles, dragging });
  document.addEventListener("keydown", dismissOnEscape, true);

  /// getHtml はラッパ（body タグ）込みで返るため剥がす（スライド HTML は body 直下の断片）。
  /// 文字を書いている最中なら、その要素の中身は画面の文字で置き換える（liveHtml）。
  const currentHtml = () => {
    const editing = editor.getEditing();
    const el = editing?.getEl();
    const mark = editing && el ? liveMark() : null;
    // 画像に差し込んだ data URL は保存しない（stripImageSrc）。
    const attributes = (cmp: Component, attrs: Record<string, unknown>) => {
      const kept = stripImageSrc(cmp, attrs);
      return mark && cmp === editing ? { ...kept, [mark.name]: mark.value } : kept;
    };
    const html = editor
      .getHtml({ attributes })
      .replace(/^\s*<body[^>]*>/, "")
      .replace(/<\/body>\s*$/, "");
    return mark && editing && el ? liveHtml(html, mark, editing.getInnerHTML(), el) : html;
  };

  /// 短い文を大きく見せる段を、閲覧・発表と同じ見積もりでキャンバスの地に付ける（スライドの HTML には入れない）。
  const applyFit = (html: string) => {
    const el = editor.getWrapper()?.getEl();
    if (!el) return;
    const fit = currentId ? String(slideFit(html)) : "0";
    // 長い数値を縮める段も同じく付ける。
    const stat = currentId ? String(statFit(html)) : "0";
    // 文の短い表の列を狭める列の番号も同じく付ける。
    const narrow = currentId ? tableNarrow(html).join(" ") : "";
    // 値の短い比較表の値を中央にそろえるかも同じく付ける。
    const center = currentId ? tableCenter(html) : false;
    // 横棒の値を棒の端に置くため、棒の右に取っておく幅も同じく付ける。
    const hval = currentId ? String(hbarFit(html)) : "0";
    // 段組の中のグラフを下端に収まる高さに低くする値も同じく付ける。
    const cchart = currentId ? String(colsChartFit(html)) : "0";
    if (
      (el.getAttribute("data-fit") ?? "0") === fit &&
      (el.getAttribute("data-stat") ?? "0") === stat &&
      (el.getAttribute("data-tnarrow") ?? "") === narrow &&
      el.hasAttribute("data-tcenter") === center &&
      (el.getAttribute("data-hval") ?? "0") === hval &&
      (el.getAttribute("data-cchart") ?? "0") === cchart
    )
      return;
    if (fit === "0") el.removeAttribute("data-fit");
    else el.setAttribute("data-fit", fit);
    if (stat === "0") el.removeAttribute("data-stat");
    else el.setAttribute("data-stat", stat);
    if (narrow) el.setAttribute("data-tnarrow", narrow);
    else el.removeAttribute("data-tnarrow");
    if (center) el.setAttribute("data-tcenter", "");
    else el.removeAttribute("data-tcenter");
    if (hval === "0") el.removeAttribute("data-hval");
    else el.setAttribute("data-hval", hval);
    if (cchart === "0") el.removeAttribute("data-cchart");
    else el.setAttribute("data-cchart", cchart);
    pushState();
  };

  /// 送った slide:changed の番号と、スライドごとの最後の保存（親が受け取ったと分かるまで持つ）。
  let changeSeq = 0;
  const unseenSaves = new Map<string, { seq: number; html: string }>();
  const sendChanged = (id: string, html: string) => {
    changeSeq += 1;
    // 大きすぎる保存は親が受け取らない。覚えると、後から届くほかの人の本文より優先し続けてしまう。
    if (html.length <= MAX_SLIDE_HTML_CHARS) unseenSaves.set(id, { seq: changeSeq, html });
    else unseenSaves.delete(id);
    send({ type: "slide:changed", id, html, seq: changeSeq });
    const detected = layoutOf(html);
    if (detected !== detectedNow) {
      detectedNow = detected;
      pushState();
    }
  };
  /// 親から届いた本文と、行き違いになった自分の保存のうち、新しい方。親は届いた保存で本文を置き換えるが、
  /// 砂箱へは送り返さないので、古い本文で開くと次の編集が保存を巻き戻す。
  const latestHtml = (id: string, html: string, seen: unknown): string => {
    // 親が受け取り終えた控えは、どのスライドの分も手放す（番号を添えない版の親なら、控えは使わない）。
    const upTo = Number.isSafeInteger(seen) ? (seen as number) : Infinity;
    for (const [key, save] of unseenSaves) if (save.seq <= upTo) unseenSaves.delete(key);
    return unseenSaves.get(id)?.html ?? html;
  };

  const scheduleChange = () => {
    if (applyingRemote || !currentId || composing) return;
    if (pending !== null) window.clearTimeout(pending);
    pending = window.setTimeout(() => {
      pending = null;
      // 変換中の文字（未確定）は送らない。変換を終えたら送り直す。
      if (!currentId || composing) return;
      const html = currentHtml();
      applyFit(html);
      sendChanged(currentId, html);
    }, CHANGE_DEBOUNCE_MS);
  };

  // ── 状態（選択・書式・元に戻す）の親への通知 ──────────────────────────────

  const rteEditing = (): boolean => Boolean(editor.getEditing());

  const tagOf = (cmp: Component | undefined | null): string =>
    String(cmp?.get("tagName") ?? "").toLowerCase();

  /// 表示中のスライドの中身が 1280×720 の外へはみ出しているか。スライドの地（wrapper）は
  /// overflow: hidden なので、はみ出した分は閲覧・発表・pptx のどれでも切れて見えない。
  /// 子孫の矩形が地の外（1px の誤差は許す）に出ているかで測る。
  const measureOverflow = (): boolean => {
    const root = editor.Canvas.getBody();
    if (!root || !currentId) return false;
    const box = root.getBoundingClientRect();
    if (box.width === 0 || box.height === 0) return false;
    for (const el of root.querySelectorAll<HTMLElement>("*")) {
      const r = el.getBoundingClientRect();
      if (r.width === 0 && r.height === 0) continue;
      // 上下左右のどちらにはみ出しても切れる（題を下に寄せる表紙・章扉では、増えた分が上へはみ出す）。
      if (r.bottom > box.bottom + 1 || r.right > box.right + 1 || r.top < box.top - 1 || r.left < box.left - 1) {
        return true;
      }
    }
    return false;
  };

  /// 選択要素の計算済みスタイルから、ツールバーに出す書式の状態を読む。
  const readState = (): EditorState => {
    const um = editor.UndoManager;
    const base = {
      canUndo: um.hasUndo(),
      canRedo: um.hasRedo(),
      history: { epoch: historyEpoch, pointer: um.getPointer() },
      relayout: { slide: currentId, layout: currentChosen()?.layout ?? null, req: relayoutReq },
      editable,
      overflow: measureOverflow(),
    };
    const cmp = editor.getSelected();
    const el = cmp?.getEl() as HTMLElement | undefined;
    if (!cmp || !el || !el.ownerDocument?.defaultView) return { ...base, selection: null };
    const cs = el.ownerDocument.defaultView.getComputedStyle(el);
    const tag = tagOf(cmp);
    const isText = TEXT_TAGS.has(tag) || cmp.get("type") === "text";
    const editing = rteEditing();
    // RTE 中は文字選択位置の書式（queryCommandState）を優先する。
    const doc = el.ownerDocument;
    const q = (name: string, fallback: boolean) => {
      if (!editing) return fallback;
      try {
        return doc.queryCommandState(name);
      } catch {
        return fallback;
      }
    };
    const weight = Number(cs.fontWeight) || 400;
    return {
      ...base,
      selection: {
        tag,
        label: TAG_LABELS[tag] ?? (isText ? "テキスト" : "ボックス"),
        isText,
        retaggable: RETAGGABLE.has(tag),
        isLayout: tag === "section" && cmp.parent()?.get("type") === "wrapper",
        editingText: editing,
        fontSize: Math.round(parseFloat(cs.fontSize) || 0),
        color: cs.color,
        backgroundColor: cs.backgroundColor,
        textAlign: cs.textAlign,
        bold: q("bold", weight >= 600),
        italic: q("italic", cs.fontStyle === "italic"),
        underline: q("underline", cs.textDecorationLine.includes("underline")),
        strike: q("strikeThrough", cs.textDecorationLine.includes("line-through")),
        figure: readFigure(cmp),
        table: readTable(cmp),
        image: imageState(cmp),
        slot: isImageSlot(cmp),
      },
    };
  };

  let stateTimer: number | null = null;
  const pushStateNow = () => {
    if (stateTimer !== null) {
      window.clearTimeout(stateTimer);
      stateTimer = null;
    }
    if (port) send({ type: "state", state: readState() });
  };
  const pushState = () => {
    if (stateTimer !== null) return;
    stateTimer = window.setTimeout(() => {
      stateTimer = null;
      if (port) send({ type: "state", state: readState() });
    }, 30);
  };

  // コンポーネント/スタイルの全変更を 1 本のフックで拾う（rte:disable = テキスト編集の確定）。
  // 元に戻す/やり直しは component:update を出さない変更（図の値のクラス）も戻すので、ここで確定する。
  editor.on("component:add component:remove style:change rte:disable undo redo", () => {
    scheduleChange();
    pushState();
  });
  editor.on("component:update", (cmp?: Component) => {
    // 要素を選ぶだけでも、親の部品の `open`（GrapesJS のレイヤーの開閉・本文には出ない）が変わって届く。
    // それだけの更新では保存しない（選ぶたびに本文全体を書き出して送っていた）。
    const changed = Object.keys(cmp?.changed ?? {});
    if (changed.length === 1 && changed[0] === "open") return;
    scheduleChange();
    pushState();
  });
  editor.on("component:toggled rte:enable update", pushState);

  // 選択要素の操作バー（上へ・移動・複製・削除）は、既定では要素の上端に接して置かれ、要素の外に描く
  // 選択枠と重なる（枠の線とその上の文字を隠す）。枠の外へ離して置き、置き場所は上 → 下 → 右 → 左の
  // 順に、ほかの文字に被らない最初の場所を選ぶ（数字の上の見出し・棒の上の値などを隠すと、その文字を
  // 読むことも押すこともできなくなる）。どこも被るなら、キャンバスに収まる最初の場所に置く。
  let toolbarSide: { el: HTMLElement; index: number } | null = null;
  editor.on("canvas:tools:update", (opts: { type?: string; component?: Component }) => {
    if (opts?.type !== "global") return;
    const bar = editor.Canvas.getToolbarEl();
    const tools = bar?.parentElement;
    const el = (opts.component ?? editor.getSelected())?.getEl();
    if (!bar || !tools || !el) return;
    const w = tools.offsetWidth;
    const h = tools.offsetHeight;
    const bw = bar.offsetWidth;
    const bh = bar.offsetHeight;
    if (bw === 0) return;
    const canvasEl = editor.Canvas.getElement();
    const canvasW = canvasEl?.clientWidth ?? 0;
    const canvasH = canvasEl?.clientHeight ?? 0;
    const zoom = editor.Canvas.getZoom() / 100 || 1;
    const ring = Math.ceil((SELECT_RING_WIDTH + SELECT_RING_OFFSET) * zoom);
    const gap = ring + 4;
    const right = w - bw + ring;
    const candidates: [number, number][] = [
      [right, -bh - gap],
      [right, h + gap],
      [w + gap, -ring],
      [-bw - gap, -ring],
    ];
    const fits = ([x, y]: [number, number]) =>
      tools.offsetLeft + x >= 0 &&
      tools.offsetTop + y >= 0 &&
      tools.offsetLeft + x + bw <= canvasW &&
      tools.offsetTop + y + bh <= canvasH;
    let texts: DOMRect[] | null = null;
    const origin = el.getBoundingClientRect();
    const coversText = ([x, y]: [number, number]) => {
      texts ??= textRectsOutside(el);
      const l = origin.left + x / zoom;
      const t = origin.top + y / zoom;
      const r = l + bw / zoom;
      const b = t + bh / zoom;
      return texts.some((q) => q.left < r && q.right > l && q.top < b && q.bottom > t);
    };
    // 文字を編集中は、打つたびに要素の幅が変わっても置き場所（上・下・右・左）を変えない
    // （打っている最中に操作バーが飛び回らないように。重なりの判定も打鍵ごとには行わない）。
    const kept = toolbarSide && toolbarSide.el === el && rteEditing() ? candidates[toolbarSide.index] : undefined;
    const inCanvas = candidates.filter(fits);
    const chosen = kept && fits(kept) ? kept : (inCanvas.find((c) => !coversText(c)) ?? inCanvas[0] ?? [right, 4]);
    toolbarSide = { el, index: candidates.indexOf(chosen) };
    const [x, y] = chosen;
    bar.style.left = `${x}px`;
    bar.style.top = `${y}px`;
  });

  // グラフの値（chart-value / line-value / hbar-value）を書き換えたら、棒の長さ（点の高さ）を数値の比に合わせ直す
  // （数字と棒が食い違ったまま残らないように。値が読めない・単位が揃わないときは触らない）。
  let editingFigureValue: { cmp: Component; text: string } | null = null;
  editor.on("rte:enable", () => {
    const cmp = editor.getSelected();
    editingFigureValue =
      cmp && isFigureValue(cmp) ? { cmp, text: cmp.getEl()?.textContent ?? "" } : null;
  });
  editor.on("rte:disable", () => {
    const edited = editingFigureValue;
    editingFigureValue = null;
    if (!edited || !editable || (edited.cmp.getEl()?.textContent ?? "") === edited.text) return;
    if (fitFigure(edited.cmp)) {
      scheduleChange();
      pushState();
    }
  });

  // テキスト編集中のキャレット移動・文字選択でも書式表示を追う。キャンバス文書ごとに 1 度だけ付ける
  // （canvas:frame:load はこの登録より先に済んでいることがあるので、スライドの読込でも確かめる）。
  const watchedDocs = new WeakSet<Document>();
  watchCanvasDoc = () => {
    const doc = editor.Canvas.getDocument();
    if (!doc || watchedDocs.has(doc)) return;
    watchedDocs.add(doc);
    doc.addEventListener("selectionchange", () => {
      if (rteEditing()) pushState();
    });
    // 画像は読み終えてから大きさが決まる。はみ出しの判定を読み終えた大きさで取り直す。
    doc.addEventListener(
      "load",
      (ev) => {
        if ((ev.target as Element | null)?.tagName === "IMG") pushState();
      },
      true,
    );
    watchListKeys(doc, editor, { editable: () => editable, sanitize: sanitizeForCanvas });
    watchImageFiles(doc, { editable: () => editable, files: takeImageFiles, dragging });
    // 空の画像の枠をダブルクリックしたら、画像を選ぶ入口（親のドライブの一覧）を開く。
    doc.addEventListener("dblclick", (ev) => {
      const el = ev.target instanceof Element ? ev.target.closest(`.${IMAGE_SLOT_CLASS}`) : null;
      const cmp = (el as (Element & { __gjsv?: { model?: Component } }) | null)?.__gjsv?.model;
      if (!editable || !cmp) return;
      const slot = slotPins.hold(cmp);
      if (!slot) return;
      ev.preventDefault();
      send({ type: "image:pick", slot });
    });
    watchPaste(doc, { editable: () => editable, editingEl: () => editor.getEditing()?.getEl() ?? null });
    doc.addEventListener("compositionstart", () => (composing = true));
    doc.addEventListener("compositionend", () => {
      composing = false;
      scheduleChange();
    });
    // Escape: 文字の編集中なら確定して要素の選択に戻り、要素の選択中なら選択を外す（変換中の Escape は
    // 変換の取り消しなので触らない）。
    doc.addEventListener("keydown", (ev) => {
      // Safari は変換を終える Escape・Enter で先に compositionend を出す（isComposing が偽、keyCode 229）。
      if (ev.isComposing || ev.keyCode === 229 || ev.defaultPrevented) return;
      // 文字を書いていない時: PageUp / PageDown で前・次のスライドへ（作業面と同じ）。
      if ((ev.key === "PageUp" || ev.key === "PageDown") && !rteEditing()) {
        ev.preventDefault();
        send({ type: "canvas:page", delta: ev.key === "PageUp" ? -1 : 1 });
        return;
      }
      // 文字の要素を選んだだけの時: ⌘B / ⌘I / ⌘U は要素全体へ（ツールバーのボタンと同じ。書いている
      // 最中はブラウザが選んだ文字へ掛ける）。
      const mod = ev.metaKey || ev.ctrlKey;
      const format = { b: "bold", i: "italic", u: "underline" }[ev.key.toLowerCase()] as
        | "bold"
        | "italic"
        | "underline"
        | undefined;
      if (mod && !ev.altKey && !ev.shiftKey && format && !rteEditing()) {
        const cmp = editor.getSelected();
        if (editable && cmp && (TEXT_TAGS.has(tagOf(cmp)) || cmp.get("type") === "text")) {
          ev.preventDefault();
          toggleFormat(format);
        }
        return;
      }
      if (ev.key !== "Escape") return;
      if (rteEditing()) {
        ev.preventDefault();
        void commitRte().then(pushState);
      } else if (editor.getSelected()) {
        ev.preventDefault();
        editor.select(undefined);
      }
    });
    // キャンバスの中のクリック・Escape は親の文書に届かない。親のツールバーのポップオーバーを閉じさせる。
    doc.addEventListener("pointerdown", dismiss, true);
    doc.addEventListener("keydown", dismissOnEscape, true);
    doc.addEventListener("keydown", historyKey);
    watchTableKeys(doc, editor, { editable: () => editable });
  };
  editor.on("canvas:frame:load", watchCanvasDoc);
  watchCanvasDoc();

  // 要素選択（選択→AI 指示・Task 11.10）。選択要素の HTML 抜粋を親へ通知する。
  editor.on("component:selected", (cmp: Component | undefined) => {
    if (!currentId) return;
    const html = typeof cmp?.toHTML === "function" ? cmp.toHTML({ attributes: stripImageSrc }) : "";
    if (html) send({ type: "selection", id: currentId, html });
  });
  editor.on("component:deselected", () => send({ type: "selection:clear" }));

  /// ロード直後の構造へ編集上の保護を付ける（最上位レイアウトは移動・削除・複製させない。
  /// ラッパは選べないようにし、余白クリックで選択解除になる）。
  const protectStructure = () => {
    const wrapper = editor.getWrapper();
    wrapper?.set({ selectable: false, hoverable: false, droppable: true });
    wrapper?.components().forEach((child: Component) => {
      const cls = String(child.getAttributes().class ?? "");
      if (tagOf(child) === "section" && cls.includes("layout-")) {
        child.set({ removable: false, draggable: false, copyable: false, name: "レイアウト" });
        // 写真のレイアウトの最上位には、画像・枠を落とせない・貼り付けられない（写真が 2 枚並ぶと文の段が潰れる）。
        if (isPhotoLayout(child)) {
          child.set({ droppable: (src: Component) => tagOf(src) !== "img" && !isImageSlot(src) });
        }
      }
    });
    wrapper?.forEachChild((cmp: Component) => nameComponent(cmp));
  };

  /// 選択枠のバッジに要素の種類（タイトル・見出し・カード…）を出す。
  const nameComponent = (cmp: Component) => {
    // 画像の枠は中へ要素を落とせない（画像を入れると枠ごと置き換わる）。
    if (isImageSlot(cmp)) {
      cmp.set({ droppable: false, name: "画像の枠" });
      return;
    }
    const tag = tagOf(cmp);
    const cls = String(cmp.getAttributes().class ?? "");
    const byClass = cls.includes("card")
      ? "カード"
      : cls.includes("stat-value")
        ? "数値"
        : cls.includes("cols")
          ? "カラム"
          : cls.includes("step")
            ? "ステップ"
            : cls.includes("milestone-date")
              ? "時期"
              : cls.includes("milestone")
                ? "節目"
                : cls.includes("timeline")
                  ? "タイムライン"
                  : null;
    const label = byClass ?? TAG_LABELS[tag];
    if (label && !cmp.get("name")) cmp.set("name", label);
  };
  editor.on("component:add", (cmp: Component) => {
    nameComponent(cmp);
    cmp.forEachChild?.((c: Component) => nameComponent(c));
    // 挿入・複製・元に戻すで戻った画像にも、読み込んである画像を入れる。
    if (driveImageId(cmp) || cmp.components().length > 0) images.apply(cmp);
  });

  /// 未確定の編集を確定して親へ送る（スライド切替時のデータ喪失防止）。
  /// RTE（テキスト編集中）はコンポーネントモデルへの反映が view.disableEditing() 経由でのみ
  /// 確定する（blur や select 解除では確定しない・実測）。
  const commitRte = async () => {
    const editing = editor.getEditing() as unknown as {
      view?: { disableEditing?: () => Promise<void> | void };
      getView?: () => { disableEditing?: () => Promise<void> | void } | undefined;
    } | undefined;
    const view = editing?.getView?.() ?? editing?.view;
    if (view?.disableEditing) await view.disableEditing();
  };

  /// `keepSelection` は選択を外さない（元に戻す前に保存待ちの本文だけを送る。書いている途中の文字は
  /// 親が先に確定させている）。
  const flushCurrent = async (keepSelection = false) => {
    // 送っていない変更（保存待ち・書いている最中の文字）が無ければ送らない（変更の無いスライドを
    // エディタの書き出しで上書きしない）。
    const takePending = () => {
      if (pending === null) return false;
      window.clearTimeout(pending);
      pending = null;
      return true;
    };
    let dirty = takePending() || rteEditing();
    if (!currentId || applyingRemote) return;
    if (keepSelection) {
      if (rteEditing()) await commitRte();
    } else {
      await commitRte();
      editor.select(undefined);
    }
    if (dirty || !keepSelection) await new Promise((r) => window.setTimeout(r, 30));
    dirty = takePending() || dirty;
    if (currentId && dirty) sendChanged(currentId, currentHtml());
  };

  // ── 親ツールバーからのコマンド ─────────────────────────────────────────

  /// ブロックの挿入先: 選択要素の直後（同じ親）→ 無ければ最上位レイアウトの末尾 → ラッパの末尾。
  /// ブロックを兄弟として置けない親（リスト・表の内側、段落・見出し・インラインの中）。
  const NO_BLOCK_CHILD = new Set([
    "ul", "ol", "li", "table", "thead", "tbody", "tfoot", "tr", "td", "th",
    "p", "h1", "h2", "h3", "h4", "h5", "h6", "span", "strong", "b", "em", "i", "u", "s", "a",
  ]);

  /// `anchor` を渡せば、選択ではなくその要素の後ろに入れる。入れた最初の部品を返す（選んだ状態にする）。
  const insertBlock = (html: string, anchor?: Component | null): Component | undefined => {
    let selected = anchor ?? editor.getSelected();
    const wrapper = editor.getWrapper();
    if (!wrapper) return;
    let added: Component[] = [];
    // 項目・セル・文字の中を選んでいるときは、それを含むリスト・表・段落の直後に入れる
    // （<ul> や <tr> の直下・<p> の中に見出しや表を入れると構造が壊れる）。
    while (selected) {
      const up = selected.parent();
      if (!up || up === wrapper || !NO_BLOCK_CHILD.has(tagOf(up))) break;
      selected = up;
    }
    const parent = selected?.parent();
    // 写真のレイアウトの最上位（写真・枠と文の段）には並べない（写真が 2 枚並ぶと文の段が潰れる）。
    // 写真・枠・文の段・レイアウトそのものを選んでいたら、文の段の末尾に入れる。
    const photoSection = selected && tagOf(selected) === "section" ? selected : parent;
    const photoColumn = isPhotoLayout(photoSection) ? photoColumnOf(photoSection) : undefined;
    if (photoColumn) {
      added = photoColumn.components().add(sanitizeForCanvas(html)) as unknown as Component[];
    } else if (selected && parent && parent !== wrapper && !(tagOf(selected) === "section")) {
      added = parent.components().add(sanitizeForCanvas(html), { at: selected.index() + 1 }) as unknown as Component[];
    } else {
      const layout =
        (selected && tagOf(selected) === "section" ? selected : null) ??
        wrapper.components().find((c: Component) => String(c.getAttributes().class ?? "").includes("layout-"));
      const target = layout ?? wrapper;
      added = target.components().add(sanitizeForCanvas(html)) as unknown as Component[];
    }
    const first = Array.isArray(added) ? added[0] : (added as unknown as Component);
    if (first) editor.select(first);
    return first;
  };

  /// 表示中のスライドを別のレイアウトに組み直す（元に戻すで戻せる・1 回の操作として積む）。
  const relayoutSlide = (layoutId: string) => {
    const wrapper = editor.getWrapper();
    if (!wrapper || !editable || !currentId) return;
    const next = relayout(currentHtml(), layoutId);
    if (next === null) return;
    editor.select(undefined);
    const html = sanitizeForCanvas(next);
    const comps = wrapper.components();
    const only = comps.length === 1 ? comps.at(0) : null;
    if (only) only.replaceWith(html);
    else {
      comps.reset();
      comps.add(html);
    }
    protectStructure();
    detectedNow = layoutOf(currentHtml());
    const chosen = { layout: layoutId, detected: detectedNow };
    const item = historyItems()[editor.UndoManager.getPointer()];
    if (item) chosenAt.set(item, chosen);
    else chosenAtStart = chosen;
  };

  /// 選択中のグラフを、データシートの行どおりに組み直す。部品を 1 つずつ書き換えると取り消しが
  /// 行の数だけ刻まれるので、組み直した HTML で丸ごと置き換える（取り消し 1 回で戻る）。
  const writeChartData = (rows: ChartRow[], base: ChartData) => {
    const selected = editor.getSelected();
    const chart = selected ? chartOfSelection(selected) : null;
    if (!chart) return;
    const tpl = document.createElement("template");
    tpl.innerHTML = chart.toHTML();
    const root = tpl.content.firstElementChild;
    // 表を開いてから他の人がこのグラフを直していたら、古い表で上書きしない。
    if (!root || !sameChart(readChart(root), base) || !writeChart(root, rows)) return;
    const [next] = chart.replaceWith(sanitizeForCanvas(root.outerHTML));
    protectStructure();
    if (next) editor.select(next);
    scheduleChange();
  };

  /// 要素の位置（本文の根からの子の番号の並び）と種類。リモート反映の後に選択を引き継ぐのに使う。
  const pathOf = (cmp: Component): { path: number[]; tag: string } | null => {
    const path: number[] = [];
    const wrapper = editor.getWrapper();
    let at: Component | undefined = cmp;
    while (at && at !== wrapper) {
      path.unshift(at.index());
      at = at.parent();
    }
    return at === wrapper ? { path, tag: tagOf(cmp) } : null;
  };
  const atPath = (keep: { path: number[]; tag: string }): Component | undefined => {
    let at: Component | undefined = editor.getWrapper();
    for (const i of keep.path) at = at?.components().at(i);
    return at && tagOf(at) === keep.tag ? at : undefined;
  };

  /// テキストの種類（h1/h2/h3/p）を切り替える。中身・class・style は引き継ぐ。
  const retag = (to: "h1" | "h2" | "h3" | "p") => {
    const cmp = editor.getSelected();
    if (!cmp || !RETAGGABLE.has(tagOf(cmp)) || tagOf(cmp) === to) return;
    const el = cmp.getEl() as HTMLElement | undefined;
    if (!el) return;
    const attrs = cmp.getAttributes();
    const cls = typeof attrs.class === "string" && attrs.class ? ` class="${attrs.class}"` : "";
    const styleText = el.getAttribute("style");
    const style = styleText ? ` style="${styleText.replace(/"/g, "&quot;")}"` : "";
    const [next] = cmp.replaceWith(sanitizeForCanvas(`<${to}${cls}${style}>${cmp.getInnerHTML()}</${to}>`));
    if (next) editor.select(next);
  };

  const runCommand = (name: string) => {
    const um = editor.UndoManager;
    const selected = editor.getSelected();
    switch (name) {
      case "undo":
        if (!rteEditing()) um.undo();
        // 戻した結果でレイアウトが変わることがある（レイアウト変更の取り消し）ので、枠の出し方を合わせ直す。
        applyChrome();
        break;
      case "redo":
        if (!rteEditing()) um.redo();
        applyChrome();
        break;
      case "delete":
        if (selected && selected.get("removable") !== false) {
          selected.remove();
          editor.select(undefined);
        }
        break;
      case "duplicate":
        if (selected && selected.get("copyable") !== false && selected.parent()) {
          const parent = selected.parent()!;
          // 写真のレイアウトの写真は、複製を文の段の末尾に入れる（写真の隣に並べると文の段が潰れる）。
          // 空の枠は複製しない（中身の無い枠が文の段に入るだけになる）。
          const column = isPhotoLayout(parent) && selected !== photoColumnOf(parent) ? photoColumnOf(parent) : undefined;
          if (column && isImageSlot(selected)) break;
          // 単一のモデルを渡すと add は配列ではなくそのモデルを返す（GrapesJS 0.23）。
          const added: Component | Component[] = column
            ? column.components().add(selected.clone())
            : parent.components().add(selected.clone(), { at: selected.index() + 1 });
          const copy = Array.isArray(added) ? added[0] : added;
          if (copy) editor.select(copy);
        }
        break;
      case "move-up":
      case "move-down": {
        const parent = selected?.parent();
        if (!selected || !parent || selected.get("draggable") === false) break;
        const at = selected.index();
        const to = name === "move-up" ? at - 1 : at + 1;
        if (to < 0 || to >= parent.components().length) break;
        selected.move(parent, { at: name === "move-up" ? to : to + 1 });
        editor.select(selected);
        break;
      }
      case "select-parent": {
        const parent = selected?.parent();
        if (parent && parent.get("selectable") !== false) editor.select(parent);
        break;
      }
      case "deselect":
        void commitRte().then(() => editor.select(undefined));
        break;
      default:
    }
    pushState();
  };

  /// 書式の切替（太字・斜体・下線・取り消し線）。テキスト編集中は選択範囲へ、要素選択中は要素全体へ。
  const toggleFormat = (name: "bold" | "italic" | "underline" | "strike") => {
    const selected = editor.getSelected();
    if (!selected) return;
    if (rteEditing()) {
      const doc = editor.Canvas.getDocument();
      if (!doc) return;
      const cmd = name === "strike" ? "strikeThrough" : name;
      doc.execCommand("styleWithCSS", false, "true");
      doc.execCommand(cmd);
      pushState();
      return;
    }
    const st = readState().selection;
    if (!st) return;
    const style: Record<string, string> = {};
    if (name === "bold") style["font-weight"] = st.bold ? "400" : "700";
    if (name === "italic") style["font-style"] = st.italic ? "normal" : "italic";
    if (name === "underline" || name === "strike") {
      const want = name === "underline" ? !st.underline : !st.strike;
      const other = name === "underline" ? st.strike : st.underline;
      const parts = [
        ...(name === "underline" ? (want ? ["underline"] : []) : other ? ["underline"] : []),
        ...(name === "strike" ? (want ? ["line-through"] : []) : other ? ["line-through"] : []),
      ];
      style["text-decoration"] = parts.length ? parts.join(" ") : "none";
    }
    selected.addStyle(style);
    pushState();
  };

  /// 単一の CSS プロパティを選択要素へ設定する（null で解除）。テキスト編集中の色は選択範囲へ。
  const ALLOWED_STYLE = new Set(["font-size", "color", "text-align", "background-color"]);
  const applyStyle = (prop: string, value: string | null) => {
    const selected = editor.getSelected();
    if (!selected || !ALLOWED_STYLE.has(prop)) return;
    if (value !== null && !/^[#a-zA-Z0-9(),.%\s-]{1,40}$/.test(value)) return;
    if (prop === "color" && value && rteEditing()) {
      const doc = editor.Canvas.getDocument();
      const sel = doc?.getSelection();
      if (doc && sel && !sel.isCollapsed) {
        doc.execCommand("styleWithCSS", false, "true");
        doc.execCommand("foreColor", false, value);
        pushState();
        return;
      }
    }
    if (value === null) selected.removeStyle(prop);
    else selected.addStyle({ [prop]: value });
    pushState();
  };

  // メッセージは到着順に直列処理する（flush の await 中に次の load を混ぜない）。
  let queue: Promise<void> = Promise.resolve();
  void acceptPort((msg) => {
    queue = queue.then(() => handle(msg)).catch(() => undefined);
  }).then((p) => {
    port = p;
    send({ type: "ready" });
  });

  async function handle(msg: HostMessage) {
    switch (msg.type) {
      case "slide:load": {
        // 同一スライドの再ロード（リモート/AI の並行編集）中にローカル編集が進行中なら
        // 再ロードしない — タイプ中のキャンバス差し替え（編集消失）を防ぐ。
        // このスライドはローカルの確定時に上書きされる（同一スライドの並行編集は
        // last-writer-wins・PIT-41 の契約）。
        if (currentId === msg.id && (pending !== null || rteEditing())) {
          break;
        }
        const sameSlide = currentId === msg.id;
        const selectedBefore = sameSlide ? editor.getSelected() : undefined;
        const keepSelection = selectedBefore?.getId();
        const keepPath = selectedBefore ? pathOf(selectedBefore) : null;
        // 別スライドへの切替なら、直前のスライドの未確定編集を先に確定・送信する。
        if (currentId && currentId !== msg.id) await flushCurrent();
        if (currentId) {
          const chosen = currentChosen();
          if (chosen) chosenBySlide.set(currentId, chosen);
          else chosenBySlide.delete(currentId);
        }
        applyingRemote = true;
        try {
          if (pending !== null) {
            window.clearTimeout(pending);
            pending = null;
          }
          currentId = msg.id;
          editable = msg.editable;
          bgOverride = safeBackground(msg.bg ? { color: msg.bg } : null);
          applyCanvasCss();
          editor.setComponents(sanitizeForCanvas(latestHtml(msg.id, msg.html, msg.seen)));
          detectedNow = undefined;
          protectStructure();
          images.apply();
          // スライド切替・リモート反映で元に戻す履歴を跨がせない（別スライドの操作を戻さない）。
          clearHistory();
          chosenAtStart = chosenBySlide.get(msg.id) ?? null;
          // 選択を引き継ぐ。id を持たない要素（ほとんどの部品）は、同じ位置に同じ種類の要素が
          // あればそれを選び直す（共同編集の反映で、開いているグラフの表などが選択を見失わない）。
          const again =
            (keepSelection ? editor.getWrapper()?.find(`#${CSS.escape(keepSelection)}`)[0] : undefined) ??
            (keepPath ? atPath(keepPath) : undefined);
          if (again) editor.select(again);
          const body = editor.Canvas.getBody();
          if (body) body.setAttribute("contenteditable", "false");
          applyChrome();
          applyFit(currentHtml());
        } finally {
          // setComponents 由来の change イベントが同期で流れ終わってから解除する。
          window.setTimeout(() => {
            applyingRemote = false;
            pushState();
          }, 0);
        }
        break;
      }
      case "deck:theme": {
        theme = resolveTheme(msg.themeId);
        applyCanvasCss();
        pushState();
        break;
      }
      case "deck:chrome": {
        chrome = {
          page: Number.isInteger(msg.page) && msg.page > 0 ? msg.page : 1,
          footer: typeof msg.footer === "string" ? msg.footer : undefined,
          pageNumbers: msg.pageNumbers === true,
        };
        applyChrome();
        break;
      }
      case "slide:bg": {
        if (msg.id !== currentId) break;
        bgOverride = safeBackground(msg.bg ? { color: msg.bg } : null);
        applyCanvasCss();
        break;
      }
      case "deck:empty": {
        currentId = null;
        editor.setComponents("");
        applyChrome();
        clearHistory();
        pushState();
        break;
      }
      case "cmd":
        runCommand(msg.name);
        break;
      case "insert": {
        const block = INSERT_BLOCKS.find((b) => b.id === msg.block);
        if (block) {
          await commitRte();
          insertBlock(block.html);
        }
        break;
      }
      case "images":
        images.accept(msg.images);
        break;
      case "insert:image": {
        const html = imageBlockHtml(msg.node, msg.alt);
        if (html && editable && currentId) {
          await commitRte();
          // 空の画像の枠に入れる操作なら、始めたときの枠と置き換える（枠がもう無ければ選択の位置に入れる）。
          // 枠に入れる操作でなければ、枠を選んでいても枠は置き換えない。
          // 貼り付け・ドロップした画像は、そのとき覚えた位置の後ろに入れる（もう無ければ選択の位置）。
          // 続けて届く同じ貼り付け・ドロップの画像は、いま入れた画像の後ろへ（並べた順に入る）。
          const slot = msg.slot ? slotPins.take(msg.slot) : null;
          const anchor = msg.at ? anchors.take(msg.at) : null;
          let added: Component | undefined;
          if (slot) {
            const replaced = slot.replaceWith(sanitizeForCanvas(html));
            added = Array.isArray(replaced) ? replaced[0] : replaced;
            if (added) editor.select(added);
          } else added = insertBlock(html, anchor);
          if (msg.at && added) anchors.hold(added, msg.at);
        }
        break;
      }
      case "image:alt": {
        const selected = editor.getSelected();
        if (selected && editable && driveImageId(selected) && typeof msg.alt === "string") {
          selected.addAttributes({ alt: msg.alt.replace(/\p{Cc}/gu, " ").trim().slice(0, 200) });
          scheduleChange();
        }
        pushState();
        break;
      }
      case "image:pin":
        pins.pin(msg.token);
        break;
      case "slot:pin":
        slotPins.pin(msg.token);
        break;
      case "image:replace": {
        // 差し替えるのは、選ぶ操作を始めたときに選んでいた画像（アップロードの間に選択が移っても、
        // その画像を差し替える）。その画像がもう無ければ何もしない（ほかの画像や新しい画像にしない）。
        if (!imageBlockHtml(msg.node, "") || !editable || !currentId) break;
        const target = pins.take(msg.token);
        if (!target) break;
        // 別の画像の説明は合わなくなるので、代替テキストも外す（大きさ・位置の指定はそのまま）。
        target.addAttributes({ [DRIVE_IMAGE_ATTR]: String(msg.node).toLowerCase(), alt: "" });
        images.apply(target);
        scheduleChange();
        pushState();
        break;
      }
      case "relayout":
        try {
          await commitRte();
          // 元に戻すは、同じ呼び出しの間に積まれた変更を 1 手順にまとめる（番号は setTimeout(…, 1) で進む・
          // table.ts の separateUndo）。続けて届いた前後の操作と別々に戻せるよう、組み直しの前と後で、番号が
          // 進むのを待つ。
          const nextUndoStep = () => new Promise((r) => window.setTimeout(r, 1));
          await nextUndoStep();
          relayoutSlide(msg.layout);
          await nextUndoStep();
        } finally {
          if (Number.isSafeInteger(msg.req)) relayoutReq = msg.req;
        }
        // 枠（ページ番号・フッター）の出し方はレイアウトで変わる（表紙・章扉では出さない）。
        applyChrome();
        scheduleChange();
        pushState();
        break;
      case "format":
        toggleFormat(msg.name);
        break;
      case "style":
        applyStyle(msg.prop, msg.value);
        break;
      case "text-kind":
        await commitRte();
        retag(msg.tag);
        break;
      case "figure": {
        const selected = editor.getSelected();
        if (selected && editable) {
          stepFigure(selected, msg);
          // クラスの差し替えは component:update を出さないので、確定は明示する。
          scheduleChange();
        }
        pushState();
        break;
      }
      case "figure:milestone": {
        const selected = editor.getSelected();
        if (selected && editable && setMilestone(selected, msg.state)) scheduleChange();
        pushState();
        break;
      }
      case "figure:fit": {
        const selected = editor.getSelected();
        if (selected && editable) {
          await commitRte();
          if (fitFigure(selected)) scheduleChange();
        }
        pushState();
        break;
      }
      case "figure:data": {
        const rows = parseChartRows(msg.rows);
        const base = parseChartData(msg.base);
        if (rows?.length && base && editable) {
          await commitRte();
          writeChartData(rows, base);
        }
        pushState();
        break;
      }
      case "table": {
        if (editable) {
          await commitRte();
          const target = runTableOp(editor.getSelected(), msg.op);
          if (target) editor.select(target);
        }
        pushState();
        break;
      }
      case "flush":
        // 親は flush と応えを順に突き合わせるので、失敗しても必ず応える。
        try {
          await flushCurrent(msg.keepSelection === true);
        } finally {
          send({ type: "flushed" });
        }
        break;
      case "export:run": {
        // pptx エクスポート（Task 11.4）。計測・変換は砂箱内で完結し、bytes だけ親へ返す。
        try {
          const { exportPptx } = await import("./export");
          const { blob, report } = await exportPptx(
            msg.slides,
            msg.title,
            resolveTheme(msg.themeId),
            sanitizeForCanvas,
            {
              footer: typeof msg.chrome?.footer === "string" ? msg.chrome.footer : undefined,
              pageNumbers: msg.chrome?.pageNumbers === true,
            },
          );
          send({ type: "export:done", blob, report });
        } catch (e) {
          send({
            type: "export:error",
            message: e instanceof Error ? e.message : "エクスポートに失敗しました",
          });
        }
        break;
      }
      case "print:run": {
        // PDF の書き出し。生 HTML の描画はこの砂箱（apps オリジン）で行い、アプリオリジンでは描かない。
        try {
          const { printDeck } = await import("./print");
          await printDeck(msg.slides, msg.title, resolveTheme(msg.themeId), sanitizeForCanvas, {
            footer: typeof msg.chrome?.footer === "string" ? msg.chrome.footer : undefined,
            pageNumbers: msg.chrome?.pageNumbers === true,
          }, () => send({ type: "print:open" }));
          send({ type: "print:done" });
        } catch (e) {
          send({ type: "print:error", message: e instanceof Error ? e.message : "印刷を開けませんでした" });
        }
        break;
      }
      default:
    }
  }
}

boot();
