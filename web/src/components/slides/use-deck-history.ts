"use client";

/// エディタの「元に戻す／やり直す」とデッキの操作の履歴（[`DeckHistory`]）を 1 本にまとめるフック。
///
/// ツールバーのボタン・作業面の ⌘Z・キャンバスの ⌘Z（砂箱から届く）はすべてここを通す。
/// 操作は順に 1 つずつ行う（エディタで戻した結果の状態が届く前に次を決めると、デッキの操作を
/// 飛ばしてエディタの操作をさらに戻してしまう）。
///
/// エディタの履歴が上限（GrapesJS の既定で 500 件）に達すると古い項目が捨てられ、位置が進まなくなる。
/// 1 枚のスライドを開いたまま 500 回を超えて編集した後は、デッキの操作が先に戻ることがある。

import * as React from "react";

import type { EditorState } from "@/components/slides/editor-bridge";
import type { EditorController } from "@/components/slides/slide-editor-host";
import { DeckHistory, type DeckStep, type EditorHistory } from "@/lib/slides/history";

/// エディタで戻した・やり直した後、状態が届くのを待つ上限。
const STATE_WAIT_MS = 400;

export type DeckHistoryApi = {
  /// デッキの操作を積む（null は何も変わらなかった操作）。
  record: (step: DeckStep | null) => void;
  /// 指定の操作だけを戻す（削除の通知の「元に戻す」）。
  undoStep: (step: DeckStep) => void;
  undo: () => void;
  redo: () => void;
  /// エディタが外れた（スライドが 0 枚・閲覧に切り替えた）。
  resetEditor: () => void;
  canUndo: boolean;
  canRedo: boolean;
  /// 砂箱から届いたエディタの状態（親の state へ入れる前に通す）。
  onEditorState: (state: EditorState) => void;
};

