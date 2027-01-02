"use client";

import * as React from "react";
import { Loader2, MonitorCheck } from "lucide-react";

import { answerDeviceLogin, fetchPendingDeviceLogin, type PendingDeviceLogin } from "@/lib/device-login";
import { BrandLogo } from "@/components/shell/brand-logo";
import { Button } from "@/components/ui/button";

type View =
  | { kind: "loading" }
  | { kind: "ask"; pending: PendingDeviceLogin }
  | { kind: "sent"; approved: boolean }
  | { kind: "expired" }
  | { kind: "error"; message: string };

const failed = (e: unknown): View => ({ kind: "error", message: e instanceof Error ? e.message : String(e) });

/// Shiki Desktop のログインの最後の画面。本人が PC の登録を認めるまで、何も登録しない
/// （docs/auth/desktop-device-protocol.md §3）。返事をしたら、アプリの待ち受け（127.0.0.1）へ移る。
export default function DeviceLoginPage() {
  const [view, setView] = React.useState<View>({ kind: "loading" });
  const [busy, setBusy] = React.useState<"approve" | "deny" | null>(null);

  React.useEffect(() => {
    let active = true;
    fetchPendingDeviceLogin()
      .then((pending) => active && setView(pending ? { kind: "ask", pending } : { kind: "expired" }))
      .catch((e: unknown) => active && setView(failed(e)));
    return () => {
      active = false;
    };
  }, []);

  const answer = async (pending: PendingDeviceLogin, approve: boolean) => {
    setBusy(approve ? "approve" : "deny");
    try {
      const url = await answerDeviceLogin(pending.confirm_token, approve);
      if (!url) {
        setView({ kind: "expired" });
        return;
      }
      setView({ kind: "sent", approved: approve });
      // コードの付いた URL を履歴に残さない。
      window.location.replace(url);
    } catch (e) {
      setView(failed(e));
    } finally {
      setBusy(null);
    }
  };

  return (
    <div className="flex min-h-dvh items-center justify-center bg-background px-4">
      <div className="w-full max-w-sm">
        <div className="mb-8 flex flex-col items-center text-center">
          <BrandLogo size="lg" />
        </div>
        {view.kind === "loading" ? (
          <div role="status" className="flex h-9 items-center justify-center gap-2 text-sm text-muted-foreground">
            <Loader2 className="size-4 animate-spin" aria-hidden />
            読み込み中…
          </div>
        ) : (
          <div className="rounded-2xl border border-border bg-card p-6 shadow-sm">
            {view.kind === "ask" ? (
              <>
                <h1 className="text-center text-lg font-semibold tracking-tight">この PC を登録しますか？</h1>
                <div className="mt-5 flex items-center gap-3 rounded-xl border px-4 py-3">
                  <MonitorCheck className="size-5 shrink-0 text-muted-foreground" aria-hidden />
                  <div className="min-w-0">
                    <div className="truncate text-sm font-medium">{view.pending.device_name}</div>
                    <div className="text-xs text-muted-foreground">
                      {view.pending.platform === "macos" ? "macOS" : "Windows"}
                    </div>
                  </div>
                </div>
                <p className="mt-4 text-[13px] leading-relaxed text-muted-foreground">
                  <span className="break-all font-medium text-foreground">{view.pending.user}</span>{" "}
                  として、この PC の Shiki Desktop を使えるようにします。
                </p>
                <p className="mt-2 text-[13px] leading-relaxed text-muted-foreground">
                  自分で Shiki Desktop からログインを始めていないときは、「やめる」を押してください。
                </p>
                <div className="mt-6 flex flex-col gap-2">
                  <Button onClick={() => void answer(view.pending, true)} disabled={busy !== null}>
                    {busy === "approve" ? <Loader2 className="animate-spin" aria-hidden /> : null}
                    この PC を登録する
                  </Button>
                  <Button variant="ghost" onClick={() => void answer(view.pending, false)} disabled={busy !== null}>
                    {busy === "deny" ? <Loader2 className="animate-spin" aria-hidden /> : null}
                    やめる
                  </Button>
                </div>
              </>
            ) : (
              <Notice view={view} />
            )}
          </div>
        )}
      </div>
    </div>
  );
}

function Notice({ view }: { view: Exclude<View, { kind: "loading" | "ask" }> }) {
  const [title, body] =
    view.kind === "sent"
      ? [view.approved ? "Shiki Desktop に戻ってください" : "登録をやめました", "この画面は閉じてかまいません。"]
      : view.kind === "expired"
        ? ["この画面は使えません", "期限が切れたか、もう返事をしています。Shiki Desktop からログインをやり直してください。"]
        : ["登録を続けられません", `${view.message}。Shiki Desktop からログインをやり直してください。`];
  return (
    <div role={view.kind === "sent" ? "status" : "alert"} className="text-center">
      <h1 className="text-lg font-semibold tracking-tight">{title}</h1>
      <p className="mt-3 text-[13px] leading-relaxed text-muted-foreground">{body}</p>
    </div>
  );
}
