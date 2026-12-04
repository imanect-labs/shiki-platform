"use client";

/// ストアのアプリの欄（#1482）。組織のレジストリに公開されたアプリを罫線の一覧で並べ、押すと詳細のページへ。
///
/// - 入っている: 「導入済み」。
/// - 自分の申請が判断待ち: 「申請中」と取り下げ。
/// - アプリを公開した本人（入れられるのはアプリの持ち主だけ）: アプリの一覧の同意の画面からインストールする。
///   `can_yank` は組織の管理者も真になるが、管理者でも持ち主でなければ入れられないので、ここでは使わない。
/// - それ以外: 理由を添えて導入を申請する（判断はアプリの持ち主・承認の受信箱とベルに届く）。

import * as React from "react";
import Link from "next/link";
import { useRouter } from "next/navigation";
import { Loader2 } from "lucide-react";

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
import {
  SectionEmpty,
  SectionFailed,
  SectionHead,
  SectionLoading,
  StoreList,
  StoreRow,
  matchesQuery,
  useLoad,
} from "./store-shared";
import { startMakerChat } from "./create-menu";

/// 申請の理由の上限（サーバの `MAX_REQUEST_TEXT` と同じ）。
const MAX_REASON = 1000;

export type AppsData = {
  registry: RegistryEntry[];
  /// 掲載情報（説明・権限・テーブル名）を registry の id で引く。publish が古くて無いものは名前だけで出す。
  listings: Map<string, AppListing>;
  installed: AppInstallation[];
  requests: AppInstallRequest[];
};

export async function loadApps(): Promise<AppsData> {
  const [registry, listings, installed, requests] = await Promise.all([
    listRegistry(),
    listAppListings(),
    listInstallations(),
    listInstallRequests("mine"),
  ]);
  return { registry, listings: new Map(listings.map((l) => [l.entry_id, l])), installed, requests };
}

/// 1 つのアプリについて、利用者から見た状態。
export type AppStatus =
  /// 入っている版が `entry` より古ければ、`installedVersion` が入っている版（更新は持ち主がアプリの画面で同意して行う）。
  | { kind: "installed"; installedVersion: string | null }
  | { kind: "requested"; request: AppInstallRequest }
  | { kind: "mine" }
  | { kind: "requestable" };

export function appStatus(data: AppsData, entry: RegistryEntry, meId: string | null): AppStatus {
  const inst = data.installed.find((i) => i.app_name === entry.name);
  if (inst) {
    return { kind: "installed", installedVersion: inst.installed_version !== entry.version ? inst.installed_version : null };
  }
  const request = data.requests.find((q) => q.app_name === entry.name && q.status === "pending");
  if (request) return { kind: "requested", request };
  if (meId !== null && meId === entry.publisher) return { kind: "mine" };
  return { kind: "requestable" };
}

/// 申請の取り下げ（一覧と詳細で共用）。
export function useWithdraw(onDone: () => void) {
  const [busy, setBusy] = React.useState(false);
  const withdraw = async (entry: RegistryEntry, request: AppInstallRequest) => {
    setBusy(true);
    try {
      await withdrawInstallRequest(request.id);
      toast({ title: `「${entry.name}」の申請を取り下げました` });
      onDone();
    } catch (e) {
      toast({
        variant: "destructive",
        title: "取り下げられませんでした",
        description: e instanceof Error ? e.message : String(e),
      });
    } finally {
      setBusy(false);
    }
  };
  return { busy, withdraw };
}

/// 状態に応じた右端の表示（一覧の行）。
function AppAction({
  entry,
  status,
  onAsk,
  onWithdraw,
  withdrawing,
}: {
  entry: RegistryEntry;
  status: AppStatus;
  onAsk: () => void;
  onWithdraw: () => void;
  withdrawing: boolean;
}) {
  switch (status.kind) {
    case "installed":
      return (
        <span className="text-[12.5px] tabular-nums text-muted-foreground" data-testid="store-app-installed">
          {status.installedVersion ? `v${status.installedVersion} を導入済み · v${entry.version} があります` : "導入済み"}
        </span>
      );
    case "requested":
      return (
        <>
          <span className="text-[12.5px] text-muted-foreground">申請中</span>
          <Button size="sm" variant="ghost" onClick={onWithdraw} disabled={withdrawing}>
            {withdrawing ? <Loader2 className="size-4 animate-spin" aria-hidden /> : null}
            取り下げ
          </Button>
        </>
      );
    case "mine":
      return (
        <Button size="sm" variant="outline" asChild>
          <Link href="/apps">インストール</Link>
        </Button>
      );
    case "requestable":
      return (
        <Button
          size="sm"
          variant="outline"
          onClick={onAsk}
          aria-label={`「${entry.name}」の導入を申請`}
          data-testid="store-app-request"
        >
          導入を申請
        </Button>
      );
  }
}

/// 一覧の事実（版・権限の数・テーブルの数）。
export function appFacts(entry: RegistryEntry, listing: AppListing | null): string[] {
  const out = [`v${entry.version}`];
  if (listing) {
    out.push(`権限 ${listing.requested_scopes.length}`);
    if (listing.tables.length > 0) out.push(`テーブル ${listing.tables.length}`);
  }
  return out;
}

