"use client";

/// 承認の受信箱の「ストアの申請」（#1482）。
///
/// - 判断待ち: 自分が持ち主のアプリへの導入の申請。承認は、使う権限を確かめて同意するインストールそのもの
///   （チェックした権限だけを付与する）。見送りは理由を添えて返せる。
/// - 自分の申請: 出した申請の状態と、判断を待っている申請の取り下げ。
///
/// 判断の正はサーバ（押したら一覧を読み直して描き直す・PIT-57）。

import * as React from "react";
import { Loader2 } from "lucide-react";
import Link from "next/link";

import { userLabel, useRefNames } from "@/components/approvals/approval-values";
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
import { relativeTime } from "@/lib/format";
import { InstallConsentExtras } from "@/components/miniapp/install-consent-extras";
import { fetchManifest } from "@/lib/miniapp-b1-api";
import { scopeLabel } from "@/lib/workflow-scopes";
import {
  STORE_REQUESTS_CHANGED_EVENT,
  decideInstallRequest,
  listInstallRequests,
  withdrawInstallRequest,
  type AppInstallRequest,
} from "@/lib/store-api";

const MAX_COMMENT = 1000;

const STATUS_LABEL: Record<AppInstallRequest["status"], string> = {
  pending: "判断待ち",
  approved: "承認済み",
  rejected: "見送り",
  withdrawn: "取り下げ済み",
};

export function StoreRequests() {
  const [inbox, setInbox] = React.useState<AppInstallRequest[] | null>(null);
  const [mine, setMine] = React.useState<AppInstallRequest[] | null>(null);
  const [error, setError] = React.useState(false);
  const [deciding, setDeciding] = React.useState<{ req: AppInstallRequest; mode: "approve" | "reject" } | null>(null);

  const load = React.useCallback(async () => {
    try {
      const [a, b] = await Promise.all([listInstallRequests("inbox"), listInstallRequests("mine")]);
      setInbox(a);
      setMine(b);
      setError(false);
    } catch {
      setError(true);
      setInbox((p) => p ?? []);
      setMine((p) => p ?? []);
    }
  }, []);

  React.useEffect(() => {
    void load();
    window.addEventListener("focus", load);
    window.addEventListener(STORE_REQUESTS_CHANGED_EVENT, load);
    return () => {
      window.removeEventListener("focus", load);
      window.removeEventListener(STORE_REQUESTS_CHANGED_EVENT, load);
    };
  }, [load]);

  const ids = React.useMemo(
    () => [...new Set([...(inbox ?? []), ...(mine ?? [])].flatMap((r) => [r.requested_by, r.decided_by ?? ""]))].filter(Boolean).sort(),
    [inbox, mine],
  );
  useRefNames(ids, []);

  if (inbox === null || mine === null) {
    return (
      <div className="flex items-center justify-center gap-2 py-16 text-sm text-muted-foreground">
        <Loader2 className="size-4 animate-spin" aria-hidden />
        読み込み中…
      </div>
    );
  }

  return (
    <div className="flex flex-col gap-10" data-testid="store-requests">
      {error ? (
        <p role="alert" className="flex flex-wrap items-center gap-3 border-y py-3 text-sm">
          ストアの申請を読み込めませんでした。
          <Button variant="outline" size="sm" onClick={() => void load()}>
            再読み込み
          </Button>
        </p>
      ) : null}
      <section aria-labelledby="store-inbox">
        <h2 id="store-inbox" className="mb-3 text-[15px] font-semibold">
          判断待ち
          {inbox.length > 0 ? <span className="ml-2 font-normal tabular-nums text-muted-foreground">{inbox.length}</span> : null}
        </h2>
        {inbox.length === 0 ? (
          <p className="border-y py-6 text-sm text-muted-foreground">
            判断待ちの申請はありません。
          </p>
        ) : (
          <ul className="divide-y border-y" aria-label="判断待ちの申請" data-testid="store-inbox">
            {inbox.map((r) => (
              <li key={r.id} className="flex flex-col gap-2 py-3 sm:flex-row sm:items-start sm:gap-6" data-testid="store-request-item">
                <div className="min-w-0 flex-1">
                  <p className="text-sm font-medium">
                    {r.app_name} <span className="font-normal text-muted-foreground">v{r.app_version}</span>
                  </p>
                  <p className="mt-0.5 text-[13px] text-muted-foreground">
                    {userLabel(r.requested_by)} · {relativeTime(r.created_at, Date.now())}
                  </p>
                  {r.reason ? (
                    <p className="mt-1.5 whitespace-pre-wrap break-words text-[13px] text-foreground/85">{r.reason}</p>
                  ) : null}
                </div>
                <div className="flex shrink-0 gap-2">
                  <Button size="sm" variant="ghost" onClick={() => setDeciding({ req: r, mode: "reject" })}>
                    見送る
                  </Button>
                  <Button size="sm" onClick={() => setDeciding({ req: r, mode: "approve" })} data-testid="store-request-approve">
                    確認して承認
                  </Button>
                </div>
              </li>
            ))}
          </ul>
        )}
      </section>

      <section aria-labelledby="store-mine">
        <h2 id="store-mine" className="mb-3 text-[15px] font-semibold">
          自分の申請
        </h2>
        {mine.length === 0 ? (
          <p className="border-y py-6 text-sm text-muted-foreground">
            申請はまだありません。
            <Link href="/store?kind=apps" className="ml-1 text-foreground underline underline-offset-4 hover:no-underline">
              ストアのアプリ
            </Link>
          </p>
        ) : (
          <ul className="divide-y border-y" aria-label="自分の申請">
            {mine.map((r) => (
              <MineRow key={r.id} r={r} />
            ))}
          </ul>
        )}
      </section>

      <DecideDialog state={deciding} onClose={() => setDeciding(null)} onDone={() => void load()} />
    </div>
  );
}

