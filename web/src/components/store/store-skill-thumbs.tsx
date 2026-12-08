"use client";

/// ストアのスキルの一覧の見本（#1482・見比べ中）。
///
/// - 出来上がり: そのスキルで出来るもの（議事録・メールの下書き・確認の一覧・レポート…）を紙面の形で描く。
///   中身は「こういう形で出る」ことを示す例（実在のデータではない）。公式スキルだけ。
/// - ポスター: 呼び出しのコマンドと頼み方の例だけを大きな文字で置く。
///
/// 採る形が決まったら、例の中身はストアのカタログ（skill-guides.json）へ移す。

import { Check, Hash } from "lucide-react";

import type { SkillGuide } from "@/lib/store-api";
import { cn } from "@/lib/utils";
import { splitExample } from "./store-format";
import { THUMB_STAGE } from "./store-thumbs";

type Sample =
  | { kind: "doc"; title: string; sections: { h: string; items: string[] }[] }
  | { kind: "mail"; subject: string; lines: string[] }
  | { kind: "review"; title: string; rows: { clause: string; issue: string; level: "高" | "中" | "低" }[] }
  | { kind: "report"; title: string; lines: string[]; sources: string[] }
  | { kind: "translate"; src: string[]; dst: string[] }
  | { kind: "tree"; root: string; items: { q: string; a?: string }[] }
  | { kind: "message"; channel: string; text: string }
  | { kind: "form"; title: string; fields: string[] }
  | { kind: "steps"; title: string; steps: string[] }
  | { kind: "table"; title: string; cols: string[]; rows: string[][] };

/// 公式スキルの出来上がりの例（形を示すための例文）。
const SAMPLES: Record<string, Sample> = {
  minutes: {
    kind: "doc",
    title: "営業定例 議事録（12/5）",
    sections: [
      { h: "決まったこと", items: ["新価格は 1/10 の受注分から適用", "見積の書式を新しいものに統一"] },
      { h: "宿題", items: ["見積書の改定 — 田中・12/12 まで", "提案資料の差し替え — 佐藤・12/9 まで"] },
    ],
  },
  "business-mail": {
    kind: "mail",
    subject: "お見積書ご提出の遅れについてのお詫び",
    lines: [
      "〇〇商事 田中様",
      "いつもお世話になっております。",
      "ご依頼いただいたお見積書ですが、社内の確認に時間を要しており、1 月 20 日のご提出となる見込みです。",
    ],
  },
  "contract-review": {
    kind: "review",
    title: "確認したほうがよい条項",
    rows: [
      { clause: "第 8 条", issue: "損害賠償の上限がない", level: "高" },
      { clause: "第 12 条", issue: "1 年ごとの自動更新", level: "中" },
      { clause: "第 15 条", issue: "管轄が相手方の所在地", level: "低" },
    ],
  },
  "deep-research": {
    kind: "report",
    title: "中小企業での生成 AI の導入",
    lines: ["導入した企業の多くは、まず文書の作成と社内の問い合わせから始めている", "効果は作業時間の短縮として測られることが多い"],
    sources: ["中小企業白書 2025", "業界団体の調査レポート", "社内: 導入検討メモ.docx"],
  },
  translate: {
    kind: "translate",
    src: ["Getting started", "Install the CLI and sign in with your account."],
    dst: ["はじめに", "CLI を入れて、自分のアカウントでサインインします。"],
  },
  grilling: {
    kind: "tree",
    root: "来期の採用計画",
    items: [
      { q: "何人採るか", a: "エンジニア 3・営業 2" },
      { q: "いつまでに", a: "9 月の入社まで" },
      { q: "予算はいくらか" },
      { q: "だれが面接するか" },
    ],
  },
  "slack-notify": { kind: "message", channel: "営業", text: "今週の問い合わせ 12 件をまとめました。返信が必要なものは 3 件です。" },
  "skill-maker": {
    kind: "steps",
    title: "経費の質問に答える",
    steps: ["質問から費目と金額を読み取る", "経費規程の該当する条を引く", "使えるか・上限・必要な書類を答える"],
  },
  "workflow-maker": {
    kind: "steps",
    title: "週報の下書きを毎週つくる",
    steps: ["毎週金曜 17:00", "今週のメモを読む", "AI が週報の形で下書き", "ドライブに保存"],
  },
  "app-maker": {
    kind: "table",
    title: "備品の貸し出し",
    cols: ["備品", "借りた人", "返却日", "状態"],
    rows: [
      ["プロジェクタ", "佐藤", "12/10", "貸出中"],
      ["ノート PC 3", "田中", "12/6", "返却済み"],
    ],
  },
  "template-maker": { kind: "form", title: "出張報告書", fields: ["日程", "目的", "成果", "経費"] },
};

