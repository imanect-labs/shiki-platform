"use client";

/// 活用分析 › 検索の取りこぼし（#38 の 5/5）: 欲しい文書が出なかった検索の件数の推移・原因の内訳・
/// 事例の trace_id。検索の文言・本文・誰が検索したかは出さない（サーバが返さない）。
/// 事例の trace_id から監査ログ（同じ trace_id で絞る）と、設定があれば Tempo・Langfuse へ飛べる。

import * as React from "react";
import Link from "next/link";
import { Check, Copy, ExternalLink, EyeOff } from "lucide-react";

import {
  fetchSearchMisses,
  type MissCase,
  type SearchMisses,
} from "@/lib/insights-api";
import { AdminPage, Panel, StatTile } from "../admin-page";
import { formatInt } from "../format";
import { YuiChart, yuiNumber } from "../yui-chart";
import {
  BarRow,
  InsightsBody,
  InsightsToolbar,
  MoreLink,
  Note,
  pct,
  useInsightsData,
  useInsightsFilter,
} from "./common";

/// 4 種の表示名（推移の系列・事例の種類で共通）。
const KINDS = [
  { key: "zero", label: "ゼロ件", hint: "検索が 1 件も返さなかった" },
  { key: "uncited", label: "引用されなかった", hint: "返した結果が回答で 1 つも引用されなかった" },
  { key: "retried", label: "検索し直し", hint: "同じ回答の中で 2 回目以降の検索" },
  { key: "self_reported", label: "本人申告", hint: "👎「社内の情報が見つからない」" },
] as const;

type KindKey = (typeof KINDS)[number]["key"];

const kindLabel = (k: string) => KINDS.find((x) => x.key === k)?.label ?? k;

const CALLER_LABELS: Record<string, string> = {
  doc_search: "チャット（文書検索ツール）",
  classic_rag: "チャット（自動の文書検索）",
  api: "検索 API",
  other: "その他",
};

const timeFmt = new Intl.DateTimeFormat("ja-JP", {
  timeZone: "Asia/Tokyo",
  month: "numeric",
  day: "numeric",
  hour: "2-digit",
  minute: "2-digit",
  hour12: false,
});

const dayJst = (iso: string) =>
  new Intl.DateTimeFormat("sv-SE", { timeZone: "Asia/Tokyo" }).format(new Date(iso));

function TrendChart({ days }: { days: SearchMisses["days"] }) {
  const source = React.useMemo(() => {
    const kind = days.length <= 14 ? "bar" : "line";
    const md = (iso: string) => {
      const [, m, d] = iso.split("-").map(Number);
      return `${m}/${d}`;
    };
    return [
      kind,
      "unit: 件",
      `日 | ${KINDS.map((k) => k.label).join(" | ")}`,
      ...days.map(
        (d) =>
          `${md(d.day)} | ${yuiNumber(d.zero)} | ${yuiNumber(d.uncited)} | ${yuiNumber(d.retried)} | ${yuiNumber(d.self_reported)}`,
      ),
    ].join("\n");
  }, [days]);
  const empty = days.every((d) => d.zero + d.uncited + d.retried + d.self_reported === 0);
  if (empty) {
    return (
      <div className="flex h-[200px] items-center justify-center rounded-md border border-dashed text-xs text-muted-foreground">
        この期間に取りこぼしの記録はありません
      </div>
    );
  }
  return <YuiChart source={source} label="日ごとの取りこぼしの件数（種類ごと）" minHeight={300} />;
}

function Causes({ causes }: { causes: SearchMisses["causes"] }) {
  const max = Math.max(1, ...causes.map((c) => c.count));
  if (causes.length === 0) {
    return (
      <p className="px-4 py-6 text-center text-xs text-muted-foreground">
        この期間に原因の分かる取りこぼしはありません
      </p>
    );
  }
  return (
    <ul className="flex flex-col gap-4 px-4 py-3.5">
      {causes.map((c) => (
        <li key={c.group}>
          <ul>
            <BarRow label={c.label} value={`${formatInt(c.count)} 件`} ratio={c.count / max} />
          </ul>
          <ul className="mt-1.5 flex flex-wrap gap-1.5" aria-label={`${c.label}の内訳`}>
            {c.details.map((d) => (
              <li
                key={`${d.source}-${d.key}`}
                className="rounded-full bg-secondary px-2 py-0.5 text-xs"
                title={d.source === "diagnosis" ? "本人が選んだ文書の診断" : "ゼロ件の検索の理由"}
              >
                {d.label}
                <span className="ml-1 text-muted-foreground">
                  {d.source === "diagnosis" ? "診断" : "ゼロ件"}
                </span>
                <span className="ml-1 tabular-nums text-muted-foreground">{formatInt(d.count)}</span>
              </li>
            ))}
          </ul>
        </li>
      ))}
    </ul>
  );
}

