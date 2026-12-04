"use client";

/// ストアのアプリの詳細（#1482）。画面の見取り図・作成されるテーブルと列・AI（ツール・モデル・予算）・自動で動く
/// 処理（定期実行・イベント・ワークフロー・サーバの処理）・外部への通信・要求する権限を見て、導入を申請する
/// （持ち主は自分で入れる）。

import * as React from "react";
import Link from "next/link";
import { useParams } from "next/navigation";
import { Loader2 } from "lucide-react";

import { Button } from "@/components/ui/button";
import { useMe } from "@/hooks/use-me";
import { formatDateTime } from "@/lib/format";
import { userLabel, useRefNames } from "@/components/approvals/approval-values";
import { STORE_REQUESTS_CHANGED_EVENT } from "@/lib/store-api";
import { scopeLabel } from "@/lib/workflow-scopes";
import {
  AsideNote,
  DetailLoading,
  DetailMissing,
  DetailSection,
  DetailShell,
  FactList,
  useLoad,
} from "@/components/store/store-shared";
import { RequestDialog, appStatus, loadApps, useWithdraw } from "@/components/store/store-apps";
import { AppThumb, fieldTypeLabel } from "@/components/store/store-thumbs";
import { describeTool } from "@/lib/tool-display";
import type { AppListing } from "@/lib/store-api";

type ListingField = NonNullable<AppListing["table_schemas"]>[number]["fields"][number];

export default function StoreAppPage() {
  const params = useParams<{ id: string }>();
  const id = decodeURIComponent(params.id);
  const { data, error, reload } = useLoad(loadApps, []);
  const me = useMe().data;
  const [asking, setAsking] = React.useState(false);
  const { busy, withdraw } = useWithdraw(reload);

  React.useEffect(() => {
    window.addEventListener(STORE_REQUESTS_CHANGED_EVENT, reload);
    return () => window.removeEventListener(STORE_REQUESTS_CHANGED_EVENT, reload);
  }, [reload]);

  const entry = data?.registry.find((r) => r.id === id) ?? null;
  useRefNames(entry ? [entry.publisher] : [], []);
  if ((error && !data) || (data && !entry)) return <DetailMissing what="アプリ" backHref="/store?kind=apps" />;
  if (!data || !entry) return <DetailLoading />;

  const listing = data.listings.get(entry.id) ?? null;
  const status = appStatus(data, entry, me?.id ?? null);

  const actions = (() => {
    switch (status.kind) {
      case "installed":
        return (
          <>
            <span className="text-[13px] tabular-nums text-muted-foreground" data-testid="store-app-installed">
              {status.installedVersion
                ? `v${status.installedVersion} を導入済み · 更新は持ち主がアプリの画面で行います`
                : "導入済み"}
            </span>
            <Button variant="outline" asChild>
              <Link href="/apps">アプリを開く</Link>
            </Button>
          </>
        );
      case "requested":
        return (
          <>
            <span className="text-[13px] text-muted-foreground">申請中</span>
            <Button variant="outline" onClick={() => void withdraw(entry, status.request)} disabled={busy}>
              {busy ? <Loader2 className="size-4 animate-spin" aria-hidden /> : null}
              申請を取り下げ
            </Button>
          </>
        );
      case "mine":
        return (
          <Button asChild>
            <Link href="/apps">インストール</Link>
          </Button>
        );
      case "requestable":
        return (
          <Button onClick={() => setAsking(true)} data-testid="store-app-request">
            導入を申請
          </Button>
        );
    }
  })();

  return (
    <DetailShell
      backHref="/store?kind=apps"
      title={entry.name}
      facts={`アプリ · v${entry.version} · ${entry.trust_tier === "first_party" ? "署名済み" : "社内"}`}
      description={listing?.description ? <p>{listing.description}</p> : null}
      actions={actions}
      aside={
        <>
          <FactList
            items={[
              ["公開した人", status.kind === "mine" ? "自分" : userLabel(entry.publisher)],
              ["公開日", new Date(entry.created_at).toLocaleDateString("ja-JP")],
              ...(listing
                ? ([
                    ["画面", listing.has_screen ? "あり" : "なし"],
                    ["テーブル", `${listing.tables.length} つ`],
                    ["AI", listing.tools?.length ? `ツール ${listing.tools.length} つ` : "使わない"],
                    ["自動で動く処理", `${runCount(listing)} つ`],
                    ["外部への通信", listing.egress?.length ? `${listing.egress.length} 件の宛先` : "しない"],
                    ["要求する権限", `${listing.requested_scopes.length} つ`],
                  ] as [string, string][])
                : []),
            ]}
          />
          <AsideNote>
            導入はアプリの持ち主が権限を確認して承認します。承認されると、組織のメンバーが使えるようになります。
          </AsideNote>
        </>
      }
    >
      {status.kind === "requested" ? (
        <DetailSection title="あなたの申請">
          <div className="border-y py-3">
            <p className="text-[13px] text-muted-foreground">{formatDateTime(status.request.created_at)} に申請 · 判断待ち</p>
            {status.request.reason ? <p className="mt-1 whitespace-pre-wrap">{status.request.reason}</p> : null}
          </div>
        </DetailSection>
      ) : null}

      {/* 画面の見取り図（テーブルの切り替えと、最初のテーブルの実際の列）。 */}
      <div className="-mx-4 aspect-[16/9] overflow-hidden border-y md:mx-0 md:rounded-md md:border">
        <AppThumb name={entry.name} listing={listing} large />
      </div>

      {listing ? <AppContents listing={listing} /> : null}

      {listing ? (
        <DetailSection title="要求する権限">
          {listing.requested_scopes.length === 0 ? (
            <p className="text-muted-foreground">なし</p>
          ) : (
            <dl className="divide-y border-y">
              {listing.requested_scopes.map((s) => (
                <div key={s} className="flex flex-wrap items-baseline justify-between gap-x-4 py-2.5">
                  <dt>{scopeLabel(s)}</dt>
                  <dd className="font-mono text-[12px] text-muted-foreground">{s}</dd>
                </div>
              ))}
            </dl>
          )}
        </DetailSection>
      ) : (
        <p className="text-[13px] text-muted-foreground">このアプリには説明がありません（古い公開のため）。</p>
      )}

      <RequestDialog
        entry={asking ? entry : null}
        onClose={() => {
          setAsking(false);
          reload();
        }}
      />
    </DetailShell>
  );
}

