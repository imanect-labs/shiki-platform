"use client";

/// サイドバーのベル（#1482）。承認の受信箱への入口と、ストアの申請の結果のお知らせ。
///
/// - 件数のバッジ = ワークフローの承認待ち＋判断できるストアの申請＋見ていない申請の結果。
/// - 開くと「あなたの判断待ち」（承認・ストアの申請 → 承認の受信箱の該当タブ）と「お知らせ」（自分の申請の結果）。
///   開いたら申請の結果を見たことにする（バッジから外す）。
/// - 「承認をすべて見る」で /approvals へ。承認の受信箱そのものの入口はここに集める（サイドバーの行は無い）。

import * as React from "react";
import Link from "next/link";
import { Bell, CheckCircle2, ClipboardCheck, Store, XCircle } from "lucide-react";

import { cn } from "@/lib/utils";
import { relativeTime } from "@/lib/format";
import { Popover, PopoverContent, PopoverTrigger } from "@/components/ui/popover";
import { Tooltip, TooltipContent, TooltipTrigger } from "@/components/ui/tooltip";
import { useApprovalCount, type ApprovalCount } from "@/hooks/use-approval-count";
import { useStoreRequestCounts } from "@/hooks/use-store-request-counts";
import {
  listInstallRequests,
  markInstallRequestsSeen,
  type AppInstallRequest,
  type InstallRequestCounts,
} from "@/lib/store-api";

/// お知らせに出す件数の上限（新しい順）。
const NOTICE_LIMIT = 5;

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

  React.useEffect(() => {
    if (!open) return;
    let alive = true;
    setNoticeError(false);
    listInstallRequests("mine")
      .then((items) => {
        if (!alive) return;
        setNotices(items.filter((r) => r.status !== "withdrawn").slice(0, NOTICE_LIMIT));
        // 開いて見たので、結果をバッジから外す（失敗しても次に開いたときに外す）。
        if (items.some((r) => !r.seen && (r.status === "approved" || r.status === "rejected"))) {
          markInstallRequestsSeen().catch(() => undefined);
        }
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
            className="px-2 pb-1 pt-1.5 text-[11px] font-semibold tracking-[0.06em] text-muted-foreground"
          >
            あなたの判断待ち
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
                    className="flex items-center gap-3 rounded-md px-2 py-2 text-[13.5px] outline-none hover:bg-accent focus-visible:ring-2 focus-visible:ring-ring"
                  >
                    <span className="flex size-8 items-center justify-center rounded-lg bg-[color-mix(in_oklab,var(--season-summer)_14%,transparent)] text-[var(--season-summer)]">
                      <ClipboardCheck className="size-4" aria-hidden />
                    </span>
                    <span className="min-w-0 flex-1">ワークフローの承認</span>
                    <span className="text-[13px] font-semibold tabular-nums">
                      {approvals?.more ? `${approvals.count}+` : workflowPending} 件
                    </span>
                  </Link>
                </li>
              ) : null}
              {storePending > 0 ? (
                <li>
                  <Link
                    href="/approvals?tab=store"
                    onClick={close}
                    className="flex items-center gap-3 rounded-md px-2 py-2 text-[13.5px] outline-none hover:bg-accent focus-visible:ring-2 focus-visible:ring-ring"
                  >
                    <span className="flex size-8 items-center justify-center rounded-lg bg-[color-mix(in_oklab,var(--season-autumn)_14%,transparent)] text-[var(--season-autumn)]">
                      <Store className="size-4" aria-hidden />
                    </span>
                    <span className="min-w-0 flex-1">ストアの導入の申請</span>
                    <span className="text-[13px] font-semibold tabular-nums">{storePending} 件</span>
                  </Link>
                </li>
              ) : null}
            </ul>
          )}
        </section>
        <div className="shiki-dash-top mx-3" aria-hidden />
        <section aria-labelledby="bell-notices" className="p-2">
          <h2
            id="bell-notices"
            className="px-2 pb-1 pt-1.5 text-[11px] font-semibold tracking-[0.06em] text-muted-foreground"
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
                    className="flex gap-3 rounded-md px-2 py-2 outline-none hover:bg-accent focus-visible:ring-2 focus-visible:ring-ring"
                  >
                    {r.status === "approved" ? (
                      <CheckCircle2 className="mt-0.5 size-4 shrink-0 text-[var(--season-summer)]" aria-hidden />
                    ) : r.status === "rejected" ? (
                      <XCircle className="mt-0.5 size-4 shrink-0 text-muted-foreground" aria-hidden />
                    ) : (
                      <Store className="mt-0.5 size-4 shrink-0 text-muted-foreground" aria-hidden />
                    )}
                    <span className="min-w-0 flex-1">
                      <span className="block text-[13px] leading-snug">{noticeText(r)}</span>
                      {r.decision_comment ? (
                        <span className="mt-0.5 block truncate text-[12px] text-muted-foreground">
                          {r.decision_comment}
                        </span>
                      ) : null}
                      <span className="mt-0.5 block text-[11.5px] text-muted-foreground">
                        {relativeTime(r.decided_at ?? r.created_at, Date.now())}
                      </span>
                    </span>
                    {!r.seen && r.status !== "pending" ? (
                      <span className="mt-1.5 size-2 shrink-0 rounded-full bg-[var(--season-autumn)]">
                        <span className="sr-only">未読</span>
                      </span>
                    ) : null}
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
