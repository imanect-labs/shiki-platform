"use client";

/// 砂箱エディタ ⇄ 親のブリッジ（親側・Task 11.2・PIT-23 と同型の信頼境界）。
///
/// **砂箱発のメッセージは敵対的入力として扱う**: 別オリジンの iframe から届く
/// データは型・サイズを検証してからのみ使う（fail-closed・未知メッセージは黙って破棄）。
/// 通信は MessageChannel（handshake で port を iframe へ移譲・第三者へ渡らない）。

import { b1Origin } from "@/lib/miniapp-b1-api";
import { type ChartData, type ChartRow, parseChartData } from "@/lib/slides/chart-data";
import { isDriveImageId } from "@/lib/slides/drive-images";
import type { SlideData } from "@/lib/slides-api";

/// pptx 変換レポート（砂箱の export.ts と対・PIT-42 の可視化）。
export interface ExportReport {
  slides: number;
  texts: number;
  tables: number;
  images: number;
  shapes: number;
  rasterized: number;
}

/// タイムラインの節目の印（砂箱 editor-sandbox/src/bridge.ts と対）。
export type MilestoneState = "done" | "now" | "plan";
const MILESTONE_STATES: readonly MilestoneState[] = ["done", "now", "plan"];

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

/// 選択中のセルで行える表の操作（砂箱 editor-sandbox/src/bridge.ts と対）。
export interface TableState {
  rowAbove: boolean;
  rowBelow: boolean;
  colInsert: boolean;
  rowDelete: boolean;
  colDelete: boolean;
}

export type TableOp = "row-above" | "row-below" | "col-left" | "col-right" | "row-delete" | "col-delete";

/// 選択要素の書式（砂箱 editor-sandbox/src/bridge.ts と対）。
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
  /// 空の画像の枠（写真のレイアウト）を選んでいる（画像を入れると枠の位置に入る）。
  slot: boolean;
}

export interface EditorState {
  canUndo: boolean;
  canRedo: boolean;
  /// 元に戻すの履歴の位置（`epoch` は履歴を空にするたびに増え、`pointer` はその中の位置）。
  history: { epoch: number; pointer: number };
  /// 一覧で選んだレイアウト。`layout` は取り消し履歴のいまの位置で効いている選択（無い・編集で形が変わったら
  /// null で、親は HTML から推定する）。`req` は処理を終えた最後の `relayout` の番号、`slide` は対象のスライド。
  /// 通知しない版の砂箱（親と別に配るので、版がずれることがある）では無い。
  relayout?: { slide: string | null; layout: string | null; req: number };
  editable: boolean;
  /// 表示中のスライドの中身が 1280×720 の外へはみ出しているか（はみ出した分は切れて見えない）。
  overflow: boolean;
  selection: SelectionState | null;
}

export type EditorCommand =
  | "undo"
  | "redo"
  | "delete"
  | "duplicate"
  | "move-up"
  | "move-down"
  | "select-parent"
  | "deselect";

export type FormatName = "bold" | "italic" | "underline" | "strike";
export type TextKind = "h1" | "h2" | "h3" | "p";