/// 自動で動く処理の数（定期実行・受け取るイベント・一緒に入るワークフロー）。
function runCount(l: AppListing): number {
  return (l.schedules?.length ?? 0) + (l.events?.length ?? 0) + (l.workflow_count ?? 0);
}

/// 中身: 作られるテーブルと列・AI・自動で動く処理・外部への通信。掲載情報が古く列が無いテーブルは名前だけ出す。
function AppContents({ listing }: { listing: AppListing }) {
  const tables = listing.table_schemas?.length
    ? listing.table_schemas
    : listing.tables.map((name) => ({ name, fields: [] as ListingField[] }));
  const tools = listing.tools ?? [];
  const models = listing.budget?.models ?? [];
  const daily = listing.budget?.daily_usd_micros ?? null;
  const schedules = listing.schedules ?? [];
  const events = listing.events ?? [];
  const functions = listing.server_functions ?? [];
  const egress = listing.egress ?? [];
  const workflows = listing.workflow_count ?? 0;
  return (
    <>
      {tables.length > 0 ? (
        <DetailSection title="作成されるテーブル">
          <div className="flex flex-col gap-6">
            {tables.map((t) => (
              <TableColumns key={t.name} name={t.name} fields={t.fields} />
            ))}
          </div>
        </DetailSection>
      ) : null}

      {tools.length > 0 || models.length > 0 || daily !== null ? (
        <DetailSection title="AI">
          <dl className="divide-y border-y">
            {tools.length > 0 ? (
              <Row label="使うツール">
                <ul className="flex flex-col gap-1">
                  {tools.map((t) => {
                    const d = describeTool({ name: t });
                    return (
                      <li key={t} className="flex flex-wrap items-baseline justify-between gap-x-4">
                        <span>{`${d.lead}${d.verb}`}</span>
                        <span className="font-mono text-[12px] text-muted-foreground">{t}</span>
                      </li>
                    );
                  })}
                </ul>
              </Row>
            ) : null}
            <Row label="モデル">{models.length > 0 ? models.join("、") : "組織で選べるモデル"}</Row>
            <Row label="1 日の上限">{daily !== null ? `$${(daily / 1_000_000).toFixed(2)}` : "組織の上限に従う"}</Row>
          </dl>
        </DetailSection>
      ) : null}

      {runCount(listing) > 0 || functions.length > 0 ? (
        <DetailSection title="自動で動く処理">
          <dl className="divide-y border-y">
            {schedules.length > 0 ? (
              <Row label="定期実行">
                <ul className="flex flex-col gap-1">
                  {schedules.map((s) => (
                    <li key={`${s.function}-${s.expr}`} className="flex flex-wrap items-baseline justify-between gap-x-4">
                      <span>{cronLabel(s.expr)}</span>
                      <span className="font-mono text-[12px] text-muted-foreground">{s.function}</span>
                    </li>
                  ))}
                </ul>
              </Row>
            ) : null}
            {events.length > 0 ? (
              <Row label="受け取るイベント">
                <span className="font-mono text-[12.5px]">{events.join("、")}</span>
              </Row>
            ) : null}
            {workflows > 0 ? <Row label="一緒に入るワークフロー">{`${workflows} つ`}</Row> : null}
            {functions.length > 0 ? (
              <Row label="サーバの処理">
                <span className="font-mono text-[12.5px]">{functions.join("、")}</span>
              </Row>
            ) : null}
          </dl>
        </DetailSection>
      ) : null}

      <DetailSection title="外部への通信">
        {egress.length === 0 ? (
          <p className="text-muted-foreground">しません</p>
        ) : (
          <ul className="divide-y border-y">
            {egress.map((h) => (
              <li key={h} className="py-2.5 font-mono text-[13px]">
                {h}
              </li>
            ))}
          </ul>
        )}
      </DetailSection>
    </>
  );
}

