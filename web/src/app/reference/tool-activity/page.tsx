"use client";

/// ツール実行表示のギャラリー（デザイン確認・スクショ改善ループ用・issue #386）。
///
/// 認証・LLM 不要（middleware は /reference を除外）。実行中のローリング／完了後の
/// 折りたたみ／展開タイムライン／失敗表示／全 30 語彙のラベルを固定フィクスチャで並べる。
///
/// **なぜギャラリーが要るか**: 実行中（ローリング）の状態は stub LLM だとミリ秒で通過して
/// しまい、実機でスクショを撮れない。ここに固定状態で置くことで、ライト/ダーク両方の目視と
/// 回帰スクショが常に取れる。ラベル辞書（`lib/tool-display.ts`）の日本語が壊れていないかも
/// ここで一覧できる（30 語彙の網羅は `Record<ToolName, …>` が型で保証している）。

import * as React from "react";

import { ToolActivity, type ToolActivityItem } from "@/components/chat/tool-activity";

function Cell({
  id,
  title,
  children,
}: {
  id: string;
  title: string;
  children: React.ReactNode;
}) {
  return (
    <section data-testid={`tool-activity-${id}`} className="min-w-0">
      <h2 className="mb-1.5 text-[12px] font-medium text-muted-foreground">{title}</h2>
      {children}
    </section>
  );
}

/// 実行中（ローリング）: 5 件のうち直近 3 件だけが見える。
const RUNNING: ToolActivityItem[] = [
  {
    key: "r1",
    id: "r1",
    name: "web_search",
    running: false,
    ok: true,
    step: 0,
    input: { query: "2026 国内 SaaS 市場規模" },
    result: "web 検索結果 8 件",
  },
  {
    key: "r2",
    id: "r2",
    name: "doc_search",
    running: false,
    ok: true,
    step: 0,
    input: { query: "中期経営計画" },
    result: "社内文書 3 件",
  },
  {
    key: "r3",
    id: "r3",
    name: "web_fetch",
    running: true,
    step: 1,
    input: { url: "https://www.nikkei.com/article/DGXZQOUC1234567890" },
  },
  {
    key: "r4",
    id: "r4",
    name: "web_fetch",
    running: true,
    step: 1,
    input: { url: "https://www.itmedia.co.jp/news/articles/2607/29/news001.html" },
  },
  {
    key: "r5",
    id: "r5",
    name: "web_fetch",
    running: true,
    step: 1,
    input: { url: "https://www.meti.go.jp/policy/it_policy/statistics/outlook" },
  },
];

/// 完了（成功・失敗混在・並行あり）。展開すると step 境界でグループ化される。
/// ステップの合間: 呼び出しは全件返り、次の呼び出しがまだ来ていない（2 件＝窓は 2 行ぶん）。
const BETWEEN: ToolActivityItem[] = RUNNING.slice(0, 2);

const DONE: ToolActivityItem[] = [
  {
    key: "d1",
    id: "d1",
    name: "web_search",
    running: false,
    ok: true,
    step: 0,
    input: { query: "2026 国内 SaaS 市場規模" },
    result: "web 検索結果 8 件:\n[1] 国内 SaaS 市場は 2026 年に 1.6 兆円へ …",
  },
  {
    key: "d2",
    id: "d2",
    name: "web_fetch",
    running: false,
    ok: true,
    step: 1,
    input: { url: "https://www.nikkei.com/article/DGXZQOUC1234567890" },
    result: "HTTP 200\nContent-Type: text/html\n\n国内 SaaS 市場は 2026 年度に …",
  },
  {
    key: "d3",
    id: "d3",
    name: "web_fetch",
    running: false,
    ok: false,
    step: 1,
    input: { url: "https://example.invalid/ir/2026" },
    result: "取得に失敗しました: 名前解決に失敗",
  },
  {
    key: "d4",
    id: "d4",
    name: "fs_write",
    running: false,
    ok: true,
    step: 2,
    input: { name: "notes.md" },
    result: "notes.md を保存しました（3.2 KB）",
  },
  {
    key: "d5",
    id: "d5",
    name: "office.edit",
    running: false,
    ok: true,
    step: 3,
    input: { node_id: "00000000-0000-0000-0000-0000000000ab" },
    result: "1/1 件適用・新バージョン v12",
  },
];

