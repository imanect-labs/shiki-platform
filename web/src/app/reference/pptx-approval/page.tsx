"use client";

/// 見本から PowerPoint を作るときの承認の画面のギャラリー（デザイン確認・E2E 用）。
///
/// 認証・LLM・ingestion-worker 不要（middleware は /reference を除外）。題材はどれも架空。
/// 中身の形は、サーバの検査に通って確定した中身（`crates/chat/src/pptx_tool/confirmed.rs`）と同じ。

import * as React from "react";

import { ApprovalCard } from "@/components/chat/agent-progress";
import { DocumentRefCard } from "@/components/chat/document-ref-card";

const FULL = {
  template_id: "00000000-0000-4000-8000-000000000001",
  page: 1,
  name: "1月23日の催し.pptx",
  parent_id: null,
  data: { node_id: "00000000-0000-4000-8000-000000000002", name: "催しの予定.csv" },
  texts: [
    { slot: "見出し", text: "手を動かす一日を、\nこもれびで", unsourced: [] },
    { slot: "誘い", text: "はじめての方も歓迎します。先着30名に小さなおみやげがあります。", unsourced: ["30"] },
  ],
  values: [
    { name: "開催日", value: "1月23日", shown: ["1月23日　こもれび 2階"], origin: "data" },
    { name: "催しの数", value: "5", shown: ["この日の催しは全部で 5 件。", "全 5 件"], origin: "data" },
    { name: "会場", value: "こもれび 2階", shown: ["1月23日　こもれび 2階"], origin: "conversation" },
  ],
  tables: [
    {
      slot: "時間割",
      columns: ["時間", "催し", "場所", "定員", "参加費"],
      rows: [
        ["10:00〜11:00", "豆皿の絵付け", "作業台", "8名", "1,200円"],
        ["11:30〜12:15", "毛糸のコースター編み", "窓ぎわの席", "6名", "800円"],
        ["13:00〜13:40", "紙のランプ作り", "作業台", "10名", "600円"],
      ],
    },
  ],
  pictures: [{ slot: "会場", node_id: "00000000-0000-4000-8000-000000000003", alt: "作業台と道具" }],
  notes: ["見本に無いので使わなかった値: 終わりの時刻"],
  sources: {
    template_name: "催しの案内の見本.pptx",
    template_sha256: "",
    pictures: [{ name: "作業台.png", sha256: "" }],
  },
};

const TEXT_ONLY = {
  ...FULL,
  name: "お知らせ.pptx",
  data: null,
  texts: [FULL.texts[0]],
  values: [],
  tables: [],
  pictures: [],
  notes: [],
};

function Case({ id, title, children }: { id: string; title: string; children: React.ReactNode }) {
  return (
    <section data-testid={`pptx-approval-${id}`} className="min-w-0 space-y-1.5">
      <h2 className="text-[12px] font-medium text-muted-foreground">{title}</h2>
      {children}
    </section>
  );
}

function Card({ input }: { input: unknown }) {
  const [decided, setDecided] = React.useState<string | null>(null);
  if (decided) return <p className="text-[13px]">{decided}</p>;
  return (
    <ApprovalCard
      request={{ tool_call_id: "gallery", name: "pptx.create", input, input_sha256: "", reason: "" }}
      pending={false}
      onDecision={(approved) => setDecided(approved ? "承認しました" : "却下しました")}
    />
  );
}

export default function PptxApprovalGalleryPage() {
  return (
    <main className="mx-auto max-w-3xl space-y-8 p-4 md:p-6">
      <h1 className="text-lg font-semibold tracking-tight">見本から作る PowerPoint の承認</h1>
      <Case id="full" title="文・値・表・絵がそろったもの">
        <Card input={FULL} />
      </Case>
      <Case id="text" title="文だけのもの">
        <Card input={TEXT_ONLY} />
      </Case>
      <Case id="unreadable" title="中身を読めないもの（画面とサーバの版が違うなど）">
        <Card input={{ template_id: "x" }} />
      </Case>
      <Case id="withheld" title="共有した会話の相手に見えるもの（中身は届かない）">
        <Card input={{ withheld: true }} />
      </Case>
      <Case id="card" title="できたファイル">
        <DocumentRefCard
          raw={{ id: "x", name: "1月23日の催し.pptx", kind: "office", version: 1, created: true, auto_open: false }}
        />
      </Case>
    </main>
  );
}