function Row({ label, children }: { label: string; children: React.ReactNode }) {
  return (
    <div className="grid gap-1 py-2.5 sm:grid-cols-[10rem_minmax(0,1fr)] sm:gap-4">
      <dt className="text-muted-foreground">{label}</dt>
      <dd className="min-w-0">{children}</dd>
    </div>
  );
}

/// テーブルの列（名前・型・必須）。
function TableColumns({ name, fields }: { name: string; fields: ListingField[] }) {
  return (
    <div>
      <h3 className="mb-2 flex items-baseline gap-2 text-sm font-medium">
        {name}
        {fields.length > 0 ? (
          <span className="text-[12px] font-normal tabular-nums text-muted-foreground">{fields.length} 列</span>
        ) : null}
      </h3>
      {fields.length === 0 ? (
        <p className="border-y py-2.5 text-[13px] text-muted-foreground">列は入れたときに作られます。</p>
      ) : (
        <table className="w-full border-y text-[13px]" aria-label={`テーブル「${name}」の列`}>
          <thead className="sr-only">
            <tr>
              <th>列</th>
              <th>型</th>
              <th>必須</th>
            </tr>
          </thead>
          <tbody className="divide-y">
            {fields.map((f) => (
              <tr key={f.name}>
                <td className="py-2 pr-4">{f.name}</td>
                <td className="py-2 pr-4 text-muted-foreground">{fieldTypeLabel(f.type)}</td>
                <td className="w-12 py-2 text-right text-[12px] text-muted-foreground">{f.required ? "必須" : ""}</td>
              </tr>
            ))}
          </tbody>
        </table>
      )}
    </div>
  );
}

const WEEKDAYS: Record<string, string> = {
  "0": "日",
  "7": "日",
  "1": "月",
  "2": "火",
  "3": "水",
  "4": "木",
  "5": "金",
  "6": "土",
  SUN: "日",
  MON: "月",
  TUE: "火",
  WED: "水",
  THU: "木",
  FRI: "金",
  SAT: "土",
};

/// cron 式（5 フィールド）のよくある形を言葉にする（毎時・毎日・平日・毎週・毎月）。それ以外は式のまま。
function cronLabel(expr: string): string {
  const f = expr.trim().split(/\s+/);
  if (f.length !== 5) return expr;
  const [mi, h, dom, mon, dow] = f;
  const num = (v: string) => /^\d+$/.test(v);
  if (!num(mi) || mon !== "*") return expr;
  if (h === "*" && dom === "*" && dow === "*") return `毎時 ${mi} 分`;
  if (!num(h)) return expr;
  const at = `${h}:${mi.padStart(2, "0")}`;
  const wd = WEEKDAYS[dow.toUpperCase()];
  if (dom === "*" && dow === "*") return `毎日 ${at}`;
  if (dom === "*" && (dow === "1-5" || dow.toUpperCase() === "MON-FRI")) return `平日 ${at}`;
  if (dom === "*" && wd) return `毎週${wd}曜 ${at}`;
  if (num(dom) && dow === "*") return `毎月 ${dom} 日 ${at}`;
  return expr;
}