/// 紙面（白い紙を台の下へはみ出させて置く）。
function Sheet({ children, className }: { children: React.ReactNode; className?: string }) {
  return (
    <div
      className={cn(
        "absolute inset-x-[9%] top-[13%] bottom-[-8%] overflow-hidden rounded-t-lg border border-border/70 bg-white px-5 pt-4 text-[11px] leading-relaxed text-zinc-700 shadow-sm dark:bg-zinc-900 dark:text-zinc-300",
        className,
      )}
    >
      {children}
    </div>
  );
}

function SheetTitle({ children }: { children: React.ReactNode }) {
  return <p className="mb-2 truncate text-[13px] font-semibold text-zinc-900 dark:text-zinc-100">{children}</p>;
}

const LEVEL_TONE: Record<"高" | "中" | "低", string> = {
  高: "bg-season-autumn/18 text-[color-mix(in_oklab,var(--season-autumn)_80%,var(--foreground))]",
  中: "bg-season-summer/18 text-[color-mix(in_oklab,var(--season-summer)_80%,var(--foreground))]",
  低: "bg-muted text-muted-foreground",
};

function SampleBody({ sample }: { sample: Sample }) {
  switch (sample.kind) {
    case "doc":
      return (
        <Sheet>
          <SheetTitle>{sample.title}</SheetTitle>
          {sample.sections.map((s) => (
            <div key={s.h} className="mb-1.5">
              <p className="font-semibold text-zinc-900 dark:text-zinc-100">{s.h}</p>
              <ul>
                {s.items.map((i) => (
                  <li key={i} className="truncate before:mr-1.5 before:content-['・']">
                    {i}
                  </li>
                ))}
              </ul>
            </div>
          ))}
        </Sheet>
      );
    case "mail":
      return (
        <Sheet>
          <p className="mb-2 flex gap-2 border-b pb-1.5">
            <span className="shrink-0 text-zinc-500">件名</span>
            <span className="truncate font-semibold text-zinc-900 dark:text-zinc-100">{sample.subject}</span>
          </p>
          {sample.lines.map((l) => (
            <p key={l} className="mb-1 line-clamp-2">
              {l}
            </p>
          ))}
        </Sheet>
      );
    case "review":
      return (
        <Sheet>
          <SheetTitle>{sample.title}</SheetTitle>
          <ul className="divide-y">
            {sample.rows.map((r) => (
              <li key={r.clause} className="flex items-center gap-2 py-1.5">
                <span className="w-12 shrink-0 text-zinc-500">{r.clause}</span>
                <span className="min-w-0 flex-1 truncate">{r.issue}</span>
                <span className={cn("shrink-0 rounded px-1.5 py-px text-[10.5px] font-medium", LEVEL_TONE[r.level])}>
                  重要度 {r.level}
                </span>
              </li>
            ))}
          </ul>
        </Sheet>
      );
    case "report":
      return (
        <Sheet>
          <SheetTitle>{sample.title}</SheetTitle>
          {sample.lines.map((l, i) => (
            <p key={l} className="mb-1 line-clamp-2">
              {l}
              <sup className="ml-0.5 text-season-winter">[{i + 1}]</sup>
            </p>
          ))}
          <p className="mt-2 border-t pt-1.5 text-[10.5px] text-zinc-500">出典</p>
          <ol className="text-[10.5px] text-zinc-500">
            {sample.sources.map((s, i) => (
              <li key={s} className="truncate">
                <span className="mr-1.5 tabular-nums">{i + 1}.</span>
                {s}
              </li>
            ))}
          </ol>
        </Sheet>
      );
    case "translate":
      return (
        <Sheet className="grid grid-cols-2 gap-4">
          {[sample.src, sample.dst].map((col, ci) => (
            <div key={ci} className={cn(ci === 1 && "border-l pl-4")}>
              <p className="mb-1.5 text-[13px] font-semibold text-zinc-900 dark:text-zinc-100">{col[0]}</p>
              {col.slice(1).map((l) => (
                <p key={l} className="line-clamp-3">
                  {l}
                </p>
              ))}
            </div>
          ))}
        </Sheet>
      );
    case "tree":
      return (
        <Sheet>
          <SheetTitle>{sample.root}</SheetTitle>
          <ul className="space-y-1 border-l pl-3">
            {sample.items.map((it) => (
              <li key={it.q} className="flex items-center gap-2">
                <span
                  className={cn(
                    "flex size-3.5 shrink-0 items-center justify-center rounded-full border",
                    it.a ? "border-season-winter bg-season-winter text-white" : "border-zinc-300",
                  )}
                >
                  {it.a ? <Check className="size-2.5" strokeWidth={3} /> : null}
                </span>
                <span className="shrink-0">{it.q}</span>
                {it.a ? <span className="truncate text-zinc-500">— {it.a}</span> : null}
              </li>
            ))}
          </ul>
        </Sheet>
      );
    case "message":
      return (
        <Sheet>
          <p className="mb-2 flex items-center gap-1 font-semibold text-zinc-900 dark:text-zinc-100">
            <Hash className="size-3.5" />
            {sample.channel}
          </p>
          <div className="flex gap-2">
            <span className="size-6 shrink-0 rounded-md bg-zinc-200 dark:bg-zinc-700" />
            <div className="min-w-0">
              <p className="font-semibold text-zinc-900 dark:text-zinc-100">
                Shiki ワークフロー <span className="font-normal text-zinc-500">17:00</span>
              </p>
              <p className="line-clamp-3">{sample.text}</p>
            </div>
          </div>
        </Sheet>
      );
    case "form":
      return (
        <Sheet>
          <p className="mb-2 text-center text-[13px] font-semibold text-zinc-900 dark:text-zinc-100">{sample.title}</p>
          <div className="grid grid-cols-[3.5rem_1fr] border-l border-t">
            {sample.fields.map((f) => (
              <div key={f} className="contents">
                <span className="border-b border-r bg-zinc-50 px-1.5 py-1 dark:bg-zinc-800">{f}</span>
                <span className="border-b border-r" />
              </div>
            ))}
          </div>
        </Sheet>
      );
    case "steps":
      return (
        <Sheet>
          <SheetTitle>{sample.title}</SheetTitle>
          <ol className="space-y-1.5">
            {sample.steps.map((s, i) => (
              <li key={s} className="flex items-center gap-2 rounded-md border px-2 py-1">
                <span className="w-3 shrink-0 text-zinc-500 tabular-nums">{i + 1}</span>
                <span className="truncate">{s}</span>
              </li>
            ))}
          </ol>
        </Sheet>
      );
    case "table":
      return (
        <Sheet>
          <SheetTitle>{sample.title}</SheetTitle>
          <div className="grid overflow-hidden rounded border" style={{ gridTemplateColumns: `repeat(${sample.cols.length}, minmax(0,1fr))` }}>
            {sample.cols.map((c) => (
              <span key={c} className="truncate border-b bg-zinc-50 px-1.5 py-1 font-medium dark:bg-zinc-800">
                {c}
              </span>
            ))}
            {sample.rows.flat().map((v, i) => (
              <span key={i} className="truncate border-b px-1.5 py-1">
                {v}
              </span>
            ))}
          </div>
        </Sheet>
      );
  }
}

/// スキルの見本（出来上がり）。例の無いスキル（社内で公開したもの）はポスターにする。
export function SkillResultThumb({ name, guide }: { name: string; guide: SkillGuide | null }) {
  const sample = guide ? SAMPLES[name] : undefined;
  if (!sample) return <SkillPosterThumb name={name} guide={guide} />;
  return (
    <div className={cn(THUMB_STAGE, "bg-muted/50")} aria-hidden>
      <SampleBody sample={sample} />
    </div>
  );
}

/// スキルの見本（ポスター）: 呼び出しのコマンドを大きく、その下に頼み方の例。
export function SkillPosterThumb({ name, guide }: { name: string; guide: SkillGuide | null }) {
  const ex = guide?.examples[0] ? splitExample(guide.examples[0]) : null;
  const command = ex?.command ?? `/${name}`;
  return (
    <div className={cn(THUMB_STAGE, "flex flex-col justify-end gap-2 bg-muted/50 px-7 pb-6")} aria-hidden>
      <p className="truncate font-mono text-[30px] font-semibold leading-none tracking-tight text-foreground/90">{command}</p>
      {ex?.body ? <p className="line-clamp-2 text-[14px] leading-snug text-muted-foreground">{ex.body}</p> : null}
    </div>
  );
}