/// 委譲（#391）: 同一ステップの複数サブエージェント＝「並行して N 件」。
/// 展開すると担当範囲とステップ数が出る（子の生イベントは親へ流れないため、これが唯一の詳細）。
const DELEGATION: ToolActivityItem[] = [
  {
    key: "g1",
    id: "g1",
    name: "subagent",
    running: false,
    ok: true,
    step: 0,
    input: { objective: "2024〜2026 の国内 SaaS 市場規模の実数", boundary: "国内・2024〜2026" },
    subagent: { boundary: "国内・2024〜2026", steps: 6, toolCalls: 9 },
    result: "国内市場は 2026 年に 1.2 兆円（総務省 2026-07・一次）。前年比 +14%（出典 1 系統）。",
  },
  {
    key: "g2",
    id: "g2",
    name: "subagent",
    running: false,
    ok: true,
    step: 0,
    input: { objective: "同期間の海外市場との比較", boundary: "北米・欧州・2024〜2026" },
    subagent: { boundary: "北米・欧州・2024〜2026", steps: 5, toolCalls: 7 },
    result: "北米は同期間 +9%、欧州 +11%（Gartner 2026-05・二次）。国内が上振れ。",
  },
  {
    key: "g3",
    id: "g3",
    name: "subagent",
    running: false,
    ok: false,
    step: 0,
    input: { objective: "規制・政策の動き", boundary: "国内・法改正のみ" },
    subagent: { boundary: "国内・法改正のみ", steps: 8, toolCalls: 12 },
    result: "サブエージェントは findings を返しませんでした（停止理由: Budget(Steps)）。",
  },
];

/// 全 30 語彙のラベル確認（対象あり）。日本語が壊れていないかを一覧で見る。
const ALL_VOCAB: ToolActivityItem[] = [
  { name: "skill", input: { name: "deep-research" } },
  { name: "subagent", input: { objective: "2026 年の国内 SaaS 市場規模", boundary: "国内のみ" } },
  { name: "doc_search", input: { query: "就業規則" } },
  { name: "doc_read", input: { file_id: "00000000-0000-0000-0000-000000000000", heading: "第5条" } },
  { name: "web_search", input: { query: "決算 2026" } },
  { name: "web_fetch", input: { url: "https://example.com/ir/2026/q1" } },
  { name: "code_interpreter", input: { code: "print(1)" } },
  { name: "fs_list", input: {} },
  { name: "fs_read", input: { name: "notes.md" } },
  { name: "grep", input: { pattern: "売上" } },
  { name: "fs_write", input: { name: "report.md" } },
  { name: "fs_edit", input: { name: "outline.md" } },
  { name: "fs_delete", input: { name: "tmp.txt" } },
  { name: "shell", input: { cmd: "ls -la" } },
  { name: "ui_reference", input: { kinds: ["pie", "calc"] } },
  { name: "emit_workflow", input: {} },
  { name: "read_workflow", input: {} },
  { name: "list_workflows", input: { query: "経費" } },
  { name: "search_workflows", input: { query: "経費" } },
  { name: "search_workflows", input: {} },
  { name: "document.read", input: {} },
  { name: "document.edit", input: {} },
  { name: "document.embed", input: {} },
  { name: "save_note", input: { name: "調査メモ" } },
  { name: "save_slide", input: { name: "提案資料" } },
  { name: "save_csv", input: { name: "売上明細" } },
  { name: "save_skill", input: { name: "expense-assistant" } },
  { name: "save_document", input: { name: "報告書" } },
  { name: "save_sheet", input: { name: "予算表" } },
  { name: "slide.read", input: {} },
  { name: "slide.edit", input: {} },
  { name: "office.edit", input: {} },
  { name: "office.live_edit", input: {} },
  { name: "office.read", input: {} },
  { name: "office.excel_edit", input: {} },
  { name: "office.word_edit", input: {} },
  { name: "pptx.template_read", input: {} },
  { name: "pptx.create", input: { name: "研修の案内" } },
  { name: "csv.query", input: { sql: "SELECT category, count(*) FROM data GROUP BY category" } },
  { name: "csv.patch", input: {} },
  { name: "csv.write", input: { name: "集計結果" } },
  { name: "data_query", input: { table: "経費" } },
  { name: "data_schema", input: { table: "経費" } },
  { name: "data_record_write", input: { table: "経費", op: "update" } },
  { name: "data_table_create", input: { name: "見積照会台帳" } },
  { name: "data_table_update", input: { table: "見積照会台帳" } },
  { name: "drive.find", input: { query: "経理", kind: "folder" } },
  { name: "drive.move", input: { destination_folder_id: "root" } },
  { name: "drive.move", input: { new_name: "2026年度" } },
  { name: "plan", input: {} },
  { name: "tool_search", input: { query: "CSV を集計する" } },
  { name: "skill_search", input: { query: "月次決算のチェック" } },
  { name: "tool_search", input: { query: "select:csv.query,csv.patch" } },
].map((t, i) => ({ ...t, key: `v${i}`, id: `v${i}`, running: false, ok: true, step: i }));