function CopyTrace({ trace }: { trace: string }) {
  const [done, setDone] = React.useState(false);
  return (
    <button
      type="button"
      onClick={() => {
        void navigator.clipboard
          ?.writeText(trace)
          .then(() => {
            setDone(true);
            setTimeout(() => setDone(false), 1500);
          })
          .catch(() => {
            // コピーできない環境は何もしない（文字は選択してコピーできる）
          });
      }}
      className="inline-flex size-6 shrink-0 items-center justify-center rounded-md text-muted-foreground transition-colors hover:bg-accent hover:text-foreground focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
      aria-label={done ? "コピーしました" : "trace_id をコピー"}
      title={done ? "コピーしました" : "trace_id をコピー"}
    >
      {done ? <Check className="size-3.5" aria-hidden /> : <Copy className="size-3.5" aria-hidden />}
    </button>
  );
}

const linkCls =
  "inline-flex items-center gap-0.5 rounded-sm underline-offset-4 hover:underline focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring";

function TraceCell({ c }: { c: MissCase }) {
  if (!c.trace_id) return <span className="text-muted-foreground">—</span>;
  // 監査ログは trace の要求が記録された日で絞る（本人申告では評価した日と違うことがある）。
  const day = dayJst(c.trace_at ?? c.at);
  const audit = `/admin/audit?${new URLSearchParams({ trace_id: c.trace_id, from: day, to: day })}`;
  return (
    <div className="flex flex-col gap-1">
      <div className="flex items-center gap-1">
        <span className="font-mono text-xs" title={c.trace_id}>
          {c.trace_id.slice(0, 12)}…
        </span>
        <CopyTrace trace={c.trace_id} />
      </div>
      <div className="flex flex-wrap gap-x-3 gap-y-0.5 text-xs">
        <Link href={audit} className={linkCls}>
          監査ログ
        </Link>
        {c.tempo_url ? (
          <a href={c.tempo_url} target="_blank" rel="noreferrer noopener" className={linkCls}>
            Tempo
            <ExternalLink className="size-3" aria-hidden />
          </a>
        ) : null}
        {c.langfuse_url ? (
          <a href={c.langfuse_url} target="_blank" rel="noreferrer noopener" className={linkCls}>
            Langfuse
            <ExternalLink className="size-3" aria-hidden />
          </a>
        ) : null}
      </div>
    </div>
  );
}

function Caller({ c }: { c: MissCase }) {
  if (!c.caller) return <span className="text-muted-foreground">👎 の評価</span>;
  return (
    <>
      {CALLER_LABELS[c.caller] ?? c.caller}
      {c.returned != null ? (
        <span className="ml-1 tabular-nums text-muted-foreground">{formatInt(c.returned)} 件</span>
      ) : null}
    </>
  );
}

