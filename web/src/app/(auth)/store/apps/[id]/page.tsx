"use client";

/// ストアのアプリの詳細（#1482）。説明・要求する権限・持つテーブルを見て、導入を申請する（持ち主は自分で入れる）。

import * as React from "react";
import Link from "next/link";
import { useParams } from "next/navigation";
import { Loader2 } from "lucide-react";

import { Button } from "@/components/ui/button";
import { useMe } from "@/hooks/use-me";
import { formatDateTime } from "@/lib/format";
import { STORE_REQUESTS_CHANGED_EVENT } from "@/lib/store-api";
import { scopeLabel } from "@/lib/workflow-scopes";
import {
  DetailLoading,
  DetailMissing,
  DetailSection,
  DetailShell,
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
    >
      {listing ? (
        <DetailSection title="要求する権限">
          {listing.requested_scopes.length === 0 ? (
            <p className="text-muted-foreground">なし</p>
          ) : (
            <dl className="divide-y border-y">
              {listing.requested_scopes.map((s) => (
                <div key={s} className="flex flex-wrap items-baseline justify-between gap-x-4 py-2">
                  <dt>{scopeLabel(s)}</dt>
                  <dd className="font-mono text-[12px] text-muted-foreground">{s}</dd>
                </div>
              ))}
            </dl>
          )}
        </DetailSection>
      ) : null}

      {listing && listing.tables.length > 0 ? (
        <DetailSection title="作成されるテーブル">
          <ul className="divide-y border-y">
            {listing.tables.map((t) => (
              <li key={t} className="py-2">
                {t}
              </li>
            ))}
          </ul>
        </DetailSection>
      ) : null}

      {status.kind === "requested" ? (
        <DetailSection title="あなたの申請">
          <p className="text-muted-foreground">{formatDateTime(status.request.created_at)}</p>
          {status.request.reason ? <p className="mt-1 whitespace-pre-wrap">{status.request.reason}</p> : null}
        </DetailSection>
      ) : null}

      <p className="text-[13px] text-muted-foreground">
        導入はアプリの持ち主が権限を確認して承認します。承認されると、組織のメンバーが使えるようになります。
      </p>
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
