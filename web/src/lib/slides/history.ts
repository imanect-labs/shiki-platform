/// デッキの操作の「元に戻す／やり直す」（スライドの追加・削除・並べ替え・非表示・背景、テーマ・枠）。
///
/// スライドの中身の編集はエディタ（砂箱の GrapesJS）が自分の履歴で戻す。2 つの履歴を 1 本の流れとして
/// 扱うため、デッキの操作を積むときにエディタの履歴の位置（世代と位置）を控える。元に戻すときは、
/// 控えより後にエディタの操作が積まれていればエディタを、そうでなければデッキの操作を戻す。
/// エディタの履歴はスライドを開き直すたびに空になる（世代が変わる）ので、世代が違えば、いまの
/// エディタの操作はすべて控えより後のものになる。

/// エディタの履歴の位置（砂箱が状態と一緒に送る）。
export type EditorMark = { epoch: number; pointer: number };

/// 戻す・やり直す処理。戻り値は、選び直すスライドの id（無ければ選択はそのまま）。`false` は
/// 何もできなかった（ほかの人が対象を消した等）ことを表し、その操作は履歴から捨てる。
export type StepResult = string | null | false | void;
export type DeckStep = {
  undo: () => StepResult;
  redo: () => StepResult;
  /// 同じ値を続けて変える操作（フッターの書き直しなど）をまとめるための鍵。
  merge?: string;
};

type Entry = { step: DeckStep; mark: EditorMark | null; at: number };
type RedoToken = { kind: "deck"; entry: Entry } | { kind: "editor"; epoch: number };

/// 元に戻す・やり直すの行き先。
export type HistoryTarget = "editor" | "deck" | null;

/// エディタの履歴の状態（ツールバーの状態から取る）。
export type EditorHistory = { canUndo: boolean; canRedo: boolean; mark: EditorMark | null };

/// まとめる間隔（同じ鍵の操作がこの間に続けば 1 つの操作として戻す）。
const MERGE_MS = 1500;
/// 覚えておく操作の数。
const LIMIT = 100;

export class DeckHistory {
  private undos: Entry[] = [];
  private redos: RedoToken[] = [];
  private listeners = new Set<() => void>();
  private version = 0;

  subscribe = (fn: () => void) => {
    this.listeners.add(fn);
    return () => {
      this.listeners.delete(fn);
    };
  };

  /// 変化の版（useSyncExternalStore のスナップショット）。
  getVersion = () => this.version;

  private changed() {
    this.version += 1;
    for (const fn of this.listeners) fn();
  }

  /// デッキの操作を積む（やり直しの列は捨てる）。`mark` は積んだ時点のエディタの履歴の位置。
  push(step: DeckStep, mark: EditorMark | null, now = Date.now()) {
    const top = this.undos[this.undos.length - 1];
    // 間にエディタの操作を挟んでいれば（控えの位置が違えば）まとめない。
    if (step.merge && top?.step.merge === step.merge && now - top.at < MERGE_MS && sameMark(top.mark, mark)) {
      // 最初の操作の戻し方と、最後の操作のやり直し方を残す。
      top.step = { undo: top.step.undo, redo: step.redo, merge: step.merge };
      top.at = now;
    } else {
      this.undos.push({ step, mark, at: now });
      if (this.undos.length > LIMIT) this.undos.shift();
    }
    this.redos = [];
    this.changed();
  }

  /// エディタに新しい操作が積まれた（元に戻す・やり直す以外の変更）。やり直しの列を捨てる。
  editorChanged() {
    if (this.redos.length === 0) return;
    this.redos = [];
    this.changed();
  }

  /// 元に戻す先。エディタの操作が控えより新しければエディタ、そうでなければデッキ。
  undoTarget(editor: EditorHistory): HistoryTarget {
    const top = this.undos[this.undos.length - 1];
    if (editor.canUndo && (!top || newerThan(editor.mark, top.mark))) return "editor";
    return top ? "deck" : null;
  }

  /// やり直す先。エディタのやり直しは、戻したときと同じ世代でまだやり直せるときだけ（そうでない
  /// エディタの印は飛ばす）。読むだけで列は変えない。
  redoTarget(editor: EditorHistory): HistoryTarget {
    for (let i = this.redos.length - 1; i >= 0; i -= 1) {
      const token = this.redos[i];
      if (token.kind === "deck") return "deck";
      if (editorRedoable(token, editor)) return "editor";
    }
    return null;
  }

  /// エディタで戻したことを記録する（やり直しの列に積む）。
  editorUndone(editor: EditorHistory) {
    this.redos.push({ kind: "editor", epoch: editor.mark?.epoch ?? -1 });
    this.changed();
  }

  /// エディタでやり直したことを記録する。
  editorRedone(editor: EditorHistory) {
    this.dropStaleRedos(editor);
    const top = this.redos[this.redos.length - 1];
    if (top?.kind === "editor") this.redos.pop();
    this.changed();
  }

  /// デッキの操作を 1 つ戻す。選び直すスライドの id を返す（`false` は何もできずに捨てた）。
  undoDeck(): string | null | false {
    const entry = this.undos.pop();
    if (!entry) return null;
    const result = entry.step.undo();
    if (result !== false) this.redos.push({ kind: "deck", entry });
    this.changed();
    return result ?? null;
  }

  /// デッキの操作を 1 つやり直す。選び直すスライドの id を返す。
  redoDeck(editor: EditorHistory): string | null | false {
    this.dropStaleRedos(editor);
    const top = this.redos[this.redos.length - 1];
    if (top?.kind !== "deck") return null;
    this.redos.pop();
    const result = top.entry.step.redo();
    if (result !== false) this.undos.push(top.entry);
    this.changed();
    return result ?? null;
  }

  /// 指定の操作だけを戻す（削除の通知の「元に戻す」）。いちばん上なら通常どおり戻す。
  undoStep(step: DeckStep): string | null {
    const at = this.undos.findIndex((e) => e.step === step);
    if (at < 0) return null;
    if (at === this.undos.length - 1) return this.undoDeck() || null;
    this.undos.splice(at, 1);
    this.changed();
    return step.undo() || null;
  }

  canUndoDeck() {
    return this.undos.length > 0;
  }

  canRedoDeck() {
    return this.redos.length > 0;
  }

  /// エディタがもうやり直せない（新しい操作・開き直しで履歴が変わった）なら、上に残ったエディタの
  /// やり直しの印を捨てる。
  private dropStaleRedos(editor: EditorHistory) {
    let dropped = false;
    for (;;) {
      const top = this.redos[this.redos.length - 1];
      if (top?.kind !== "editor" || editorRedoable(top, editor)) break;
      this.redos.pop();
      dropped = true;
    }
    if (dropped) this.changed();
  }
}

function sameMark(a: EditorMark | null, b: EditorMark | null): boolean {
  return a?.epoch === b?.epoch && a?.pointer === b?.pointer;
}

function editorRedoable(token: { epoch: number }, editor: EditorHistory): boolean {
  return editor.canRedo && token.epoch === (editor.mark?.epoch ?? -1);
}

/// エディタの履歴の位置 `a` が、控え `b` より後か。世代が違えば、いまの履歴は控えより後に作られた。
function newerThan(a: EditorMark | null, b: EditorMark | null): boolean {
  if (!a || !b) return true;
  if (a.epoch !== b.epoch) return true;
  return a.pointer > b.pointer;
}
