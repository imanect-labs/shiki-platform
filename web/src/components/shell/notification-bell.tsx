"use client";

/// サイドバーのベル（#1482）。承認の受信箱への入口と、ストアの申請の結果のお知らせ。
///
/// - 件数のバッジ = ワークフローの承認待ち＋判断できるストアの申請＋見ていない申請の結果。
/// - 開くと「判断待ち」（承認・ストアの申請 → 承認の受信箱の該当タブ）と「お知らせ」（自分の申請の結果）。
///   開いたら申請の結果を見たことにする（バッジから外す）。
/// - 「承認をすべて見る」で /approvals へ。承認の受信箱そのものの入口はここに集める（サイドバーの行は無い）。

import * as React from "react";
import Link from "next/link";
import { Bell } from "lucide-react";

import { cn } from "@/lib/utils";
import { relativeTime } from "@/lib/format";
import { Popover, PopoverContent, PopoverTrigger } from "@/components/ui/popover";
import { Tooltip, TooltipContent, TooltipTrigger } from "@/components/ui/tooltip";
import { useApprovalCount, type ApprovalCount } from "@/hooks/use-approval-count";
import { useStoreRequestCounts } from "@/hooks/use-store-request-counts";
import { userLabel, useRefNames } from "@/components/approvals/approval-values";
import {
  listInstallRequests,
  markInstallRequestsSeen,
  type AppInstallRequest,
  type InstallRequestCounts,
} from "@/lib/store-api";

/// お知らせに出す件数の上限（新しい順）。
const NOTICE_LIMIT = 5;
/// 判断待ちのストアの申請を 1 件ずつ出す上限（超えた分は「ほか N 件」）。
const INBOX_LIMIT = 3;

/// バッジに出す合計（読めた分だけ足す・数え切れなかった承認は「+」）。
export function bellBadge(
  approvals: ApprovalCount | null,
  store: InstallRequestCounts | null,
): { text: string; spoken: string } | null {
  const total = (approvals?.count ?? 0) + (store?.inbox_pending ?? 0) + (store?.mine_unseen ?? 0);
  const more = approvals?.more ?? false;
  if (total === 0 && !more) return null;
  if (total === 0) return { text: "…", spoken: "お知らせがあるかもしれません" };
  const text = total > 99 || more ? `${Math.min(total, 99)}+` : String(total);
  return { text, spoken: `${text} 件` };
}

/// 申請の結果の 1 行の文。
export function noticeText(r: AppInstallRequest): string {
  if (r.status === "approved") return `「${r.app_name}」の導入が承認され、使えるようになりました`;
  if (r.status === "rejected") return `「${r.app_name}」の導入の申請は見送られました`;
  return `「${r.app_name}」を申請しました（判断を待っています）`;
}

