"use client";

/// ストアのアプリの詳細（#1482）。説明・要求する権限・持つテーブルを見て、導入を申請する（持ち主は自分で入れる）。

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
                    ["要求する権限", `${listing.requested_scopes.length} つ`],
                    ["作成されるテーブル", `${listing.tables.length} つ`],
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

      {listing && listing.tables.length > 0 ? (
        <DetailSection title="作成されるテーブル">
          <ul className="grid gap-4 sm:grid-cols-2" aria-label="作成されるテーブル">
            {listing.tables.map((t) => (
              <li key={t}>
                <TableSketch name={t} />
              </li>
            ))}
          </ul>
        </DetailSection>
      ) : null}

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

/// テーブルの見取り図（名前と罫線だけ。列はアプリが入ったときに決まるので描かない）。
function TableSketch({ name }: { name: string }) {
  return (
    <div className="overflow-hidden rounded-md border bg-background" aria-label={`テーブル「${name}」`}>
      <div className="border-b bg-muted/50 px-3 py-2 text-[13px] font-medium">{name}</div>
      <div aria-hidden className="grid grid-cols-[1.5rem_repeat(3,minmax(0,1fr))]">
        {Array.from({ length: 4 }).map((_, r) => (
          <React.Fragment key={r}>
            <span className="h-6 border-b border-r text-center text-[10.5px] leading-6 tabular-nums text-muted-foreground/70 last:border-b-0">
              {r + 1}
            </span>
            {Array.from({ length: 3 }).map((__, c) => (
              <span key={c} className={`h-6 border-b ${c < 2 ? "border-r" : ""} ${r === 3 ? "border-b-0" : ""}`}>
                {r === 0 ? <span className="mx-2 mt-2.5 block h-1 w-2/3 rounded-full bg-muted-foreground/20" /> : null}
              </span>
            ))}
          </React.Fragment>
        ))}
      </div>
    </div>
  );
}
