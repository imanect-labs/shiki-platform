"use client";

/// ストアのアプリの欄（#1482）。組織のレジストリに公開されたアプリを 1 行に 1 つ並べ、中身（作られるテーブルと列・
/// 自動で動く処理・AI のツール・外部への通信・要求する権限）を文字で見せる。押すと詳細のページへ。種類のページでは
/// 左で状態を絞り、新しい順・名前順に並べ替える。
///
/// - 入っている: 「導入済み」。
/// - 自分の申請が判断待ち: 「申請中」と取り下げ。
/// - アプリを公開した本人（入れられるのはアプリの持ち主だけ）: アプリの一覧の同意の画面からインストールする。
///   `can_yank` は組織の管理者も真になるが、管理者でも持ち主でなければ入れられないので、ここでは使わない。
/// - それ以外: 理由を添えて導入を申請する（判断はアプリの持ち主・承認の受信箱とベルに届く）。

import * as React from "react";
import Link from "next/link";
import { useRouter } from "next/navigation";
import { LayoutGrid, Loader2 } from "lucide-react";

import { Button } from "@/components/ui/button";
import { EmptyState } from "@/components/ui/empty-state";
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
  KindSection,
  SectionEmpty,
  SectionFailed,
  SectionLoading,
  ShowMore,
  SortSelect,
  EntryFacts,
  EntryList,
  StoreEntry,
  facetOptions,
  type FacetGroup,
  matchesQuery,
  useLoad,
  usePaged,
} from "./store-shared";
import { cronLabel } from "./store-format";
import { StatusDot } from "@/components/settings/settings-ui";
import { describeTool } from "@/lib/tool-display";
import { scopeLabel } from "@/lib/workflow-scopes";
import { startMakerChat } from "./create-menu";
import { AppThumb, StoreCollection, useStoreLayout } from "./store-layouts";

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
        <span data-testid="store-app-installed">
          <StatusDot>
            {status.installedVersion ? `v${status.installedVersion} を導入済み · v${entry.version} があります` : "導入済み"}
          </StatusDot>
        </span>
      );
    case "requested":
      return (
        <>
          <StatusDot on={false}>申請中</StatusDot>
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

/// 行の中身の事実（テーブルと列・自動で動く処理・AI のツール・外部への通信・要求する権限）。無いものは出さない。
export function appContentFacts(listing: AppListing): [string, string][] {
  const out: [string, string][] = [];
  const tables = listing.table_schemas?.length
    ? listing.table_schemas.map((t) =>
        t.fields.length > 0 ? `${t.name}（${t.fields.map((f) => f.name).join("・")}）` : t.name,
      )
    : listing.tables;
  if (tables.length > 0) out.push(["テーブル", tables.join("　")]);
  const runs = [
    ...(listing.schedules ?? []).map((s) => cronLabel(s.expr)),
    ...((listing.events?.length ?? 0) > 0 ? [`イベント ${listing.events?.length} 種`] : []),
    ...(listing.workflow_count ? [`ワークフロー ${listing.workflow_count} つ`] : []),
  ];
  if (runs.length > 0) out.push(["自動", runs.join("・")]);
  if (listing.tools?.length) {
    out.push([
      "AI",
      listing.tools
        .map((t) => {
          const d = describeTool({ name: t });
          return `${d.lead}${d.verb}`;
        })
        .join("・"),
    ]);
  }
  if (listing.egress?.length) out.push(["外部", listing.egress.join("・")]);
  out.push(["権限", listing.requested_scopes.length > 0 ? listing.requested_scopes.map(scopeLabel).join("・") : "なし"]);
  return out;
}

/// 状態の絞り込みの呼び名。
const STATUS_FACET_LABEL: Record<AppStatus["kind"], string> = {
  installed: "導入済み",
  requested: "申請中",
  mine: "自分が公開",
  requestable: "申請できる",
};

type Sort = "new" | "name";
const SORTS: { value: Sort; label: string }[] = [
  { value: "new", label: "新しい順" },
  { value: "name", label: "名前順" },
];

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
  const [status, setStatus] = React.useState("all");
  const [sort, setSort] = React.useState<Sort>("new");
  const layout = useStoreLayout();

  // 申請を出した・取り下げた・決まったら読み直す（ベルと同じ合図）。
  React.useEffect(() => {
    window.addEventListener(STORE_REQUESTS_CHANGED_EVENT, reload);
    return () => window.removeEventListener(STORE_REQUESTS_CHANGED_EVENT, reload);
  }, [reload]);

  const items = (data?.registry ?? []).filter((r) => {
    const l = data?.listings.get(r.id);
    return matchesQuery(query, r.name, l?.description, ...(l?.tables ?? []));
  });
  React.useEffect(() => {
    if (data) onCount?.(items.length);
  }, [data, items.length, onCount, query]);
  const statusOf = (r: RegistryEntry) => (data ? appStatus(data, r, me?.id ?? null) : ({ kind: "requestable" } as AppStatus));
  const filtered = items.filter((r) => status === "all" || statusOf(r).kind === status);
  const sorted = [...filtered].sort((a, b) =>
    sort === "name" ? a.name.localeCompare(b.name, "ja") : b.created_at.localeCompare(a.created_at),
  );
  const { visible, rest, more } = usePaged(sorted, `${query}|${status}|${sort}`);
  if (query && data && items.length === 0 && onMore) return null;
  const overview = Boolean(onMore);
  const shown = overview ? sorted.slice(0, limit) : visible;

  const facets: FacetGroup[] = [
    {
      title: "状態",
      options: facetOptions(
        items,
        (r) => statusOf(r).kind,
        status,
        (k) => STATUS_FACET_LABEL[k as AppStatus["kind"]] ?? k,
      ),
      value: status,
      onChange: setStatus,
    },
  ];

  return (
    <KindSection
      id="store-apps"
      title="アプリ"
      testId="store-apps"
      overview={overview}
      count={query ? items.length : undefined}
      onMore={onMore}
      facets={facets}
      total={data ? filtered.length : null}
      sort={<SortSelect value={sort} options={SORTS} onChange={setSort} />}
    >
      {error && !data ? (
        <SectionFailed what="アプリ" onRetry={reload} />
      ) : data === null ? (
        <SectionLoading />
      ) : shown.length === 0 ? (
        query ? (
          <SectionEmpty>{`「${query}」に合うアプリはありません。`}</SectionEmpty>
        ) : items.length > 0 ? (
          <SectionEmpty>合うアプリはありません。</SectionEmpty>
        ) : (
          <AppsEmpty />
        )
      ) : (
        <>
          {layout !== "current" ? (
            <StoreCollection
              layout={layout}
              label="アプリ"
              items={shown.map((r) => {
                const listing = data.listings.get(r.id) ?? null;
                const st = statusOf(r);
                return {
                  key: r.id,
                  href: `/store/apps/${encodeURIComponent(r.id)}`,
                  title: r.name,
                  meta: `v${r.version}${listing?.table_schemas?.length ? ` · テーブル ${listing.table_schemas.length}` : ""}`,
                  summary: listing?.description,
                  thumb: <AppThumb listing={listing} name={r.name} />,
                  group: STATUS_FACET_LABEL[st.kind],
                  testId: "store-app-card",
                  action: (
                    <AppAction
                      entry={r}
                      status={st}
                      onAsk={() => setAsking(r)}
                      onWithdraw={() => st.kind === "requested" && void withdraw(r, st.request)}
                      withdrawing={busy}
                    />
                  ),
                };
              })}
            />
          ) : (
          <EntryList label="アプリ">
            {shown.map((r, i) => {
              const listing = data.listings.get(r.id) ?? null;
              const st = statusOf(r);
              return (
                <StoreEntry
                  key={r.id}
                  href={`/store/apps/${encodeURIComponent(r.id)}`}
                  icon={LayoutGrid}
                  season={i}
                  testId="store-app-card"
                  title={r.name}
                  aside={`v${r.version}${st.kind === "mine" ? " · 自分が公開" : ""}`}
                  description={listing?.description}
                  action={
                    <AppAction
                      entry={r}
                      status={st}
                      onAsk={() => setAsking(r)}
                      onWithdraw={() => st.kind === "requested" && void withdraw(r, st.request)}
                      withdrawing={busy}
                    />
                  }
                >
                  {listing ? <EntryFacts items={appContentFacts(listing)} /> : null}
                </StoreEntry>
              );
            })}
          </EntryList>
          )}
          {overview ? null : <ShowMore rest={rest} onMore={more} />}
        </>
      )}
      <RequestDialog entry={asking} onClose={() => setAsking(null)} />
    </KindSection>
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
    <EmptyState
      data-testid="store-apps-empty"
      seasonal
      icon={LayoutGrid}
      title="組織に公開されたアプリはまだありません"
      description="アプリの画面で公開すると、ここに並びます。ほかのメンバーは中身と要求する権限を確かめて、導入を申請できます。"
      action={
        <div className="flex flex-wrap justify-center gap-2">
          <Button variant="outline" onClick={() => void make()} disabled={busy}>
            {busy ? <Loader2 className="size-4 animate-spin" aria-hidden /> : null}
            AI と作る
          </Button>
          <Button variant="ghost" asChild>
            <Link href="/apps">アプリの一覧</Link>
          </Button>
        </div>
      }
    />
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
