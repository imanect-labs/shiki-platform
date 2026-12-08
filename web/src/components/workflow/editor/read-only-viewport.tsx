"use client";

/// 見るだけのキャンバス（ストアの見本・#1482）の最初の見せ方。
///
/// 見せたいブロック（`focus`、省略は全体）が枠に収まれば中央に、収まらなければ `minZoom` の倍率で**左端（流れの
/// 始まり）をそろえて**置く。React Flow の fitView は中央に寄せるので、左から右へ伸びる流れの両端が切れ、
/// どこから始まるかが見えない。ブロックの大きさが測れてから 1 度だけ置く。

import * as React from "react";
import { useNodesInitialized, useReactFlow, useStoreApi } from "@xyflow/react";

/// 枠の内側の余白（px）。
const PAD = 20;

export function ReadOnlyViewport({ focus, minZoom = 0.05 }: { focus?: readonly string[]; minZoom?: number }) {
  const rf = useReactFlow();
  const store = useStoreApi();
  const initialized = useNodesInitialized();
  const key = focus?.join("|") ?? "";
  React.useEffect(() => {
    if (!initialized) return;
    const { width, height } = store.getState();
    if (!width || !height) return;
    const ids = key ? new Set(key.split("|")) : null;
    const nodes = rf.getNodes().filter((n) => !ids || ids.has(n.id));
    if (nodes.length === 0) return;
    const b = rf.getNodesBounds(nodes);
    const innerW = width - PAD * 2;
    const innerH = height - PAD * 2;
    const zoom = Math.min(1, Math.max(minZoom, Math.min(innerW / b.width, innerH / b.height)));
    const x = b.width * zoom <= innerW ? (width - b.width * zoom) / 2 - b.x * zoom : PAD - b.x * zoom;
    const y = (height - b.height * zoom) / 2 - b.y * zoom;
    void rf.setViewport({ x, y, zoom });
  }, [initialized, key, minZoom, rf, store]);
  return null;
}
