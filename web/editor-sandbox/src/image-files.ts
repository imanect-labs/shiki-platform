/// キャンバスへの画像ファイルの貼り付け・ドロップ（砂箱側・#1624）。
///
/// 砂箱は API に届かないので、ファイルはそのまま親へ渡す（親が中身の先頭のバイトで形式を確かめ、
/// ドライブへ上げてから参照で入れる。画像でなければ親が知らせる）。ここではファイルを読まず、
/// キャンバスに中身を入れることもしない。文字の貼り付け・ドロップ（paste.ts）より先に登録し、
/// ファイルを含むときはこちらで引き受ける。

/// 1 回の貼り付け・ドロップで受け取るファイルの数（親も同じ数で抑える）。
const MAX_FILES = 5;

/// キャンバスの中から始めたドラッグに付ける印。画像の要素をつまむとブラウザはファイルとしても運ぶので、
/// 余白や親の画面へ落とされたときに、外から来たファイルと見分ける（印は親にも見える）。
export const CANVAS_DRAG_TYPE = "application/x-shiki-canvas-drag";

type Deps = {
  editable: () => boolean;
  /// 受け取ったファイル。`at` はドロップした位置の要素（貼り付けは null＝選択の位置）。
  files: (files: File[], at: Element | null) => void;
  /// 外からファイルを運んでいる（受け口を見せる）・落とした（隠す）。運び続けている間は繰り返し呼ぶ。
  dragging: (on: boolean) => void;
};

/// 外から運ばれてきたファイルか（キャンバスの中から始めたドラッグは除く）。
const carriesFiles = (dt: DataTransfer | null): dt is DataTransfer => {
  const types = Array.from(dt?.types ?? []);
  return types.includes("Files") && !types.includes(CANVAS_DRAG_TYPE);
};

/// 文字を書いている要素の中か。
const inEditing = (target: EventTarget | null) => {
  const node = target as Node | null;
  const el = node?.nodeType === Node.ELEMENT_NODE ? (node as Element) : (node?.parentElement ?? null);
  return Boolean(el?.closest('[contenteditable="true"]'));
};

export function watchImageFiles(doc: Document, deps: Deps) {
  doc.addEventListener(
    "paste",
    (e) => {
      const data = e.clipboardData;
      if (!data || data.files.length === 0) return;
      // Office などは文字と一緒にその絵（PNG）も載せる。文字を書いている所への貼り付けは文字を優先する
      // （paste.ts へ渡す）。ブラウザの「画像をコピー」は文字を持たないので、画像として入る。
      if (inEditing(e.target) && data.getData("text/plain").trim() !== "") return;
      e.preventDefault();
      e.stopImmediatePropagation();
      if (deps.editable()) deps.files(Array.from(data.files).slice(0, MAX_FILES), null);
    },
    true,
  );
  doc.addEventListener(
    "dragstart",
    (e) => {
      e.dataTransfer?.setData(CANVAS_DRAG_TYPE, "1");
    },
    true,
  );
  doc.addEventListener(
    "dragover",
    (e) => {
      if (!carriesFiles(e.dataTransfer)) return;
      // 止めないとブラウザがファイルを開く（砂箱の画面がファイルに置き換わる）。
      e.preventDefault();
      e.dataTransfer.dropEffect = deps.editable() ? "copy" : "none";
      if (deps.editable()) deps.dragging(true);
    },
    true,
  );
  doc.addEventListener(
    "drop",
    (e) => {
      if (!carriesFiles(e.dataTransfer)) return;
      e.preventDefault();
      e.stopImmediatePropagation();
      deps.dragging(false);
      const files = Array.from(e.dataTransfer.files).slice(0, MAX_FILES);
      if (files.length === 0 || !deps.editable()) return;
      deps.files(files, doc.elementFromPoint(e.clientX, e.clientY));
    },
    true,
  );
}