export function StoreApps({
  query,
  limit,
  onMore,
  onCount,
}: {
  query: string;
  limit?: number;
  onMore?: () => void;
  onCount?: (n: number) => void;
}) {
  const { data, error, reload } = useLoad(loadApps, []);
  const me = useMe().data;
  const [asking, setAsking] = React.useState<RegistryEntry | null>(null);
  const { busy, withdraw } = useWithdraw(reload);

  // 申請を出した・取り下げた・決まったら読み直す（ベルと同じ合図）。
  React.useEffect(() => {
    window.addEventListener(STORE_REQUESTS_CHANGED_EVENT, reload);
    return () => window.removeEventListener(STORE_REQUESTS_CHANGED_EVENT, reload);
  }, [reload]);

  const items = (data?.registry ?? []).filter((r) => matchesQuery(query, r.name, data?.listings.get(r.id)?.description));
  React.useEffect(() => {
    if (data) onCount?.(items.length);
  }, [data, items.length, onCount, query]);
  if (query && data && items.length === 0 && onMore) return null;
  const visible = limit ? items.slice(0, limit) : items;

  return (
    <section aria-labelledby="store-apps" data-testid="store-apps">
      <SectionHead id="store-apps" title="アプリ" count={query ? items.length : undefined} onMore={onMore} />
      {error && !data ? (
        <SectionFailed what="アプリ" onRetry={reload} />
      ) : data === null ? (
        <SectionLoading />
      ) : visible.length === 0 ? (
        query ? (
          <SectionEmpty>{`「${query}」に合うアプリはありません。`}</SectionEmpty>
        ) : (
          <AppsEmpty />
        )
      ) : (
        <StoreList label="アプリ">
          {visible.map((r) => {
            const listing = data.listings.get(r.id) ?? null;
            const status = appStatus(data, r, me?.id ?? null);
            return (
              <StoreRow
                key={r.id}
                href={`/store/apps/${encodeURIComponent(r.id)}`}
                title={r.name}
                description={listing?.description}
                testId="store-app-card"
                facts={appFacts(r, listing).map((f) => (
                  <span key={f}>{f}</span>
                ))}
                action={
                  <AppAction
                    entry={r}
                    status={status}
                    onAsk={() => setAsking(r)}
                    onWithdraw={() => status.kind === "requested" && void withdraw(r, status.request)}
                    withdrawing={busy}
                  />
                }
              />
            );
          })}
        </StoreList>
      )}
      <RequestDialog entry={asking} onClose={() => setAsking(null)} />
    </section>
  );
}

/// 組織にまだアプリが公開されていない: どうすればここに並ぶかと、作る口を出す。
function AppsEmpty() {
  const router = useRouter();
  const [busy, setBusy] = React.useState(false);
  const make = async () => {
    setBusy(true);
    try {
      const href = await startMakerChat("apps");
      if (href) {
        router.push(href);
        return;
      }
      toast({
        variant: "destructive",
        title: "アプリを作るスキルがこの組織にありません",
        description: "管理者が公式スキルを取り込むと使えるようになります。",
      });
    } catch (e) {
      toast({
        variant: "destructive",
        title: "チャットを開始できませんでした",
        description: e instanceof Error ? e.message : String(e),
      });
    }
    setBusy(false);
  };
  return (
    <div
      data-testid="store-apps-empty"
      className="flex flex-col gap-4 border-y py-6 md:flex-row md:items-center md:justify-between"
    >
      <div className="max-w-prose">
        <p className="text-sm font-medium">組織に公開されたアプリはまだありません</p>
        <p className="mt-1 text-[13px] leading-relaxed text-muted-foreground">
          アプリの画面で公開すると、ここに並びます。ほかのメンバーは中身と要求する権限を確かめて、導入を申請できます。
        </p>
      </div>
      <div className="flex shrink-0 gap-2">
        <Button variant="outline" onClick={() => void make()} disabled={busy}>
          {busy ? <Loader2 className="size-4 animate-spin" aria-hidden /> : null}
          AI と作る
        </Button>
        <Button variant="ghost" asChild>
          <Link href="/apps">アプリの一覧</Link>
        </Button>
      </div>
    </div>
  );
}

/// 導入の申請（理由を添える）。
export function RequestDialog({ entry, onClose }: { entry: RegistryEntry | null; onClose: () => void }) {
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
      toast({ title: `「${shown.name}」の導入を申請しました`, description: "結果はベルに届きます。" });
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
          <DialogTitle>導入を申請</DialogTitle>
          <DialogDescription>
            {shown?.name} v{shown?.version} の導入をアプリの持ち主に申請します。持ち主が権限を確認して承認すると、組織で使えるようになります。
          </DialogDescription>
        </DialogHeader>
        <label className="block space-y-1.5">
          <span className="text-[13px] font-medium">理由（任意）</span>
          <Textarea
            value={reason}
            onChange={(e) => setReason(e.target.value.slice(0, MAX_REASON))}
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
            {sending ? <Loader2 className="size-4 animate-spin" aria-hidden /> : null}
            申請
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
