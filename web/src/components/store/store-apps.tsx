"use client";

/// ストアのアプリの欄（#1482）。組織のレジストリに公開されたアプリを、説明・使う権限・持つテーブルと一緒に並べる。
///
/// - 入っている: 「入っています」とアプリの一覧への口。
/// - 自分の申請が判断待ち: 「申請中」と取り下げ。
/// - アプリを公開した本人（入れられるのはアプリの持ち主だけ）: その場で入れられるので、同意の画面があるアプリの一覧へ。
///   `can_yank` は組織の管理者も真になるが、管理者でも持ち主でなければ入れられないので、ここでは使わない。
/// - それ以外: 理由を添えて導入を申請する（判断はアプリの持ち主・承認の受信箱とベルに届く）。

import * as React from "react";
import Link from "next/link";
import { AppWindow, Clock, Database, Loader2, Send, ShieldCheck } from "lucide-react";

import { Button } from "@/components/ui/button";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import { Textarea } from "@/components/ui/textarea";
import { toast } from "@/components/ui/use-toast";
import { useMe } from "@/hooks/use-me";
import { scopeLabel } from "@/lib/workflow-scopes";
import {
  listInstallations,
  listRegistry,
  type AppInstallation,
  type RegistryEntry,
} from "@/lib/miniapp-b1-api";
import {
  STORE_REQUESTS_CHANGED_EVENT,
  listAppListings,
  listInstallRequests,
  requestAppInstall,
  withdrawInstallRequest,
  type AppInstallRequest,
  type AppListing,
} from "@/lib/store-api";
import { SectionEmpty, SectionFailed, SectionHead, SectionLoading, matchesQuery, useLoad } from "./store-shared";

/// 申請の理由の上限（サーバの `MAX_REQUEST_TEXT` と同じ）。
const MAX_REASON = 1000;

type AppsData = {
  registry: RegistryEntry[];
  /// 掲載情報（説明・権限・テーブル名）を registry の id で引く。publish が古くて無いものは名前だけで出す。
  listings: Map<string, AppListing>;
  installed: AppInstallation[];
  requests: AppInstallRequest[];
};

async function loadApps(): Promise<AppsData> {
  const [registry, listings, installed, requests] = await Promise.all([
    listRegistry(),
    listAppListings(),
    listInstallations(),
    listInstallRequests("mine"),
  ]);
  return { registry, listings: new Map(listings.map((l) => [l.entry_id, l])), installed, requests };
}

export function StoreApps({
  query,
  limit,
  onMore,
}: {
  query: string;
  limit?: number;
  onMore?: () => void;
}) {
  const { data, error, reload } = useLoad(loadApps, []);
  const me = useMe().data;
  const [asking, setAsking] = React.useState<RegistryEntry | null>(null);

  // 申請を出した・取り下げた・決まったら読み直す（ベルと同じ合図）。
  React.useEffect(() => {
    window.addEventListener(STORE_REQUESTS_CHANGED_EVENT, reload);
    return () => window.removeEventListener(STORE_REQUESTS_CHANGED_EVENT, reload);
  }, [reload]);

  const items = (data?.registry ?? []).filter((r) =>
    matchesQuery(query, r.name, data?.listings.get(r.id)?.description, r.publisher),
  );
  const visible = limit ? items.slice(0, limit) : items;

  return (
    <section aria-labelledby="store-apps" data-testid="store-apps">
      <SectionHead
        id="store-apps"
        title="アプリ"
        note="社内で公開されたアプリです。組織に入れるには、アプリの持ち主の同意が要ります"
        onMore={onMore}
      />
      {error && !data ? (
        <SectionFailed what="アプリ" onRetry={reload} />
      ) : data === null ? (
        <SectionLoading rows={2} />
      ) : visible.length === 0 ? (
        <SectionEmpty>
          {query ? `「${query}」に合うアプリはありません。` : "公開されているアプリはまだありません。"}
        </SectionEmpty>
      ) : (
        <ul className="grid grid-cols-1 gap-3 md:grid-cols-2" aria-label="アプリ">
          {visible.map((r) => (
            <li key={r.id}>
              <AppCard
                entry={r}
                listing={data.listings.get(r.id) ?? null}
                mine={me !== null && me.id === r.publisher}
                installed={data.installed.some((i) => i.app_name === r.name)}
                request={data.requests.find((q) => q.app_name === r.name && q.status === "pending") ?? null}
                onAsk={() => setAsking(r)}
                onWithdrawn={reload}
              />
            </li>
          ))}
        </ul>
      )}
      <RequestDialog entry={asking} onClose={() => setAsking(null)} />
    </section>
  );
}