/// コード実行（結果の本文が届いた行を押すと、実行したコードと会話に記録された出力を開く）。
/// 成功（行の 160 文字より長い出力）・失敗・shell・却下は開ける。実行中と、共有の相手が見る行（サーバが
/// 結果の本文を空にして返す）は開けない。
const LONG_OUTPUT = [
  " 月  売上    前月比",
  ...Array.from({ length: 12 }, (_, i) => `${String(i + 1).padStart(2)}月 ${String(100 + i * 7).padStart(4)} ${(0.07 - i * 0.004).toFixed(3).padStart(8)}`),
  `備考: ${"長い行の折り返しを確かめるための注記です。".repeat(4)}`,
  "合計: 1662（末尾の目印）",
].join("\n");

const CODE_RUNS: ToolActivityItem[] = [
  {
    key: "c1",
    id: "c1",
    name: "code_interpreter",
    running: false,
    ok: true,
    step: 0,
    input: {
      code: [
        "import pandas as pd",
        "",
        "df = pd.DataFrame({\"月\": [f\"{m}月\" for m in range(1, 13)], \"売上\": [100 + i * 7 for i in range(12)]})",
        "df[\"前月比\"] = df[\"売上\"].pct_change().round(3)",
        "print(df.to_string(index=False))",
        "print(\"合計:\", df[\"売上\"].sum())",
      ].join("\n"),
    },
    result: LONG_OUTPUT,
  },
  {
    key: "c2",
    id: "c2",
    name: "code_interpreter",
    running: false,
    ok: false,
    step: 1,
    input: { code: "import pandas as pd\ndf = pd.read_excel(\"/workspace/売上.xlsx\")\nprint(df.head())" },
    result: [
      "stderr:",
      "Traceback (most recent call last):",
      "  File \"<stdin>\", line 2, in <module>",
      "FileNotFoundError: [Errno 2] No such file or directory: '/workspace/売上.xlsx'",
      // 却下の定型文を含むだけの失敗は、却下ではなく失敗として出す（全体一致でだけ却下とみなす）。
      "note: 操作 'shell' はユーザーに却下されました（実行していません）。",
      "（終了コード 1）",
    ].join("\n"),
  },
  {
    key: "c3",
    id: "c3",
    name: "shell",
    running: false,
    ok: true,
    step: 2,
    input: { cmd: "wc -l report.csv" },
    result: "stdout:\n1024 report.csv\n",
  },
  {
    key: "c4",
    id: "c4",
    name: "shell",
    running: false,
    ok: false,
    step: 3,
    input: { cmd: "rm -rf build/" },
    result: "操作 'shell' はユーザーに却下されました（実行していません）。",
  },
  {
    // 共有の相手が見る行: サーバが結果の本文を空にして返す（成否は残る）。
    key: "c5",
    id: "c5",
    name: "code_interpreter",
    running: false,
    ok: true,
    step: 4,
    input: { code: "print(42)" },
    result: "",
  },
  {
    key: "c6",
    id: "c6",
    name: "code_interpreter",
    running: true,
    step: 5,
    input: { code: "import time\nprint(sum(range(10**7)))" },
  },
];

/// ローリングの「動き」を確認するための再生デモ。
/// 実 LLM が無いとツールが 1 件ずつ増える様子を見られない（stub は一瞬で終わる）ため、
/// ここで一定間隔に追加して、新着が下から入り古い行が上へ抜けるのを目視する。
function RollingDemo() {
  const [count, setCount] = React.useState(1);
  const [playing, setPlaying] = React.useState(false);

  React.useEffect(() => {
    if (!playing) return;
    const id = window.setInterval(() => {
      setCount((c) => (c >= DEMO_STEPS.length ? 1 : c + 1));
    }, 1200);
    return () => window.clearInterval(id);
  }, [playing]);

  const items = DEMO_STEPS.slice(0, count).map((it, i) => ({
    ...it,
    running: i === count - 1,
    ok: i === count - 1 ? undefined : true,
  }));

  return (
    <div>
      <div className="mb-2 flex items-center gap-2">
        <button
          type="button"
          onClick={() => setPlaying((v) => !v)}
          className="rounded-md border border-border/60 px-2.5 py-1 text-[12px] transition-colors hover:bg-accent"
        >
          {playing ? "停止" : "再生"}
        </button>
        <span className="text-[12px] text-muted-foreground">
          {count} / {DEMO_STEPS.length} 件
        </span>
      </div>
      <ToolActivity items={items} streaming />
    </div>
  );
}

