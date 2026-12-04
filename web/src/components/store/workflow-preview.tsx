"use client";

/// ワークフローの見本（#1482）: エディタと同じキャンバスで、ひな形の IR を見るだけの状態で描く。
///
/// 繰り返し（枠）・判定の分かれ道・合流も、エディタで開いたときと同じ形で見える。エディタの並びは左から右へ
/// 長く伸びるので、全体を小さな枠に収めると文字が読めない。一覧の見本は、その流れの形が分かる所（分かれ道から
/// 合流まで、無ければ繰り返しの枠、どちらも無ければ最初のブロック）を、ブロックの文字が読める倍率で、先頭を左に
/// そろえて見せ（右にはみ出す所は切れる）、動かせない（押すと詳細へ移る）。画面に入ってから描く（並んだ見本を
/// 一度に描かない）。詳細の見本は全体を読める倍率で始まりから見せ、ドラッグで動かし、右下のボタンで拡大・全体
/// 表示ができる。

import * as React from "react";
import { ReactFlowProvider } from "@xyflow/react";

import { Canvas } from "@/components/workflow/editor/canvas";
import type { WorkflowIr } from "@/generated/workflow-ir";
import type { EditorLayout } from "@/lib/workflow-api";
import { cn } from "@/lib/utils";

/// 配置を持たないひな形は、エディタの自動の並べ方で置く（繰り返しの枠を描く版の配置として扱う）。
const LAYOUT: EditorLayout = { frames: 1 };
const NO_SELECTION = { kind: "none" } as const;
const NO_ERRORS: never[] = [];
const noop = () => {};

/// 一覧の見本で見せるブロック。分かれ道があれば分かれ道・その行き先・合流（繰り返しの中でも）、無ければ最初の
/// 繰り返しの枠とその前後、どちらも無ければ本体の最初の 3 つ。収まらなければ先頭を左にそろえて見せる。
export function previewFocus(ir: WorkflowIr): string[] {
  const top = ir.nodes.filter((n) => !n.parent);
  const next = (id: string) => ir.edges.filter((e) => e.from === id).map((e) => e.to);
  const prev = (id: string) => ir.edges.filter((e) => e.to === id).map((e) => e.from);
  const branch = ir.nodes.find((n) => n.type === "control.branch" || n.type === "control.switch");
  if (branch) {
    const arms = next(branch.id);
    const joins = arms.flatMap(next).filter((id) => ir.nodes.some((n) => n.id === id && n.type === "control.join"));
    return [branch.id, ...arms, ...new Set(joins)];
  }
  const map = top.find((n) => n.type === "control.map");
  if (map) return [...prev(map.id), map.id, ...next(map.id)];
  return top.slice(0, 3).map((n) => n.id);
}

export function WorkflowPreview({
  ir,
  interactive = false,
  zoom,
  className,
}: {
  /// 一覧の見本の倍率（未指定ならブロックの文字が読める倍率）。
  zoom?: number;
  /// ひな形の IR（ストアのカタログの `ir`）。
  ir: unknown;
  interactive?: boolean;
  className?: string;
}) {
  const ref = React.useRef<HTMLDivElement | null>(null);
  const [visible, setVisible] = React.useState(interactive);
  React.useEffect(() => {
    if (visible || !ref.current) return;
    const io = new IntersectionObserver(
      (entries) => {
        if (entries.some((e) => e.isIntersecting)) setVisible(true);
      },
      { rootMargin: "200px" },
    );
    io.observe(ref.current);
    return () => io.disconnect();
  }, [visible]);
  const typed = ir as WorkflowIr;
  const focus = React.useMemo(() => (interactive ? undefined : previewFocus(typed)), [interactive, typed]);

  return (
    <div
      ref={ref}
      className={cn("relative overflow-hidden", !interactive && "pointer-events-none select-none", className)}
      aria-hidden={interactive ? undefined : true}
    >
      {visible ? (
        <ReactFlowProvider>
          <Canvas
            ir={typed}
            layout={LAYOUT}
            selection={NO_SELECTION}
            serverErrors={NO_ERRORS}
            dispatch={noop}
            readOnly
            interactive={interactive}
            focus={focus}
            minFitZoom={interactive ? 0.6 : (zoom ?? 0.75)}
          />
        </ReactFlowProvider>
      ) : null}
    </div>
  );
}