/// 親 → 砂箱。
export type HostMessage =
  /// `seen` は、この本文を読んだ時点で受け取り終えていた slide:changed の番号（砂箱が、行き違いになった
  /// 自分の保存より古い本文かを見分ける）。
  | { type: "slide:load"; seen: number; id: string; html: string; editable: boolean; bg: string | null }
  | { type: "slide:bg"; id: string; bg: string | null }
  | { type: "deck:theme"; themeId: string }
  | { type: "deck:chrome"; page: number; footer: string | null; pageNumbers: boolean }
  | { type: "deck:empty" }
  | { type: "cmd"; name: EditorCommand }
  | { type: "insert"; block: string }
  /// ドライブの画像を入れる（node はファイルの id。src は持たせない）。`at` は砂箱が入れる位置
  /// （ドロップした先など）を覚えた合札（image:file で届いたもの）。無ければ選択の位置。
  /// `slot` は空の画像の枠の合札（`slot:pin`・枠のダブルクリック・ドロップで覚えさせたもの）。あればその枠に入れる。
  | { type: "insert:image"; node: string; alt: string; at?: string; slot?: string }
  /// いま選んでいる空の画像の枠を `token` で覚えさせる（選ぶ間に選択が移っても、その枠に入れる）。
  | { type: "slot:pin"; token: string }
  | { type: "image:alt"; alt: string }
  /// いま選んでいる画像を、差し替えの対象として token で覚えさせる（差し替えを選び始めるとき）。
  | { type: "image:pin"; token: string }
  | { type: "image:replace"; node: string; token: string }
  /// 表示中のスライドの画像（ドライブ参照）の表示用 data URL（親が閲覧者本人の権限で読んだもの・
  /// 読み込み中・読めない画像は代わりの印）。キャンバスに見せるだけで、保存する HTML には入れない。
  | { type: "images"; images: Record<string, string> }
  /// 表示中のスライドを、中身を保ったまま別のレイアウトに組み直す。
  /// `req` は選ぶたびに増やす番号（state の `relayout.req` で返る）。
  | { type: "relayout"; layout: string; req: number }
  | { type: "format"; name: FormatName }
  | { type: "style"; prop: "font-size" | "color" | "text-align" | "background-color"; value: string | null }
  | { type: "text-kind"; tag: TextKind }
  /// 図の値の増減（棒は 5% 単位の段数、帯は列数）。連打でも古い値を基準に上書きしないよう増減で送る。
  | { type: "figure"; bar?: number; from?: number; span?: number }
  | { type: "figure:fit" }
  | { type: "figure:milestone"; state: MilestoneState }
  | { type: "figure:data"; rows: ChartRow[]; base: ChartData }
  | { type: "table"; op: TableOp }
  /// keepSelection: 選択を残したまま、保存待ちの本文だけを送る（元に戻す前。古い砂箱は無視して選択を外す）。
  | { type: "flush"; keepSelection?: boolean }
  | {
      type: "export:run";
      slides: SlideData[];
      title: string;
      themeId: string;
      chrome: { footer: string | null; pageNumbers: boolean };
    }
  /// PDF の書き出し（砂箱が印刷ダイアログを開く）。
  | {
      type: "print:run";
      slides: SlideData[];
      title: string;
      themeId: string;
      chrome: { footer: string | null; pageNumbers: boolean };
    };

/// 砂箱 → 親（検証済み）。
export type SandboxMessage =
  | { type: "ready" }
  /// `seq` は砂箱が送るたびに増やす番号（番号を付けない版の砂箱では 0）。
  | { type: "slide:changed"; id: string; html: string; seq: number }
  | { type: "flushed" }
  | { type: "selection"; id: string; html: string }
  | { type: "selection:clear" }
  | { type: "canvas:dismiss" }
  | { type: "canvas:page"; delta: -1 | 1 }
  /// キャンバスで ⌘Z / ⇧⌘Z（⌃Y）を押した。
  | { type: "history"; op: "undo" | "redo" }
  | { type: "state"; state: EditorState }
  | { type: "export:done"; blob: Blob; report: ExportReport }
  /// キャンバスへ貼り付け・ドロップしたファイル。中身も大きさも検証していない（受け手が確かめる）。
  /// `at` は入れる位置を砂箱が覚えた合札、`slot` は空の画像の枠の合札（どちらも insert:image でそのまま返す）。
  | { type: "image:file"; file: Blob; name: string; at?: string; slot?: string }
  /// 空の画像の枠をダブルクリックした（画像を選ぶ入口を開く。`slot` はその枠の合札）。
  | { type: "image:pick"; slot: string }
  | { type: "export:error"; message: string }
  | { type: "print:open" }
  | { type: "print:done" }
  | { type: "print:error"; message: string };

/// キャンバスの中から始めたドラッグに砂箱が付ける印（editor-sandbox/src/image-files.ts と同じ値）。
/// 画像の要素をつまんだドラッグはファイルとしても運ばれるので、外から来たファイルと見分ける。
export const CANVAS_DRAG_TYPE = "application/x-shiki-canvas-drag";

const shortString = (v: unknown, max = 64): v is string => typeof v === "string" && v.length <= max;

