/// 砂箱エディタ ⇄ 親（アプリオリジン）の MessagePort ブリッジ（砂箱側・Task 11.2）。
///
/// 信頼境界: 砂箱はアプリ本体と別オリジンで動き、親の DOM/cookie/API に到達できない。
/// 通信は初回 handshake で親から移譲された MessagePort のみ。**親から見て砂箱発の
/// メッセージは敵対的入力**（PIT-23 と同型）— 検証は親側（editor-bridge.ts）が行う。
/// 型は親側（web/src/components/slides/editor-bridge.ts）と対で保つ。

import type { ChartData, ChartRow } from "../../src/lib/slides/chart-data";
import type { ExportReport, ExportSlide } from "./export";

/// タイムラインの節目の印（親側 editor-bridge.ts と対）。
export type MilestoneState = "done" | "now" | "plan";

/// 図の部品（棒グラフ・工程表）の選択状態。値はクラス（h-/w-/from-/span-）が持つ。
export interface FigureState {
  /// 棒の長さ（chart-bar・line-dot の h- / hbar-fill の w-・5〜100）。棒を選んでいなければ null。
  bar: number | null;
  /// 工程表の帯の開始列・列数（from- / span-・1〜12）。帯を選んでいなければ null。
  from: number | null;
  span: number | null;
  /// 帯の開始列・終わりの列の上にある目盛りの文字（`4〜6月` など）。目盛りの行が無い・その列に
  /// 目盛りが無ければ null。
  fromLabel: string | null;
  endLabel: string | null;
  /// グラフ（chart / line-chart / hbars）の中を選んでいるか。
  fit: boolean;
  /// そのグラフの値がすべて読めて単位が揃い、棒を数値の比に合わせられるか。
  fittable: boolean;
  /// 選択中のグラフの行（項目・値・強調）。グラフの外・工程表なら null。
  data: ChartData | null;
  /// タイムラインの節目を選んでいるときの印（done = 済んだ節目の dim・now = 印なし・plan = 予定）。
  /// 節目の外なら null。
  milestone: MilestoneState | null;
}

/// 選択中のセルで行える表の操作（表の外なら選択状態の table は null）。
export interface TableState {
  rowAbove: boolean;
  rowBelow: boolean;
  colInsert: boolean;
  rowDelete: boolean;
  colDelete: boolean;
}

/// 選択要素の書式（親ツールバーの表示に使う）。
export interface SelectionState {
  tag: string;
  label: string;
  isText: boolean;
  retaggable: boolean;
  isLayout: boolean;
  editingText: boolean;
  fontSize: number;
  color: string;
  backgroundColor: string;
  textAlign: string;
  bold: boolean;
  italic: boolean;
  underline: boolean;
  strike: boolean;
  figure: FigureState | null;
  table: TableState | null;
  /// ドライブの画像を選んでいるときの代替テキスト。
  image: { alt: string; node: string } | null;
  /// 空の画像の枠を選んでいる。
  slot: boolean;
}

export interface EditorState {
  canUndo: boolean;
  canRedo: boolean;
  /// 元に戻すの履歴の位置。`epoch` はスライドを開き直して履歴を空にするたびに増え、`pointer` は
  /// その中で積んだ位置（親がデッキの操作の履歴と並べて、どちらを先に戻すかを決める）。
  history: { epoch: number; pointer: number };
  /// 一覧で選んだレイアウト。`layout` は取り消し履歴のいまの位置で効いている選択（無い・編集で形が変わったら
  /// null で、親は HTML から推定する）。`req` は処理を終えた最後の `relayout` の番号、`slide` は対象のスライド。
  relayout: { slide: string | null; layout: string | null; req: number };
  editable: boolean;
  /// 表示中のスライドの中身が 1280×720 の外へはみ出しているか（はみ出した分は切れて見えない）。
  overflow: boolean;
  selection: SelectionState | null;
}

