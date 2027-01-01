"use client";

import * as React from "react";
import Link from "next/link";
import { CircleAlert, Loader2, Users } from "lucide-react";

import { formatThreadTime, groupThreadsByDate, type SharedThread } from "@/lib/chat-api";
import { cn } from "@/lib/utils";
import { Button } from "@/components/ui/button";
import { useInfiniteSentinel } from "@/hooks/use-infinite-list";
import { useSharedThreads } from "@/hooks/use-shared-threads";
import { GroupLabel, HistorySkeleton } from "./sidebar-history-parts";

/// 自分の権限の表示。コメントの機能はまだ無く、できることは閲覧と同じなので「閲覧」と出す。
function roleLabel(role: SharedThread["myRole"]): string {
  return role === "editor" ? "編集" : "閲覧";
}

/// 共有された会話 1 行（題名／持ち主・自分の権限／更新日時）。
///
/// 持ち主だけができる操作（名前の変更・ピン留め・共有・削除）はここには出さない。文書の横で始めた会話も、相手がその
/// 文書を見られるとは限らないので、いつも会話の画面で開く。
function SharedThreadRow({
  thread,
  active,
  onNavigate,
}: {
  thread: SharedThread;
  active: boolean;
  onNavigate?: () => void;
}) {
  const detail = [thread.ownerName, roleLabel(thread.myRole)].filter(Boolean).join("・");
  return (
    <li>
      <Link
        href={`/c/${thread.id}`}
        onClick={() => onNavigate?.()}
        aria-current={active ? "page" : undefined}
        title={`${thread.title}（${detail}）`}
        className={cn(
          "flex h-12 items-center gap-2 rounded-[9px] pl-2.5 pr-2 text-[13px] outline-none transition-colors",
          "focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-sidebar-ring",
          "max-md:h-14 max-md:gap-3 max-md:rounded-[10px] max-md:px-3 max-md:text-[15px]",
          active
            ? "bg-sidebar-accent font-medium text-sidebar-foreground"
            : "text-sidebar-foreground/75 hover:bg-sidebar-accent/60 hover:text-sidebar-foreground active:bg-sidebar-accent/60",
        )}
      >
        <span className="min-w-0 flex-1">
          <span className="block truncate">{thread.title}</span>
          {/* 権限は名前が長くても切らない。 */}
          <span className="flex text-[11px] font-normal text-sidebar-foreground/60 max-md:text-xs">
            {thread.ownerName ? (
              <>
                <span className="truncate">{thread.ownerName}</span>
                <span className="shrink-0">・</span>
              </>
            ) : null}
            <span className="shrink-0">{roleLabel(thread.myRole)}</span>
          </span>
        </span>
        <time
          dateTime={thread.updatedAt}
          className="shrink-0 text-[11px] font-normal tabular-nums text-sidebar-foreground/40 max-md:text-xs"
        >
          {formatThreadTime(thread.updatedAt)}
        </time>
      </Link>
    </li>
  );
}

/// 一覧の代わり・末尾に出す知らせ（失敗・まだ見つかっていない）と、続ける操作。
function Notice({
  alert = false,
  message,
  action,
  busy = false,
  onAction,
}: {
  alert?: boolean;
  message: string;
  action: string;
  busy?: boolean;
  onAction: () => void;
}) {
  return (
    <div
      role={alert ? "alert" : undefined}
      className="flex flex-col items-center gap-2 px-3 py-6 text-center"
    >
      {alert ? <CircleAlert className="size-5 text-destructive" aria-hidden /> : null}
      <p className="text-xs leading-relaxed text-sidebar-foreground/70 max-md:text-sm">{message}</p>
      <Button variant="outline" size="sm" onClick={onAction} disabled={busy}>
        {busy ? <Loader2 className="size-4 animate-spin" aria-hidden /> : null}
        {action}
      </Button>
    </div>
  );
}

/// 自分に共有された会話の一覧（履歴の種類「共有」・#649）。
///
/// 直前の読み込みで 1 件も見つからないまま続きだけがあるときは、背後で読み続けずに「さらに読み込む」を出す
/// （ドライブの「共有済み」と同じ）。
export function SharedThreads(props: { activeId: string | null; onNavigate?: () => void }) {
  // 「最新の一覧にする」は部品ごと作り直す（読みかけの続きの結果が、新しい一覧に混ざらない）。
  const [generation, setGeneration] = React.useState(0);
  return <SharedThreadsList key={generation} {...props} onReload={() => setGeneration((n) => n + 1)} />;
}

function SharedThreadsList({
  activeId,
  onNavigate,
  onReload,
}: {
  activeId: string | null;
  onNavigate?: () => void;
  onReload: () => void;
}) {
  const list = useSharedThreads();
  const sentinelRef = useInfiniteSentinel(
    list.loadMore,
    list.hasMore && !list.loading && !list.error && !list.stalled,
    list.loadingMore ? undefined : list.threads.length,
  );

  if (list.loading) return <HistorySkeleton />;
  if (list.threads.length === 0 && !list.error && !list.hasMore) {
    return (
      <div className="flex flex-col items-center gap-2 px-3 py-7 text-center">
        <Users className="size-5 text-sidebar-foreground/35" aria-hidden />
        <p className="text-xs leading-relaxed text-sidebar-foreground/45 max-md:text-sm">
          共有された会話はありません。
        </p>
      </div>
    );
  }
  return (
    <>
      {/* 取り直しの失敗は、長い一覧の下に隠れないように先頭に出す。 */}
      {list.error === "first" ? (
        <Notice
          alert
          message={
            list.threads.length === 0
              ? "共有された会話を読み込めませんでした。"
              : "一覧を更新できませんでした。"
          }
          action="もう一度読み込む"
          onAction={list.retry}
        />
      ) : null}
      {list.outdated && list.error !== "first" ? (
        <Notice
          message="新しい共有や外された共有が、反映されていないことがあります。"
          action="最新の一覧にする"
          onAction={onReload}
        />
      ) : null}
      {groupThreadsByDate(list.threads).map((group) => (
        <div key={group.label} className="mb-1">
          <GroupLabel>{group.label}</GroupLabel>
          <ul className="flex flex-col gap-0.5">
            {group.threads.map((t) => (
              <SharedThreadRow
                key={t.id}
                thread={t}
                active={t.id === activeId}
                onNavigate={onNavigate}
              />
            ))}
          </ul>
        </div>
      ))}
      {list.error === "more" ? (
        <Notice
          alert
          message="続きを読み込めませんでした。"
          action="もう一度読み込む"
          busy={list.loadingMore}
          onAction={list.retry}
        />
      ) : list.stalled ? (
        <Notice
          message={list.threads.length === 0 ? "まだ見つかっていません。" : "続きはまだ見つかっていません。"}
          action="さらに読み込む"
          busy={list.loadingMore}
          onAction={list.loadMore}
        />
      ) : list.hasMore ? (
        <div ref={sentinelRef} className="flex h-8 items-center justify-center" aria-hidden>
          {list.loadingMore ? (
            <Loader2 className="size-3.5 animate-spin text-sidebar-foreground/40" />
          ) : null}
        </div>
      ) : null}
    </>
  );
}