function AppCard({
  entry,
  listing,
  mine,
  installed,
  request,
  onAsk,
  onWithdrawn,
}: {
  entry: RegistryEntry;
  listing: AppListing | null;
  mine: boolean;
  installed: boolean;
  request: AppInstallRequest | null;
  onAsk: () => void;
  onWithdrawn: () => void;
}) {
  const [withdrawing, setWithdrawing] = React.useState(false);
  const scopes = listing?.requested_scopes ?? [];
  const tables = listing?.tables ?? [];

  const withdraw = async () => {
    if (!request) return;
    setWithdrawing(true);
    try {
      await withdrawInstallRequest(request.id);
      toast({ title: `「${entry.name}」の申請を取り下げました` });
      onWithdrawn();
    } catch (e) {
      toast({
        variant: "destructive",
        title: "取り下げられませんでした",
        description: e instanceof Error ? e.message : String(e),
      });
    } finally {
      setWithdrawing(false);
    }
  };

  return (
    <div data-testid="store-app-card" className="flex h-full flex-col gap-3 rounded-xl border bg-card p-4">
      <div className="flex items-start gap-3">
        <span className="flex size-10 shrink-0 items-center justify-center rounded-xl bg-[color-mix(in_oklab,var(--season-winter)_14%,transparent)] text-[var(--season-winter)]">
          <AppWindow className="size-5" aria-hidden />
        </span>
        <div className="min-w-0 flex-1">
          <p className="truncate text-[15px] font-semibold">{entry.name}</p>
          <p className="mt-0.5 text-[12px] text-muted-foreground">
            v{entry.version}・{entry.trust_tier === "first_party" ? "署名済み" : "社内"}
          </p>
        </div>
      </div>
      {listing?.description ? (
        <p className="line-clamp-3 text-[13px] leading-relaxed text-foreground/85">{listing.description}</p>
      ) : null}
      {listing ? (
        <div className="flex flex-wrap gap-x-4 gap-y-1 text-[12px] text-muted-foreground">
          <span className="inline-flex items-center gap-1" title={scopes.map(scopeLabel).join("、")}>
            <ShieldCheck className="size-3.5" aria-hidden />
            使う権限 {scopes.length} 件
          </span>
          {tables.length > 0 ? (
            <span className="inline-flex min-w-0 items-center gap-1">
              <Database className="size-3.5 shrink-0" aria-hidden />
              <span className="truncate">テーブル {tables.map((t) => `「${t}」`).join("")}</span>
            </span>
          ) : null}
        </div>
      ) : null}
      <div className="mt-auto flex flex-wrap items-center justify-end gap-2 pt-1">
        {installed ? (
          <>
            <span className="mr-auto text-[12.5px] font-medium text-[var(--season-summer)]">組織に入っています</span>
            <Button size="sm" variant="outline" asChild>
              <Link href="/apps">アプリの一覧で開く</Link>
            </Button>
          </>
        ) : request ? (
          <>
            <span className="mr-auto inline-flex items-center gap-1 text-[12.5px] text-muted-foreground">
              <Clock className="size-3.5" aria-hidden />
              申請中（持ち主の判断を待っています）
            </span>
            <Button size="sm" variant="ghost" onClick={() => void withdraw()} disabled={withdrawing}>
              {withdrawing ? <Loader2 className="size-4 animate-spin" aria-hidden /> : null}
              取り下げる
            </Button>
          </>
        ) : mine ? (
          <Button size="sm" asChild>
            <Link href="/apps">権限を確かめて入れる</Link>
          </Button>
        ) : (
          <Button size="sm" onClick={onAsk} data-testid="store-app-request">
            <Send className="size-4" aria-hidden />
            導入を申請
          </Button>
        )}
      </div>
    </div>
  );
}

function RequestDialog({ entry, onClose }: { entry: RegistryEntry | null; onClose: () => void }) {
  const [reason, setReason] = React.useState("");
  const [sending, setSending] = React.useState(false);
  const [shown, setShown] = React.useState(entry);
  React.useEffect(() => {
    if (entry) {
      setShown(entry);
      setReason("");
    }
  }, [entry]);

  const send = async () => {
    if (!shown) return;
    setSending(true);
    try {
      await requestAppInstall({ name: shown.name, version: shown.version, reason: reason.trim() });
      toast({
        title: `「${shown.name}」の導入を申請しました`,
        description: "判断が出たら、サイドバーのベルでお知らせします。",
      });
      onClose();
    } catch (e) {
      toast({
        variant: "destructive",
        title: "申請できませんでした",
        description: e instanceof Error ? e.message : String(e),
      });
    } finally {
      setSending(false);
    }
  };

  return (
    <Dialog open={entry !== null} onOpenChange={(o) => !o && onClose()}>
      <DialogContent className="max-w-md">
        <DialogHeader>
          <DialogTitle>
            導入を申請する
            <span className="mt-1 block break-all font-mono text-[12.5px] font-normal text-muted-foreground">
              {shown?.name} v{shown?.version}
            </span>
          </DialogTitle>
          <DialogDescription>
            アプリの持ち主に届きます。持ち主が使う権限を確かめて同意すると、組織のみんなが使えるようになります。
          </DialogDescription>
        </DialogHeader>
        <label className="block space-y-1.5">
          <span className="text-[13px] font-medium">使いたい理由（任意）</span>
          <Textarea
            value={reason}
            onChange={(e) => setReason(e.target.value.slice(0, MAX_REASON))}
            placeholder="例: 経理部の請求書の受付を、このアプリでまとめたいです"
            rows={4}
          />
          <span className="block text-right text-[11.5px] tabular-nums text-muted-foreground">
            {reason.length} / {MAX_REASON}
          </span>
        </label>
        <DialogFooter>
          <Button variant="outline" onClick={onClose}>
            キャンセル
          </Button>
          <Button onClick={() => void send()} disabled={sending} data-testid="store-app-request-send">
            {sending ? <Loader2 className="size-4 animate-spin" aria-hidden /> : <Send className="size-4" aria-hidden />}
            申請する
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