/// 親 → 砂箱。
export type HostMessage =
  /// `seen` は、親がこの本文を読んだ時点で受け取り終えていた slide:changed の番号。
  | { type: "slide:load"; seen: number; id: string; html: string; editable: boolean; bg: string | null }
  | { type: "slide:bg"; id: string; bg: string | null }
  | { type: "deck:theme"; themeId: string }
  | { type: "deck:chrome"; page: number; footer: string | null; pageNumbers: boolean }
  | { type: "deck:empty" }
  | {
      type: "cmd";
      name: "undo" | "redo" | "delete" | "duplicate" | "move-up" | "move-down" | "select-parent" | "deselect";
    }
  | { type: "insert"; block: string }
  /// ドライブの画像を入れる（node はファイルの id。src は持たせない）。`at` は image:file で渡した
  /// 入れる位置の合札（無ければ選択の位置）。`slot` は空の画像の枠の合札（あればその枠に入れる）。
  | { type: "insert:image"; node: string; alt: string; at?: string; slot?: string }
  | { type: "slot:pin"; token: string }
  | { type: "image:alt"; alt: string }
  /// いま選んでいる画像を、差し替えの対象として token で覚える。
  | { type: "image:pin"; token: string }
  | { type: "image:replace"; node: string; token: string }
  /// 表示中のスライドの画像（ドライブ参照）の表示用 data URL（親が閲覧者本人の権限で読んだもの・
  /// 読み込み中・読めない画像は代わりの印）。キャンバスに見せるだけで、保存する HTML には入れない。
  | { type: "images"; images: Record<string, string> }
  /// 表示中のスライドを、中身を保ったまま別のレイアウトに組み直す。
  /// `req` は親が選ぶたびに増やす番号（state の `relayout.req` で返す）。
  | { type: "relayout"; layout: string; req: number }
  | { type: "format"; name: "bold" | "italic" | "underline" | "strike" }
  | { type: "style"; prop: string; value: string | null }
  | { type: "text-kind"; tag: "h1" | "h2" | "h3" | "p" }
  /// 図の値の増減（棒は 5% 単位の段数、帯は列数）。連打でも古い値を基準に上書きしないよう増減で送る。
  | { type: "figure"; bar?: number; from?: number; span?: number }
  | { type: "figure:fit" }
  /// 選択中のタイムラインの節目の印を付け替える。
  | { type: "figure:milestone"; state: MilestoneState }
  /// 選択中のグラフを、データシートで編集した行どおりに組み直す（1 回の取り消し単位）。
  /// base は表を開いた時点の読み出し。グラフが他で変わっていれば組み直さない（上書きしない）。
  | { type: "figure:data"; rows: ChartRow[]; base: ChartData }
  /// 表の行・列の追加と削除（選択中のセルの位置で）。
  | { type: "table"; op: "row-above" | "row-below" | "col-left" | "col-right" | "row-delete" | "col-delete" }
  /// keepSelection: 選択とテキスト編集の位置を残したまま、保存待ちの本文だけを送る（元に戻す前）。
  | { type: "flush"; keepSelection?: boolean }
  | {
      type: "export:run";
      slides: ExportSlide[];
      title: string;
      themeId: string;
      chrome: { footer: string | null; pageNumbers: boolean };
    }
  /// PDF の書き出し（印刷ダイアログを開く）。
  | {
      type: "print:run";
      slides: ExportSlide[];
      title: string;
      themeId: string;
      chrome: { footer: string | null; pageNumbers: boolean };
    };

/// 砂箱 → 親。
export type SandboxMessage =
  | { type: "ready" }
  /// `seq` は送るたびに増える番号（親が slide:load の `seen` で返す）。
  | { type: "slide:changed"; id: string; html: string; seq: number }
  /// flush を終えた（変更が無く slide:changed を送らなかったときも返す。親の待機を解く）。
  | { type: "flushed" }
  | { type: "selection"; id: string; html: string }
  | { type: "selection:clear" }
  /// キャンバスを押した・Escape を押した（iframe の中の操作は親に届かないので、親のポップオーバーを
  /// 閉じるのに使う）。
  | { type: "canvas:dismiss" }
  /// キャンバスで PageUp / PageDown を押した（前・次のスライドへ。iframe の中のキーは親に届かない）。
  | { type: "canvas:page"; delta: -1 | 1 }
  /// キャンバスで ⌘Z / ⇧⌘Z（⌃Y）を押した（親がデッキの操作と合わせて、どちらを戻すか決める）。
  | { type: "history"; op: "undo" | "redo" }
  | { type: "state"; state: EditorState }
  | { type: "export:done"; blob: Blob; report: ExportReport }
  /// キャンバスへ貼り付け・ドロップしたファイル（親が画像か確かめ、ドライブへ上げて入れる）。
  /// `at` は入れる位置（ドロップした先・貼り付けたときの選択）を覚えた合札。`slot` は、空の画像の枠へ
  /// 落とした・貼り付けたときのその枠の合札。
  | { type: "image:file"; file: File; name: string; at?: string; slot?: string }
  /// 空の画像の枠をダブルクリックした（親が画像を選ぶ入口を開く）。
  | { type: "image:pick"; slot: string }
  | { type: "export:error"; message: string }
  /// 印刷ダイアログを開いた（以後は利用者の操作待ち）・閉じた・開けなかった。
  | { type: "print:open" }
  | { type: "print:done" }
  | { type: "print:error"; message: string };

/// handshake: 親が `{type:"shiki:editor-port"}` と共に port を postMessage してくる。
export function acceptPort(onMessage: (msg: HostMessage) => void): Promise<MessagePort> {
  return new Promise((resolve) => {
    window.addEventListener("message", function once(ev: MessageEvent) {
      const data = ev.data as { type?: string } | null;
      // 親（この iframe を置いたアプリ）からの port だけを受ける。
      if (ev.source !== window.parent || data?.type !== "shiki:editor-port" || !ev.ports[0]) return;
      window.removeEventListener("message", once);
      const port = ev.ports[0];
      port.onmessage = (e: MessageEvent) => onMessage(e.data as HostMessage);
      resolve(port);
    });
  });
}