/// 再生デモで 1 件ずつ増えていくツール列（実際の deep research の進み方に寄せる）。
const DEMO_STEPS: ToolActivityItem[] = [
  { key: "s1",
    id: "s1", name: "web_search", running: false, step: 0, input: { query: "2026 国内 SaaS 市場規模" },
    result: "web 検索結果 8 件:\n[1] 国内SaaS市場調査\nhttps://www.itr.co.jp/report/saas-2026\n…\n[2] 市場規模の推移\nhttps://www.fuji-keizai.co.jp/press/2026\n…\n[3] 解説\nhttps://www.nikkei.com/article/DGXZQOUC12\n…" },
  { key: "s2",
    id: "s2", name: "web_fetch", running: false, step: 1, input: { url: "https://www.nikkei.com/article/DGXZQOUC12" },
    result: "国内 SaaS 市場は 2026 年に 1.8 兆円規模へ。前年比 17% 増と試算。" },
  { key: "s3",
    id: "s3", name: "web_fetch", running: false, step: 1, input: { url: "https://www.itmedia.co.jp/news/articles/2607" },
    result: "中堅企業の導入率が伸長。垂直特化型の伸びが全体を牽引した。" },
  { key: "s4",
    id: "s4", name: "doc_search", running: false, step: 2, input: { query: "中期経営計画 SaaS" },
    result: "社内文書 3 件:\n[1] 中期経営計画 2026\n[2] 事業部レビュー\n[3] 競合分析" },
  { key: "s5",
    id: "s5", name: "fs_write", running: false, step: 3, input: { name: "notes.md" } },
  { key: "s6",
    id: "s6", name: "web_search", running: false, step: 4, input: { query: "SaaS 解約率 ベンチマーク" },
    viaSubagent: true,
    result: "web 検索結果 12 件:\n[1] SaaS churn benchmarks\nhttps://openviewpartners.com/benchmarks\n…\n[2] 解約率の目安\nhttps://www.saastr.com/churn\n…" },
  { key: "s7",
    id: "s7", name: "web_fetch", running: false, step: 5, input: { url: "https://www.meti.go.jp/policy/it_policy" },
    viaSubagent: true,
    result: "IT 政策の方針。SaaS 利用の中小企業比率は 38%。" },
  { key: "s8",
    id: "s8", name: "fs_edit", running: false, step: 6, input: { name: "outline.md" } },
];

export default function ToolActivityGalleryPage() {
  return (
    <main className="mx-auto max-w-3xl space-y-8 p-6">
      <header>
        <h1 className="text-lg font-semibold tracking-tight">ツール実行表示</h1>
        <p className="mt-1 text-[13px] text-muted-foreground">
          チャットのツール実行可視化（issue #386）。操作のまとまりは常に 1 行: 実行中はいまの操作
          （変わるたびに 1 行ぶん送る）、合間は待ちの文言、終わったら要約。クリックで全件のタイムラインを開く。
        </p>
      </header>

      <Cell id="rolling-demo" title="1 行の送り（再生で 1 件ずつ増える）">
        <RollingDemo />
      </Cell>

      <Cell id="running" title="実行中（3 件が並行。最新の 1 件と、ほかの件数）">
        <ToolActivity items={RUNNING} streaming />
      </Cell>

      <Cell id="running-with-plan" title="実行中（計画のサブタスクをフェーズ行に出す）">
        <ToolActivity items={RUNNING} streaming phaseOverride="市場規模と成長率を調べています" />
      </Cell>

      <Cell id="between" title="ステップの合間（全件完了・生成中。待ちの文言）">
        <ToolActivity items={BETWEEN} streaming waitingLabel="次の手順を考えています" />
      </Cell>

      <Cell id="done" title="完了（1 行要約。クリックで全件）">
        <ToolActivity items={DONE} />
      </Cell>

      <Cell id="code-runs" title="コード実行（展開して行を押すと、コードと記録された出力）">
        <ToolActivity items={CODE_RUNS} streaming />
      </Cell>
      <Cell id="delegation" title="委譲（同一ステップ 3 体＝並行。展開で担当範囲とステップ数）">
        <ToolActivity items={DELEGATION} />
      </Cell>

      <Cell id="vocab" title="全ツール語彙のラベル（展開して確認する）">
        <ToolActivity items={ALL_VOCAB} />
      </Cell>
    </main>
  );
}