export function useDeckHistory({
  editorState,
  controllerRef,
  flush,
  select,
  resetKey,
}: {
  editorState: EditorState | null;
  controllerRef: React.MutableRefObject<EditorController | null>;
  flush: () => Promise<void>;
  select: (id: string) => void;
  /// これが変わったら履歴を捨てる（別のデッキ・下書きの流し込み）。
  resetKey: unknown;
}): DeckHistoryApi {
  const [history, setHistory] = React.useState(() => new DeckHistory());
  const [prevKey, setPrevKey] = React.useState(resetKey);
  if (prevKey !== resetKey) {
    setPrevKey(resetKey);
    setHistory(new DeckHistory());
  }
  React.useSyncExternalStore(history.subscribe, history.getVersion, history.getVersion);

  const stateRef = React.useRef<EditorState | null>(editorState);
  const waiters = React.useRef<((moved: boolean) => void)[]>([]);
  // エディタで戻した・やり直した直後の状態変化は、新しい操作として数えない。
  const ownChange = React.useRef(false);
  const queue = React.useRef<Promise<void>>(Promise.resolve());
  const live = React.useRef({ history, flush, select });
  React.useLayoutEffect(() => {
    live.current = { history, flush, select };
  });

  const editorHistory = (s: EditorState | null): EditorHistory => ({
    canUndo: Boolean(s?.canUndo),
    canRedo: Boolean(s?.canRedo),
    mark: s ? s.history : null,
  });

  const onEditorState = React.useCallback((state: EditorState) => {
    const prev = stateRef.current;
    stateRef.current = state;
    const moved =
      prev !== null &&
      (prev.history.epoch !== state.history.epoch || prev.history.pointer !== state.history.pointer);
    if (moved) {
      // 同じ履歴の中で先へ進んだ（戻す・やり直す以外の編集）なら、やり直しの列を捨てる。
      const grew = prev.history.epoch === state.history.epoch && state.history.pointer > prev.history.pointer;
      if (grew && !ownChange.current) live.current.history.editorChanged();
      ownChange.current = false;
    }
    const done = waiters.current;
    waiters.current = [];
    for (const fn of done) fn(moved);
  }, []);

  /// エディタが外れた（スライドが 0 枚・閲覧に切り替えた）。古い状態で戻す先を決めない。
  const resetEditor = React.useCallback(() => {
    stateRef.current = null;
    ownChange.current = false;
  }, []);

  /// 次に届く状態を待つ（`moved` は履歴の位置が動いたか）。`ms` を過ぎたら待つのをやめる。
  const nextState = React.useCallback(
    (ms: number, untilMoved: boolean) =>
      new Promise<void>((resolve) => {
        const timer = window.setTimeout(() => {
          waiters.current = waiters.current.filter((w) => w !== onState);
          resolve();
        }, ms);
        const onState = (moved: boolean) => {
          if (untilMoved && !moved) {
            waiters.current.push(onState);
            return;
          }
          window.clearTimeout(timer);
          resolve();
        };
        waiters.current.push(onState);
      }),
    [],
  );

  /// 書いている途中の文字を確定させ、その結果の状態が届くのを待つ（確定前の状態で戻す先を決めると、
  /// 書いた文字より前のデッキの操作を先に戻してしまう）。
  const settle = React.useCallback(async () => {
    if (!stateRef.current?.selection?.editingText) return;
    const arrived = nextState(STATE_WAIT_MS, false);
    await live.current.flush();
    await arrived;
  }, [nextState]);

  /// デッキの操作を戻す・やり直す前に、保存待ちの本文を Yjs へ書き込む（スライドを取り除く操作は
  /// その時点の本文を控えるので、エディタで戻した直後の本文が保存前だと、古い本文が控えられる）。
  const saveEditor = () => controllerRef.current?.flush({ keepSelection: true }) ?? Promise.resolve();

  /// エディタへ戻す・やり直すを送り、その結果の状態が届くまで待つ。
  const runEditor = async (name: "undo" | "redo") => {
    const controller = controllerRef.current;
    if (!controller) return;
    ownChange.current = true;
    const moved = nextState(STATE_WAIT_MS, true);
    controller.command(name);
    await moved;
    // 位置が動かなかった（何も戻らなかった）なら、次の編集を新しい操作として数える。
    ownChange.current = false;
  };

  const enqueue = React.useCallback((task: () => Promise<void>) => {
    const run = queue.current.then(task);
    queue.current = run.catch(() => undefined);
    return run;
  }, []);

  /// 何もできずに捨てた操作（ほかの人が対象を消した等）は飛ばして、次を試す。
  const MAX_SKIP = 5;

  const undo = () =>
    void enqueue(async () => {
      await settle();
      const { history: h, select: pick } = live.current;
      for (let i = 0; i < MAX_SKIP; i += 1) {
        const editor = editorHistory(stateRef.current);
        const target = h.undoTarget(editor);
        if (target === "editor") {
          h.editorUndone(editor);
          await runEditor("undo");
        } else if (target === "deck") {
          await saveEditor();
          const id = h.undoDeck();
          if (id === false) continue;
          if (id) pick(id);
        }
        return;
      }
    });

  const redo = () =>
    void enqueue(async () => {
      await settle();
      const { history: h, select: pick } = live.current;
      for (let i = 0; i < MAX_SKIP; i += 1) {
        const editor = editorHistory(stateRef.current);
        const target = h.redoTarget(editor);
        if (target === "editor") {
          h.editorRedone(editor);
          await runEditor("redo");
        } else if (target === "deck") {
          await saveEditor();
          const id = h.redoDeck(editorHistory(stateRef.current));
          if (id === false) continue;
          if (id) pick(id);
        }
        return;
      }
    });

  const record = React.useCallback(
    (step: DeckStep | null) => {
      if (!step) return;
      if (!stateRef.current?.selection?.editingText) {
        history.push(step, stateRef.current ? stateRef.current.history : null);
        return;
      }
      // 書いている途中の文字があるなら、先に確定させてからその後の位置で積む（確定前の位置で積むと、
      // 後から確定した文字の方が新しく見え、⌘Z でこの操作より先に文字が戻る）。
      void enqueue(async () => {
        await settle();
        history.push(step, stateRef.current ? stateRef.current.history : null);
      });
    },
    [history, enqueue, settle],
  );

  const undoStep = React.useCallback((step: DeckStep) => {
    const run = queue.current.then(() => {
      const id = live.current.history.undoStep(step);
      if (id) live.current.select(id);
    });
    queue.current = run.catch(() => undefined);
  }, []);

  const editor = editorHistory(editorState);
  return {
    record,
    undoStep,
    undo,
    redo,
    canUndo: editor.canUndo || history.canUndoDeck(),
    canRedo: history.redoTarget(editor) !== null,
    onEditorState,
    resetEditor,
  };
}