export function NotificationBell({
  variant = "default",
  onNavigate,
}: {
  /// default: 新しいチャットの横（40px）・rail: レールの縦並び（36px）・mobile: スマホのドロワ（48px）。
  variant?: "default" | "rail" | "mobile";
  onNavigate?: () => void;
}) {
  const approvals = useApprovalCount();
  const store = useStoreRequestCounts();
  const badge = bellBadge(approvals, store);
  const [open, setOpen] = React.useState(false);
  const [notices, setNotices] = React.useState<AppInstallRequest[] | null>(null);
  const [noticeError, setNoticeError] = React.useState(false);
  // 判断待ちのストアの申請（開いたときに読む・読めなければ件数の行だけを出す）。
  const [inbox, setInbox] = React.useState<AppInstallRequest[] | null>(null);
  const storePendingCount = store?.inbox_pending ?? 0;

  React.useEffect(() => {
    if (!open || storePendingCount === 0) return;
    let alive = true;
    listInstallRequests("inbox")
      .then((items) => alive && setInbox(items.filter((r) => r.status === "pending")))
      .catch(() => alive && setInbox(null));
    return () => {
      alive = false;
    };
  }, [open, storePendingCount]);
  useRefNames(
    React.useMemo(() => [...new Set((inbox ?? []).slice(0, INBOX_LIMIT).map((r) => r.requested_by))].sort(), [inbox]),
    [],
  );

  React.useEffect(() => {
    if (!open) return;
    let alive = true;
    setNoticeError(false);
    listInstallRequests("mine")
      .then((items) => {
        if (!alive) return;
        const shown = items.filter((r) => r.status !== "withdrawn").slice(0, NOTICE_LIMIT);
        setNotices(shown);
        // 見せた結果だけをバッジから外す（出し切れなかった結果・読んだあとに決まった結果は未読のまま。
        // 失敗しても次に開いたときに外す）。
        const seen = shown.filter((r) => !r.seen && (r.status === "approved" || r.status === "rejected"));
        if (seen.length > 0) markInstallRequestsSeen(seen.map((r) => r.id)).catch(() => undefined);
      })
      .catch(() => alive && setNoticeError(true));
    return () => {
      alive = false;
    };
  }, [open]);

  const workflowPending = approvals?.count ?? 0;
  const storePending = store?.inbox_pending ?? 0;
  const close = () => {
    setOpen(false);
    onNavigate?.();
  };
  const label = badge ? `お知らせと承認（${badge.spoken}）` : "お知らせと承認";

  const trigger = (
    <button
      type="button"
      aria-label={label}
      data-testid="notification-bell"
      className={cn(
        "relative flex shrink-0 items-center justify-center text-sidebar-foreground/70 outline-none transition-colors",
        "focus-visible:ring-2 focus-visible:ring-sidebar-ring hover:bg-sidebar-accent hover:text-sidebar-foreground",
        variant === "default" && "size-10 rounded-[12px] bg-card ring-1 ring-sidebar-border",
        variant === "rail" && "mx-auto size-9 rounded-[10px]",
        variant === "mobile" &&
          "size-12 rounded-xl border border-sidebar-border bg-sidebar-accent/40 active:bg-sidebar-accent",
        open && "bg-sidebar-accent text-sidebar-foreground",
      )}
    >
      <Bell className={variant === "mobile" ? "size-5" : "size-[18px]"} aria-hidden />
      {badge ? (
        <span
          aria-hidden
          className={cn(
            "absolute inline-flex items-center justify-center rounded-full bg-[var(--season-autumn)] font-semibold leading-none text-white tabular-nums ring-2 ring-sidebar",
            variant === "rail"
              ? "-right-0.5 -top-0.5 size-2.5 text-[0px]"
              : "-right-1.5 -top-1.5 h-[18px] min-w-[18px] px-1 text-[10.5px]",
          )}
        >
          {variant === "rail" ? "" : badge.text}
        </span>
      ) : null}
    </button>
  );

  return (
    <Popover open={open} onOpenChange={setOpen}>
      {variant === "rail" ? (
        <Tooltip>
          <TooltipTrigger asChild>
            <PopoverTrigger asChild>{trigger}</PopoverTrigger>
          </TooltipTrigger>
          <TooltipContent side="right">{label}</TooltipContent>
        </Tooltip>
      ) : (
        <PopoverTrigger asChild>{trigger}</PopoverTrigger>
      )}
      <PopoverContent
        align={variant === "rail" ? "start" : "end"}
        side={variant === "rail" ? "right" : "bottom"}
        className="w-[340px] p-0"
        data-testid="notification-panel"
      >
        <section aria-labelledby="bell-pending" className="p-2">
          <h2
            id="bell-pending"
            className="px-2 pb-1 pt-1.5 text-[12px] font-medium text-muted-foreground"
          >
            判断待ち
          </h2>
          {workflowPending === 0 && storePending === 0 && !approvals?.more ? (
            <p className="px-2 py-3 text-[13px] text-muted-foreground">判断を待っているものはありません。</p>
          ) : (
            <ul className="flex flex-col gap-0.5">
              {workflowPending > 0 || approvals?.more ? (
                <li>
                  <Link
                    href="/approvals"
                    onClick={close}
                    className="flex items-center gap-3 rounded-md px-2 py-2 text-[13px] outline-none hover:bg-accent focus-visible:ring-2 focus-visible:ring-ring"
                  >
                    <span className="min-w-0 flex-1">ワークフローの承認</span>
                    <span className="text-[13px] tabular-nums text-muted-foreground">
                      {approvals?.more ? `${approvals.count}+` : workflowPending} 件
                    </span>
                  </Link>
                </li>
              ) : null}
              {storePending > 0 && inbox && inbox.length > 0 ? (
                <>
                  {inbox.slice(0, INBOX_LIMIT).map((r) => (
                    <li key={r.id}>
                      <Link
                        href="/approvals?tab=store"
                        onClick={close}
                        data-testid="bell-store-request"
                        className="flex flex-col rounded-md px-2 py-2 text-[13px] outline-none hover:bg-accent focus-visible:ring-2 focus-visible:ring-ring"
                      >
                        <span className="truncate">「{r.app_name}」の導入の申請</span>
                        <span className="truncate text-[12px] text-muted-foreground">
                          {userLabel(r.requested_by)} · {relativeTime(r.created_at, Date.now())}
                        </span>
                      </Link>
                    </li>
                  ))}
                  {inbox.length > INBOX_LIMIT ? (
                    <li>
                      <Link
                        href="/approvals?tab=store"
                        onClick={close}
                        className="block rounded-md px-2 py-1.5 text-[12.5px] text-muted-foreground outline-none hover:bg-accent hover:text-foreground focus-visible:ring-2 focus-visible:ring-ring"
                      >
                        ほか {inbox.length - INBOX_LIMIT} 件の申請
                      </Link>
                    </li>
                  ) : null}
                </>
              ) : storePending > 0 ? (
                <li>
                  <Link
                    href="/approvals?tab=store"
                    onClick={close}
                    className="flex items-center gap-3 rounded-md px-2 py-2 text-[13px] outline-none hover:bg-accent focus-visible:ring-2 focus-visible:ring-ring"
                  >
                    <span className="min-w-0 flex-1">ストアの導入の申請</span>
                    <span className="text-[13px] tabular-nums text-muted-foreground">{storePending} 件</span>
                  </Link>
                </li>
              ) : null}
            </ul>
          )}
        </section>
        <div className="mx-3 border-t" aria-hidden />
        <section aria-labelledby="bell-notices" className="p-2">
          <h2
            id="bell-notices"
            className="px-2 pb-1 pt-1.5 text-[12px] font-medium text-muted-foreground"
          >
            お知らせ
          </h2>
          {noticeError ? (
            <p className="px-2 py-3 text-[13px] text-muted-foreground">お知らせを読み込めませんでした。</p>
          ) : notices === null ? (
            <div className="flex flex-col gap-2 px-2 py-2" aria-hidden>
              <div className="h-4 w-4/5 animate-pulse rounded bg-muted" />
              <div className="h-4 w-3/5 animate-pulse rounded bg-muted" />
            </div>
          ) : notices.length === 0 ? (
            <p className="px-2 py-3 text-[13px] text-muted-foreground">新しいお知らせはありません。</p>
          ) : (
            <ul className="flex flex-col gap-0.5">
              {notices.map((r) => (
                <li key={r.id}>
                  <Link
                    href={r.status === "approved" ? "/apps" : "/store?kind=apps"}
                    onClick={close}
                    className="block rounded-md px-2 py-2 outline-none hover:bg-accent focus-visible:ring-2 focus-visible:ring-ring"
                  >
                    <span className="block min-w-0">
                      <span
                        className={cn(
                          "block text-[13px] leading-snug",
                          !r.seen && r.status !== "pending" ? "font-medium text-foreground" : "text-foreground/80",
                        )}
                      >
                        {!r.seen && r.status !== "pending" ? <span className="sr-only">未読: </span> : null}
                        {noticeText(r)}
                      </span>
                      {r.decision_comment ? (
                        <span className="mt-0.5 block truncate text-[12px] text-muted-foreground">
                          {r.decision_comment}
                        </span>
                      ) : null}
                      <span className="mt-0.5 block text-[11.5px] text-muted-foreground">
                        {relativeTime(r.decided_at ?? r.created_at, Date.now())}
                      </span>
                    </span>
                  </Link>
                </li>
              ))}
            </ul>
          )}
        </section>
        <div className="border-t p-1.5">
          <Link
            href="/approvals"
            onClick={close}
            className="flex h-9 items-center justify-center rounded-md text-[13px] font-medium text-foreground outline-none hover:bg-accent focus-visible:ring-2 focus-visible:ring-ring"
          >
            承認をすべて見る
          </Link>
        </div>
      </PopoverContent>
    </Popover>
  );
}
