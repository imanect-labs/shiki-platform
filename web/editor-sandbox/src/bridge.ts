/// 砂箱エディタ ⇄ 親（アプリオリジン）の MessagePort ブリッジ（砂箱側・Task 11.2）。
///
/// 信頼境界: 砂箱はアプリ本体と別オリジンで動き、親の DOM/cookie/API に到達できない。
/// 通信は初回 handshake で親から移譲された MessagePort のみ。**親から見て砂箱発の
/// メッセージは敵対的入力**（PIT-23 と同型）— 検証は親側（editor-bridge.ts）が行う。
/// 型は親側（web/src/components/slides/editor-bridge.ts）と対で保つ。

import type { ExportReport, ExportSlide } from "./export";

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
}

export interface EditorState {
  canUndo: boolean;
  canRedo: boolean;
  editable: boolean;
  selection: SelectionState | null;
}

/// 親 → 砂箱。
export type HostMessage =
  | { type: "slide:load"; id: string; html: string; editable: boolean; bg: string | null }
  | { type: "slide:bg"; id: string; bg: string | null }
  | { type: "deck:theme"; themeId: string }
  | { type: "deck:chrome"; page: number; footer: string | null; pageNumbers: boolean }
  | { type: "deck:empty" }
  | {
      type: "cmd";
      name: "undo" | "redo" | "delete" | "duplicate" | "move-up" | "move-down" | "select-parent" | "deselect";
    }
  | { type: "insert"; block: string }
  | { type: "format"; name: "bold" | "italic" | "underline" | "strike" }
  | { type: "style"; prop: string; value: string | null }
  | { type: "text-kind"; tag: "h1" | "h2" | "h3" | "p" }
  | { type: "flush" }
  | {
      type: "export:run";
      slides: ExportSlide[];
      title: string;
      themeId: string;
      chrome: { footer: string | null; pageNumbers: boolean };
    };

/// 砂箱 → 親。
export type SandboxMessage =
  | { type: "ready" }
  | { type: "slide:changed"; id: string; html: string }
  | { type: "selection"; id: string; html: string }
  | { type: "selection:clear" }
  | { type: "state"; state: EditorState }
  | { type: "export:done"; blob: Blob; report: ExportReport }
  | { type: "export:error"; message: string };

/// handshake: 親が `{type:"shiki:editor-port"}` と共に port を postMessage してくる。
export function acceptPort(onMessage: (msg: HostMessage) => void): Promise<MessagePort> {
  return new Promise((resolve) => {
    window.addEventListener("message", function once(ev: MessageEvent) {
      const data = ev.data as { type?: string } | null;
      if (data?.type !== "shiki:editor-port" || !ev.ports[0]) return;
      window.removeEventListener("message", once);
      const port = ev.ports[0];
      port.onmessage = (e: MessageEvent) => onMessage(e.data as HostMessage);
      resolve(port);
    });
  });
}
