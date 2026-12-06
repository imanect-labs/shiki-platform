/// キャンバスへの画像ファイルの貼り付け・ドロップ（砂箱側・#1624）。
///
/// 砂箱は API に届かないので、ファイルはそのまま親へ渡す（親が中身の先頭のバイトで形式を確かめ、
/// ドライブへ上げてから参照で入れる）。ここではファイルを読まず、キャンバスに中身を入れることもしない。
/// 文字の貼り付け・ドロップ（paste.ts）より先に登録し、画像ファイルを含むときはこちらで引き受ける。

/// 1 回の貼り付け・ドロップで受け取る画像の数。
const MAX_FILES = 5;

type Deps = {
  editable: () => boolean;
  /// 受け取った画像ファイル。`at` はドロップした位置の要素（貼り付けは null＝選択の位置）。
  images: (files: File[], at: Element | null) => void;
};

/// 貼り付け・ドロップに含まれる画像ファイル（宣言された種類で拾うだけ。形式は親が中身で確かめる）。
function imageFiles(dt: DataTransfer): File[] {
  return Array.from(dt.files)
    .filter((f) => f.type.startsWith("image/"))
    .slice(0, MAX_FILES);
}

const carriesFiles = (dt: DataTransfer | null): dt is DataTransfer =>
  dt !== null && Array.from(dt.types).includes("Files");

export function watchImageFiles(doc: Document, deps: Deps) {
  doc.addEventListener(
    "paste",
    (e) => {
      if (!e.clipboardData) return;
      const files = imageFiles(e.clipboardData);
      if (files.length === 0) return;
      e.preventDefault();
      e.stopImmediatePropagation();
      if (deps.editable()) deps.images(files, null);
    },
    true,
  );
  // キャンバスの中から始めたドラッグ（画像の要素をつまむとブラウザはファイルとして運ぶ）は受けない。
  let inside = false;
  doc.addEventListener("dragstart", () => (inside = true), true);
  doc.addEventListener("dragend", () => (inside = false), true);
  doc.addEventListener(
    "dragover",
    (e) => {
      if (inside || !carriesFiles(e.dataTransfer)) return;
      // 止めないとブラウザがファイルを開く（砂箱の画面がファイルに置き換わる）。
      e.preventDefault();
      e.dataTransfer.dropEffect = deps.editable() ? "copy" : "none";
    },
    true,
  );
  doc.addEventListener(
    "drop",
    (e) => {
      if (inside || !carriesFiles(e.dataTransfer)) return;
      e.preventDefault();
      e.stopImmediatePropagation();
      const files = imageFiles(e.dataTransfer);
      if (files.length === 0 || !deps.editable()) return;
      deps.images(files, doc.elementFromPoint(e.clientX, e.clientY));
    },
    true,
  );
}
