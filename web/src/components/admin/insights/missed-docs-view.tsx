"use client";

/// 活用分析 › 見つからなかった文書: 回答に「社内の情報が見つからない」と評価した人が選んだ
/// 「出てほしかった文書」を、文書ごとの回数と、検索のどこで見落としたかの内訳で並べる。
/// 質問・誰が付けたかは出さない。管理者が開けない文書は名前を伏せて 1 行にまとめる（サーバ側）。

import * as React from "react";
import Link from "next/link";
import { Info, Lock } from "lucide-react";

import {
  fetchMissedDocuments,
  MISS_STAGE_LABELS,
  type MissedDocs,
} from "@/lib/insights-api";
import { AdminPage, Panel } from "../admin-page";
import { formatInt } from "../format";
import {
  InsightsBody,
  InsightsToolbar,
  Note,
  useInsightsData,
  useInsightsFilter,
} from "./common";

type StageCount = MissedDocs["hidden"][number];

function Stages({ stages }: { stages: StageCount[] }) {
  return (
    <ul className="flex flex-wrap gap-1.5">
      {stages.map((s) => (
        <li
          key={s.stage}
          className="rounded-full bg-secondary px-2 py-0.5 text-xs"
        >
          {MISS_STAGE_LABELS[s.stage]}
          <span className="ml-1 tabular-nums text-muted-foreground">
            {formatInt(s.count)}
          </span>
        </li>
      ))}
    </ul>
  );
}

function Table({ d }: { d: MissedDocs }) {
  const hiddenTotal = d.hidden.reduce((n, s) => n + s.count, 0);
  return (
    <Panel
      title="出てほしかった文書"
      description={`この期間に選ばれた ${formatInt(d.total)} 件（回数の多い順・上位 50 件）`}
    >
      {d.total === 0 ? (
        <p className="px-4 py-6 text-center text-xs text-muted-foreground">
          この期間に選ばれた文書はありません
        </p>
      ) : (
        <div className="overflow-x-auto">
          <table className="w-full min-w-[560px] text-[13px]">
            <caption className="sr-only">
              文書ごとの回数と、検索で見落とした段階の内訳
            </caption>
            <thead className="whitespace-nowrap text-xs text-muted-foreground">
              <tr className="border-b">
                <th scope="col" className="px-4 py-2 text-left font-normal">
                  文書
                </th>
                <th scope="col" className="px-2 py-2 text-right font-normal">
                  回数
                </th>
                <th scope="col" className="px-4 py-2 text-left font-normal">
                  見落とした段階
                </th>
              </tr>
            </thead>
            <tbody>
              {d.items.map((m) => (
                <tr key={m.file_id} className="border-b last:border-b-0">
                  <th
                    scope="row"
                    className="max-w-[18rem] px-4 py-2.5 text-left font-normal"
                  >
                    <Link
                      href={`/file/${encodeURIComponent(m.file_id)}`}
                      className="block truncate underline-offset-4 hover:underline"
                      title={m.name}
                    >
                      {m.name}
                    </Link>
                  </th>
                  <td className="px-2 py-2.5 text-right tabular-nums">
                    {formatInt(m.count)}
                  </td>
                  <td className="px-4 py-2.5">
                    <Stages stages={m.stages} />
                  </td>
                </tr>
              ))}
              {hiddenTotal > 0 ? (
                <tr>
                  <th
                    scope="row"
                    className="px-4 py-2.5 text-left font-normal text-muted-foreground"
                  >
                    <span className="inline-flex items-center gap-1.5">
                      <Lock className="size-3.5" aria-hidden />
                      あなたが開けない文書
                    </span>
                  </th>
                  <td className="px-2 py-2.5 text-right tabular-nums">
                    {formatInt(hiddenTotal)}
                  </td>
                  <td className="px-4 py-2.5">
                    <Stages stages={d.hidden} />
                  </td>
                </tr>
              ) : null}
            </tbody>
          </table>
        </div>
      )}
      <Note>
        段階は、👎の後にその時点の状態でもう一度検索した結果です。回答したときの検索結果とは異なることがあります。
        「準備中」「準備に失敗」「検索の対象外」が多い文書は、取り込みを見直すと見つかるようになります。
        「候補に入らない」「関連が低い」が多い文書は、見出しや書き方を質問に寄せると見つかりやすくなります。
      </Note>
    </Panel>
  );
}

export function InsightsMissedDocsView() {
  const filter = useInsightsFilter();
  const state = useInsightsData(fetchMissedDocuments, filter);
  return (
    <AdminPage
      title="見つからなかった文書"
      description="回答に「社内の情報が見つからない」と評価した人が、出てほしかった文書として選んだもの。検索のどこで見落としたかを、選んだ人の権限で調べた結果です。質問・選んだ人は記録していません。"
      wide
    >
      <InsightsToolbar filter={filter} deptless />
      <div className="flex gap-3 rounded-lg border bg-card px-4 py-3 text-xs leading-relaxed text-muted-foreground">
        <Info className="mt-0.5 size-3.5 shrink-0" aria-hidden />
        <p>
          選べるようにするかは
          <Link
            href="/admin/ai/insights/settings"
            className="mx-0.5 font-medium underline underline-offset-4"
          >
            分析の設定
          </Link>
          で切り替えられます。
        </p>
      </div>
      <InsightsBody state={state} what="見つからなかった文書">
        {(d) => <Table d={d} />}
      </InsightsBody>
    </AdminPage>
  );
}