function Cases({ d }: { d: SearchMisses }) {
  if (d.cases_hidden) {
    return (
      <div className="flex items-start gap-2 px-4 py-5 text-xs leading-relaxed text-muted-foreground">
        <EyeOff className="mt-0.5 size-3.5 shrink-0" aria-hidden />
        <p>
          この期間・部署で検索した人が 5 人未満のため、個人が分からないよう事例は表示しません。
          期間を広げるか、部署の絞り込みを外してください。
        </p>
      </div>
    );
  }
  if (d.cases.length === 0) {
    return (
      <p className="px-4 py-6 text-center text-xs text-muted-foreground">
        この期間に取りこぼしの事例はありません
      </p>
    );
  }
  const hasExternal = d.cases.some((c) => c.tempo_url || c.langfuse_url);
  return (
    <>
      <ul className="divide-y md:hidden" aria-label="取りこぼしの事例（新しい順）">
        {d.cases.map((c, i) => (
          <li key={`${c.at}-${c.trace_id ?? ""}-${i}`} className="flex flex-col gap-1.5 px-4 py-3 text-[13px]">
            <div className="flex flex-wrap items-center gap-1.5">
              <span className="mr-1 tabular-nums">{timeFmt.format(new Date(c.at))}</span>
              {c.kinds.map((k) => (
                <span key={k} className="whitespace-nowrap rounded-full bg-secondary px-2 py-0.5 text-xs">
                  {kindLabel(k)}
                </span>
              ))}
            </div>
            {c.cause_label ? <p className="text-xs">{c.cause_label}</p> : null}
            <p className="text-xs text-muted-foreground"><Caller c={c} /></p>
            <TraceCell c={c} />
          </li>
        ))}
      </ul>
      <div className="hidden overflow-x-auto md:block">
        <table className="w-full min-w-[640px] text-[13px]">
          <caption className="sr-only">取りこぼしの事例（新しい順）。検索の文言・本文・検索した人は含みません</caption>
          <thead className="whitespace-nowrap text-xs text-muted-foreground">
            <tr className="border-b">
              <th scope="col" className="px-4 py-2 text-left font-normal">
                日時
              </th>
              <th scope="col" className="px-2 py-2 text-left font-normal">
                種類
              </th>
              <th scope="col" className="px-2 py-2 text-left font-normal">
                原因
              </th>
              <th scope="col" className="px-2 py-2 text-left font-normal">
                呼び出し元
              </th>
              <th scope="col" className="px-4 py-2 text-left font-normal">
                trace_id
              </th>
            </tr>
          </thead>
          <tbody>
            {d.cases.map((c, i) => (
              <tr key={`${c.at}-${c.trace_id ?? ""}-${i}`} className="border-b align-top last:border-b-0">
                <td className="whitespace-nowrap px-4 py-2.5 tabular-nums">
                  {timeFmt.format(new Date(c.at))}
                </td>
                <td className="px-2 py-2.5">
                  <ul className="flex flex-wrap gap-1">
                    {c.kinds.map((k) => (
                      <li key={k} className="whitespace-nowrap rounded-full bg-secondary px-2 py-0.5 text-xs">
                        {kindLabel(k)}
                      </li>
                    ))}
                  </ul>
                </td>
                <td className="px-2 py-2.5 text-xs">
                  {c.cause_label ?? <span className="text-muted-foreground">—</span>}
                </td>
                <td className="px-2 py-2.5 text-xs">
                  <Caller c={c} />
                </td>
                <td className="px-4 py-2.5">
                  <TraceCell c={c} />
                </td>
              </tr>
            ))}
          </tbody>
        </table>
      </div>
      <Note>
        新しい順に最大 50 件。trace_id から、その要求の処理の流れ（監査ログ{hasExternal ? "・Tempo・Langfuse" : ""}
        ）を追えます。
        {hasExternal
          ? null
          : " Tempo・Langfuse へのリンクは、サーバの設定（SHIKI__INSIGHTS__TEMPO_TRACE_URL・SHIKI__INSIGHTS__LANGFUSE_TRACE_URL）があると出ます。"}
      </Note>
    </>
  );
}

function rateOf(t: SearchMisses["totals"], k: KindKey): string | undefined {
  if (k === "self_reported") return "評価の件数";
  return t.searches > 0 ? `検索 ${formatInt(t.searches)} 回の ${pct(t[k] / t.searches, 1)}` : "検索の記録がありません";
}

function Body({ d }: { d: SearchMisses }) {
  return (
    <>
      <section aria-label="取りこぼしの件数" className="grid grid-cols-2 gap-3 lg:grid-cols-4">
        {KINDS.map((k) => (
          <StatTile key={k.key} label={k.label} value={`${formatInt(d.totals[k.key])} 件`} sub={rateOf(d.totals, k.key)} />
        ))}
      </section>
      <Panel title="件数の推移" description="日ごとの件数（日本時間）。1 回の検索が複数の種類に当てはまることがあります。">
        <div className="px-2 pb-2 pt-1">
          <TrendChart days={d.days} />
        </div>
        <Note>
          {KINDS.map((k) => `${k.label}＝${k.hint}`).join("、")}。
        </Note>
      </Panel>
      <Panel
        title="原因の内訳"
        description="ゼロ件の検索の理由と、本人が選んだ文書の診断を、検索の段階でまとめたもの"
        actions={<MoreLink href="/admin/ai/insights/missed-documents">文書ごとに見る</MoreLink>}
      >
        <Causes causes={d.causes} />
      </Panel>
      <Panel title="事例" description="取りこぼしの記録がある検索と 👎 の評価">
        <Cases d={d} />
      </Panel>
    </>
  );
}

export function InsightsSearchMissesView() {
  const filter = useInsightsFilter();
  const state = useInsightsData(fetchSearchMisses, filter);
  return (
    <AdminPage
      title="検索の取りこぼし"
      description="社内文書の検索で欲しい文書が出なかった兆候の件数・原因・事例。検索の文言・文書の本文・検索した人は記録・表示しません。"
      wide
    >
      <InsightsToolbar filter={filter} />
      <InsightsBody state={state} what="検索の取りこぼし">
        {(d) => <Body d={d} />}
      </InsightsBody>
    </AdminPage>
  );
}