function MineRow({ r }: { r: AppInstallRequest }) {
  const [busy, setBusy] = React.useState(false);
  const withdraw = async () => {
    setBusy(true);
    try {
      await withdrawInstallRequest(r.id);
      toast({ title: `「${r.app_name}」の申請を取り下げました` });
    } catch (e) {
      toast({ variant: "destructive", title: "取り下げられませんでした", description: e instanceof Error ? e.message : String(e) });
    } finally {
      setBusy(false);
    }
  };
  const when = relativeTime(r.decided_at ?? r.created_at, Date.now());
  const who = r.decided_by ? `${userLabel(r.decided_by)} · ` : "";
  return (
    <li className="flex items-start gap-6 py-3">
      <div className="min-w-0 flex-1">
        <p className="text-sm font-medium">
          {r.app_name} <span className="font-normal text-muted-foreground">v{r.app_version}</span>
        </p>
        <p className="mt-0.5 text-[13px] text-muted-foreground">
          {r.status === "pending" ? `${when}に申請` : `${who}${when}`}
        </p>
        {r.decision_comment ? <p className="mt-1.5 break-words text-[13px] text-foreground/85">{r.decision_comment}</p> : null}
      </div>
      <div className="flex shrink-0 items-center gap-3">
        <span className={r.status === "approved" ? "text-[13px] text-foreground" : "text-[13px] text-muted-foreground"}>
          {STATUS_LABEL[r.status]}
        </span>
        {r.status === "pending" ? (
          <Button size="sm" variant="ghost" onClick={() => void withdraw()} disabled={busy}>
            {busy ? <Loader2 className="size-4 animate-spin" aria-hidden /> : null}
            取り下げ
          </Button>
        ) : null}
      </div>
    </li>
  );
}