/// 砂箱が報告する計算済みの色（getComputedStyle の rgb()/rgba()・hex）。アプリのページの
/// style へ渡すので、url() などの資源参照を含み得る値は受け付けない（砂箱発は敵対的入力・PIT-23）。
const CSS_COLOR = /^(#[0-9a-f]{3,8}|rgba?\([0-9.,%\s/]+\)|transparent)$/i;
const TEXT_ALIGNS = new Set(["left", "right", "center", "justify", "start", "end"]);
const safeColor = (v: string) => (CSS_COLOR.test(v) ? v : "transparent");

/// 範囲内の整数か（図のクラス値の検証）。
const intIn = (v: unknown, min: number, max: number): v is number =>
  typeof v === "number" && Number.isInteger(v) && v >= min && v <= max;

/// 目盛りの文字の上限（砂箱が切り詰めて送る長さ）。
const FIGURE_LABEL_MAX = 24;

/// 図の選択状態を検証する。形や値域が崩れていれば「図ではない」（null）として扱い、
/// 書式状態の残り（取り消し・太字など）は捨てない。
function parseFigure(value: unknown): FigureState | null {
  if (typeof value !== "object" || value === null) return null;
  const f = value as Record<string, unknown>;
  const opt = (v: unknown, min: number, max: number) => (v === null ? null : intIn(v, min, max) ? v : undefined);
  const bar = opt(f.bar, 5, 100);
  const from = opt(f.from, 1, 12);
  const span = opt(f.span, 1, 12);
  if (bar === undefined || from === undefined || span === undefined) return null;
  if (typeof f.fit !== "boolean" || typeof f.fittable !== "boolean") return null;
  const label = (v: unknown) => (v === null ? null : typeof v === "string" && v.length <= FIGURE_LABEL_MAX ? v : undefined);
  const fromLabel = label(f.fromLabel);
  const endLabel = label(f.endLabel);
  if (fromLabel === undefined || endLabel === undefined) return null;
  // 節目の印は、無い・null なら節目の外。列挙の外の値は形の崩れとして図ごと捨てる。
  const milestone = f.milestone === undefined || f.milestone === null ? null : MILESTONE_STATES.find((m) => m === f.milestone);
  if (milestone === undefined) return null;
  return {
    bar,
    from,
    span,
    fromLabel,
    endLabel,
    fit: f.fit,
    fittable: f.fittable,
    data: parseChartData(f.data),
    milestone,
  };
}

/// 表の操作の可否を検証する。形が崩れていれば「表の外」（null）として扱う。
function parseTable(value: unknown): TableState | null {
  if (typeof value !== "object" || value === null) return null;
  const t = value as Record<string, unknown>;
  const keys = ["rowAbove", "rowBelow", "colInsert", "rowDelete", "colDelete"] as const;
  if (!keys.every((k) => typeof t[k] === "boolean")) return null;
  return {
    rowAbove: t.rowAbove as boolean,
    rowBelow: t.rowBelow as boolean,
    colInsert: t.colInsert as boolean,
    rowDelete: t.rowDelete as boolean,
    colDelete: t.colDelete as boolean,
  };
}

/// 書式状態を検証する（型・長さが合わなければ破棄＝null。色・揃えは許した書式だけを通す）。
/// 代替テキストの長さの上限（読み上げに足りる長さ。挿入・編集の両方で揃える）。
export const IMAGE_ALT_MAX = 200;

function parseImage(value: unknown): { alt: string; node: string } | null {
  if (typeof value !== "object" || value === null) return null;
  const { alt, node } = value as Record<string, unknown>;
  if (typeof alt !== "string" || !isDriveImageId(node)) return null;
  return { alt: alt.slice(0, IMAGE_ALT_MAX), node: node.toLowerCase() };
}

/// 選んだレイアウトの通知（形が違えば無いものとして扱い、親は HTML から推定する）。
function parseRelayout(value: unknown): EditorState["relayout"] {
  if (typeof value !== "object" || value === null) return undefined;
  const { slide, layout, req } = value as Record<string, unknown>;
  const text = (v: unknown, max: number): v is string | null => v === null || (typeof v === "string" && v.length <= max);
  if (!text(slide, 128) || !text(layout, 64) || !Number.isSafeInteger(req)) return undefined;
  return { slide, layout, req: req as number };
}

/// 履歴の位置。壊れていれば「履歴を作り直したばかり」として扱う（エディタの操作を先に戻す側に倒れる）。
function parseHistory(value: unknown): { epoch: number; pointer: number } {
  const v = (typeof value === "object" && value !== null ? value : {}) as Record<string, unknown>;
  const int = (n: unknown, min: number) => (Number.isSafeInteger(n) && (n as number) >= min ? (n as number) : null);
  const epoch = int(v.epoch, 0);
  const pointer = int(v.pointer, -1);
  return epoch === null || pointer === null ? { epoch: -1, pointer: -1 } : { epoch, pointer };
}

function parseState(value: unknown): EditorState | null {
  if (typeof value !== "object" || value === null) return null;
  const v = value as Record<string, unknown>;
  if (typeof v.canUndo !== "boolean" || typeof v.canRedo !== "boolean" || typeof v.editable !== "boolean") {
    return null;
  }
  let selection: SelectionState | null = null;
  if (v.selection !== null) {
    if (typeof v.selection !== "object") return null;
    const s = v.selection as Record<string, unknown>;
    const bools = ["isText", "retaggable", "isLayout", "editingText", "bold", "italic", "underline", "strike"] as const;
    const strings = ["tag", "label", "color", "backgroundColor", "textAlign"] as const;
    if (!bools.every((k) => typeof s[k] === "boolean")) return null;
    if (!strings.every((k) => shortString(s[k]))) return null;
    if (typeof s.fontSize !== "number" || !Number.isFinite(s.fontSize) || s.fontSize < 0 || s.fontSize > 1000) {
      return null;
    }
    selection = {
      tag: s.tag as string,
      label: s.label as string,
      isText: s.isText as boolean,
      retaggable: s.retaggable as boolean,
      isLayout: s.isLayout as boolean,
      editingText: s.editingText as boolean,
      fontSize: s.fontSize,
      // 書式外の色は捨てて透明扱いにする（oklch() 等の無害な値でもツールバー全体は止めない）。
      color: safeColor(s.color as string),
      backgroundColor: safeColor(s.backgroundColor as string),
      textAlign: TEXT_ALIGNS.has(s.textAlign as string) ? (s.textAlign as string) : "left",
      bold: s.bold as boolean,
      italic: s.italic as boolean,
      underline: s.underline as boolean,
      strike: s.strike as boolean,
      figure: parseFigure(s.figure),
      table: parseTable(s.table),
      image: parseImage(s.image),
      slot: s.slot === true,
    };
  }
  // はみ出しは警告の表示だけに使う。値が無い・壊れていれば「はみ出していない」として扱う。
  const overflow = v.overflow === true;
  const history = parseHistory(v.history);
  const relayout = parseRelayout(v.relayout);
  return { canUndo: v.canUndo, canRedo: v.canRedo, history, relayout, editable: v.editable, overflow, selection };
}

/// HTML ペイロードの上限（暴走・メモリ圧迫の遮断。1 スライドとして十分大きい）。
const MAX_HTML_BYTES = 1_000_000;
/// pptx バイナリの上限（100MB・暴走遮断）。
const MAX_PPTX_BYTES = 100_000_000;

/// レポートの数値フィールドを検証する（非数・負値・異常値は拒否）。
function parseReport(value: unknown): ExportReport | null {
  if (typeof value !== "object" || value === null) return null;
  const r = value as Record<string, unknown>;
  const fields = ["slides", "texts", "tables", "images", "shapes", "rasterized"] as const;
  const out: Partial<Record<(typeof fields)[number], number>> = {};
  for (const f of fields) {
    const v = r[f];
    if (typeof v !== "number" || !Number.isFinite(v) || v < 0 || v > 1_000_000) return null;
    out[f] = Math.floor(v);
  }
  return out as ExportReport;
}

/// 砂箱からの生データを検証する（通らないものは null＝破棄）。
/// ポップオーバーが閉じるとき、フォーカスがすでにキャンバス（エディタの iframe）へ移っていれば
/// 開いたボタンへ戻さない。戻すと、閉じた直後にキャンバスで打ち始めた文字がツールバーへ吸われる
/// （Radix はフォーカスを閉じるアニメーションの後で戻す）。キーボードで閉じたときは従来どおり戻る。
export function keepCanvasFocus(e: Event) {
  if (document.activeElement instanceof HTMLIFrameElement) e.preventDefault();
}

/// 部品を覚えさせた合札（砂箱の `crypto.randomUUID()`）。
const isPinToken = (v: unknown): v is string => typeof v === "string" && /^[0-9a-f-]{8,64}$/i.test(v);

/// 画像を入れる先として砂箱が覚えた合札（`at`: 入れる位置・`slot`: 空の画像の枠）。
export type ImagePlace = { at?: string; slot?: string };

export function parseSandboxMessage(data: unknown): SandboxMessage | null {
  if (typeof data !== "object" || data === null) return null;
  const record = data as Record<string, unknown>;
  switch (record.type) {
    case "ready":
      return { type: "ready" };
    case "slide:changed": {
      const { id, html } = record;
      if (
        typeof id === "string" &&
        id.length > 0 &&
        id.length <= 128 &&
        typeof html === "string" &&
        html.length <= MAX_HTML_BYTES
      ) {
        const seq = Number.isSafeInteger(record.seq) ? (record.seq as number) : 0;
        return { type: "slide:changed", id, html, seq };
      }
      return null;
    }
    case "selection": {
      const { id, html } = record;
      if (
        typeof id === "string" &&
        id.length > 0 &&
        id.length <= 128 &&
        typeof html === "string" &&
        html.length <= 32_000
      ) {
        return { type: "selection", id, html };
      }
      return null;
    }
    case "selection:clear":
      return { type: "selection:clear" };
    case "canvas:dismiss":
      return { type: "canvas:dismiss" };
    case "flushed":
      return { type: "flushed" };
    case "canvas:page":
      return record.delta === 1 || record.delta === -1 ? { type: "canvas:page", delta: record.delta } : null;
    case "history":
      return record.op === "undo" || record.op === "redo" ? { type: "history", op: record.op } : null;
    case "state": {
      const state = parseState(record.state);
      return state ? { type: "state", state } : null;
    }
    case "export:done": {
      const { blob } = record;
      const report = parseReport(record.report);
      if (blob instanceof Blob && blob.size > 0 && blob.size <= MAX_PPTX_BYTES && report) {
        return { type: "export:done", blob, report };
      }
      return null;
    }
    case "image:file": {
      const { file, name, at, slot } = record;
      // 大きさはここでは絞らない（受け手が中身を読む前に大きさを見て「大きすぎます」と知らせる）。
      if (!(file instanceof Blob) || !shortString(name, 200)) return null;
      if (at !== undefined && !isPinToken(at)) return null;
      if (slot !== undefined && !isPinToken(slot)) return null;
      return { type: "image:file", file, name, ...(at === undefined ? {} : { at }), ...(slot === undefined ? {} : { slot }) };
    }
    case "image:pick":
      return isPinToken(record.slot) ? { type: "image:pick", slot: record.slot } : null;
    case "export:error": {
      const { message } = record;
      if (typeof message === "string" && message.length <= 2000) {
        return { type: "export:error", message };
      }
      return null;
    }
    case "print:open":
      return { type: "print:open" };
    case "print:done":
      return { type: "print:done" };
    case "print:error": {
      const { message } = record;
      if (typeof message === "string" && message.length <= 2000) {
        return { type: "print:error", message };
      }
      return null;
    }
    default:
      return null;
  }
}

/// 砂箱（エディタ・書き出し・印刷）を配るオリジン。
function sandboxOrigin(): string {
  return new URL(b1Origin()).origin;
}

/// iframe へ MessagePort を移譲し、検証済みメッセージを購読するブリッジ。
export class EditorBridge {
  private channel: MessageChannel;
  private closed = false;

  constructor(
    iframe: HTMLIFrameElement,
    private onMessage: (msg: SandboxMessage) => void,
  ) {
    this.channel = new MessageChannel();
    this.channel.port1.onmessage = (ev: MessageEvent) => {
      if (this.closed) return;
      const msg = parseSandboxMessage(ev.data);
      if (msg) this.onMessage(msg);
    };
    // 砂箱は apps オリジン（allow-same-origin 付きで、opaque origin ではない）。宛先をそのオリジンに
    // 固定し、iframe が別のオリジンへ移っていたら port を渡さない（ブラウザが配送しない）。
    iframe.contentWindow?.postMessage({ type: "shiki:editor-port" }, sandboxOrigin(), [this.channel.port2]);
  }

  send(msg: HostMessage) {
    if (!this.closed) this.channel.port1.postMessage(msg);
  }

  close() {
    this.closed = true;
    this.channel.port1.close();
  }
}