/// 承認（権限に同意してインストール）と見送り（理由を添える）のダイアログ。
function DecideDialog({
  state,
  onClose,
  onDone,
}: {
  state: { req: AppInstallRequest; mode: "approve" | "reject" } | null;
  onClose: () => void;
  onDone: () => void;
}) {
  const contentRef = React.useRef<HTMLDivElement>(null);
  const [shown, setShown] = React.useState(state);
  const [comment, setComment] = React.useState("");
  const [scopes, setScopes] = React.useState<string[] | null>(null);
  const [granted, setGranted] = React.useState<Set<string>>(new Set());
  // 申請した版のテーブルとコードの有無（同意の画面の下に、渡る ID とレコードを追加するだけの部署・グループを出す）。
  const [extras, setExtras] = React.useState<{ tables: string[]; runsCode: boolean }>({ tables: [], runsCode: false });
  const [submitters, setSubmitters] = React.useState<string[]>([]);
  const [manifestError, setManifestError] = React.useState(false);
  const [sending, setSending] = React.useState(false);

  React.useEffect(() => {
    if (!state) return;
    setShown(state);
    setComment("");
    setScopes(null);
    setExtras({ tables: [], runsCode: false });
    setSubmitters([]);
    setManifestError(false);
    if (state.mode !== "approve") return;
    let alive = true;
    // 申請した版のマニフェスト（要求する権限・テーブル）を、申請が指す成果物の版で読む（最新の版に取り違えない）。
    fetchManifest(state.req.app_id, state.req.artifact_version)
      .then((m) => {
        if (!alive) return;
        const req = m.requested_scopes ?? [];
        setScopes(req);
        setGranted(new Set(req));
        setExtras({ tables: (m.tables ?? []).map((t) => t.name), runsCode: Boolean(m.frontend || m.server) });
      })
      .catch(() => alive && setManifestError(true));
    return () => {
      alive = false;
    };
  }, [state]);

  const send = async () => {
    if (!shown) return;
    setSending(true);
    try {
      if (shown.mode === "approve") {
        await decideInstallRequest(shown.req.id, {
          decision: "approve",
          comment: comment.trim(),
          granted_scopes: [...granted],
          submitter_roles: submitters,
        });
        toast({ title: `「${shown.req.app_name}」を組織に入れました`, description: "申請した人にお知らせします。" });
      } else {
        await decideInstallRequest(shown.req.id, { decision: "reject", comment: comment.trim() });
        toast({ title: "申請を見送りました", description: "申請した人にお知らせします。" });
      }
      onClose();
      onDone();
    } catch (e) {
      toast({ variant: "destructive", title: "判断を送れませんでした", description: e instanceof Error ? e.message : String(e) });
      onDone();
    } finally {
      setSending(false);
    }
  };

  const approving = shown?.mode === "approve";
  return (
    <Dialog open={state !== null} onOpenChange={(o) => !o && onClose()}>
      {/* 承認では権限の一覧を開いてから読み込むので、ひとことの欄に先に入らないよう、開いたときは枠そのものに置く。 */}
      <DialogContent
        className="max-h-[calc(100dvh-2rem)] max-w-md overflow-y-auto"
        ref={contentRef}
        onOpenAutoFocus={(e) => {
          if (!approving) return;
          e.preventDefault();
          contentRef.current?.focus();
        }}
      >
        <DialogHeader>
          <DialogTitle>
            {approving ? "導入を承認する" : "申請を見送る"}
            <span className="mt-1 block break-all font-mono text-[12.5px] font-normal text-muted-foreground">
              {shown?.req.app_name} v{shown?.req.app_version}
            </span>
          </DialogTitle>
          <DialogDescription>
            {approving
              ? "このアプリが要求する権限を確かめてください。チェックした権限だけを付与して、組織にインストールします。"
              : "見送る理由を添えると、申請した人に伝わります。"}
          </DialogDescription>
        </DialogHeader>
        {approving ? (
          manifestError ? (
            <p role="alert" className="text-sm text-destructive">
              要求する権限を読めませんでした。閉じて、もう一度お試しください。
            </p>
          ) : scopes === null ? (
            <div className="flex items-center gap-2 py-4 text-sm text-muted-foreground">
              <Loader2 className="size-4 animate-spin" aria-hidden />
              権限を読み込み中…
            </div>
          ) : scopes.length === 0 ? (
            <p className="text-sm text-muted-foreground">このアプリが要求する権限はありません。</p>
          ) : (
            <ul className="max-h-[min(18rem,45dvh)] divide-y overflow-y-auto overscroll-y-contain rounded-lg border">
              {scopes.map((sc) => (
                <li key={sc}>
                  <label className="flex min-h-11 cursor-pointer items-center gap-3 px-3 py-2 transition-colors hover:bg-accent/50">
                    <input
                      type="checkbox"
                      className="size-4 shrink-0 accent-primary"
                      checked={granted.has(sc)}
                      onChange={(e) => {
                        const next = new Set(granted);
                        if (e.target.checked) next.add(sc);
                        else next.delete(sc);
                        setGranted(next);
                      }}
                    />
                    <span className="min-w-0">
                      <span className="block text-sm">{scopeLabel(sc)}</span>
                      <span className="block break-all font-mono text-[11px] text-muted-foreground">{sc}</span>
                    </span>
                  </label>
                </li>
              ))}
            </ul>
          )
        ) : null}
        {approving && scopes !== null && !manifestError ? (
          <InstallConsentExtras
            requested={scopes}
            runsCode={extras.runsCode}
            tables={extras.tables}
            submitters={submitters}
            onSubmittersChange={setSubmitters}
          />
        ) : null}
        <label className="block space-y-1.5">
          <span className="text-[13px] font-medium">{approving ? "ひとこと（任意）" : "見送る理由（任意）"}</span>
          <Textarea value={comment} onChange={(e) => setComment(e.target.value.slice(0, MAX_COMMENT))} rows={3} />
        </label>
        <DialogFooter>
          <Button variant="outline" onClick={onClose}>
            キャンセル
          </Button>
          <Button
            variant={approving ? "default" : "destructive"}
            onClick={() => void send()}
            disabled={sending || (approving && (scopes === null || manifestError))}
            data-testid="store-request-decide"
          >
            {sending ? <Loader2 className="size-4 animate-spin" aria-hidden /> : null}
            {approving ? "同意してインストール" : "見送る"}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
