"use client";

/// 「Webhook を受けたとき」のきっかけの欄（engine.md §5.7.2・§5.7.8）。
///
/// - URL を発行すると、返った受け口の id をきっかけの `scope.webhook` に書く（次の保存で版に入る・ir.md §6.5）。
/// - 鍵（`whsec_…`）を見せるのは発行と作り直しの応答の 1 回だけ。一覧からは読めない。
/// - 作り直しは鍵（前の鍵を 24 時間受け付けるか、すぐ無効にするか）と URL（前の URL はすぐ使えない）。
/// - 署名の付け方の例（curl・Node.js）と、最近の受信（直近 50 件・本文は出さない）を出す。
/// - 受けない環境（`available` が偽）と、管理者が止めているテナント（`tenant_enabled` が偽）は理由を出して発行させない。

import * as React from "react";
import { AlertCircle, Check, ChevronRight, Copy, KeyRound, Loader2, RefreshCw } from "lucide-react";

import { Button } from "@/components/ui/button";
import { DateTime } from "@/components/ui/date-time";
import { SegmentedControl } from "@/components/ui/segmented-control";
import { Skeleton } from "@/components/ui/skeleton";
import { toast } from "@/components/ui/use-toast";
import { CodeBlock } from "@/components/prompt-kit/code-block";
import type { Trigger } from "@/generated/workflow-ir";
import { formatBytes } from "@/lib/format";
import {
  issueWebhook,
  listWebhookDeliveries,
  listWebhooks,
  rotateWebhookSecret,
  rotateWebhookUrl,
  type WebhookDelivery,
  type WebhookList,
} from "@/lib/workflow-webhook-api";
import { Field, FieldTextarea } from "./common";
import { curlExample, nodeExample } from "./webhook-examples";

type EventTrigger = Extract<Trigger, { kind: "event" }>;

/// 受信の結果の呼び名（`filtered` と発火の行の `outcome`）。
const OUTCOME_LABELS: Record<string, string> = {
  fired: "起動しました",
  pending: "起動を待っています",
  filtered: "条件に合わず起動しませんでした",
  skipped: "起動を見送りました",
  coalesced: "まとめて起動しました",
  dropped_queue_full: "実行待ちが多く見送りました",
  gave_up: "起動できませんでした",
  suppressed_cycle: "繰り返しを止めました",
  suppressed_depth: "繰り返しを止めました",
};

function webhookIdOf(trigger: EventTrigger): string {
  return (trigger.scope as { webhook?: string } | null)?.webhook ?? "";
}

function message(e: unknown): string {
  return e instanceof Error ? e.message : String(e);
}

/// 値をコピーするボタン（押した後しばらく印を変える）。
function CopyButton({ value, label, testId }: { value: string; label: string; testId?: string }) {
  const [copied, setCopied] = React.useState(false);
  React.useEffect(() => {
    if (!copied) return;
    const t = window.setTimeout(() => setCopied(false), 1500);
    return () => window.clearTimeout(t);
  }, [copied]);
  return (
    <Button
      type="button"
      variant="outline"
      size="sm"
      className="h-8 shrink-0"
      aria-label={label}
      data-testid={testId}
      onClick={() => {
        navigator.clipboard.writeText(value).then(
          () => setCopied(true),
          () => toast({ variant: "destructive", description: "コピーできませんでした" }),
        );
      }}
    >
      {copied ? <Check className="size-3.5" aria-hidden /> : <Copy className="size-3.5" aria-hidden />}
      コピー
    </Button>
  );
}

/// URL の欄の下に出す誤り（保存時の誤りの文言が無いとき）。発行して受け口を指したら、ライブ検証が追いつく前の
/// 「受け口が無い」は古いので出さない。
function fieldError(current: string, found: boolean, unbound: boolean, writable: boolean): string | undefined {
  if (current) return found ? undefined : "この受け口は見つかりません。URL を発行し直してください";
  if (!unbound) return undefined;
  return writable
    ? "URL を発行してください（発行するまで保存できません）"
    : "Webhook が使えるようになるまで、このきっかけでは保存できません";
}

export function WebhookEventFields({
  workflowId,
  trigger,
  onChange,
  error,
  unbound = false,
  otherTriggerHooks,
}: {
  workflowId: string;
  trigger: EventTrigger;
  onChange: (next: Trigger) => void;
  /// 保存時の誤り（受け口が見つからない・ほかのきっかけと同じ受け口など）。
  error?: string;
  /// 保存時に、きっかけがどの受け口も指していないと言われた（サーバーの文言は出さず、ここの言葉で言う）。
  unbound?: boolean;
  /// ほかのきっかけが指している受け口（同じ受け口を 2 つのきっかけで指せない）。
  otherTriggerHooks: string[];
}) {
  const [list, setList] = React.useState<WebhookList | null>(null);
  const [loadError, setLoadError] = React.useState<string | null>(null);
  const [busy, setBusy] = React.useState(false);
  // いま一度だけ見せる鍵（発行・作り直しの応答）。
  const [revealed, setRevealed] = React.useState<{ webhookId: string; secret: string } | null>(null);
  const [confirm, setConfirm] = React.useState<"secret" | "url" | null>(null);
  const [revokePrevious, setRevokePrevious] = React.useState(false);
  // 発行の応答を待つ間に、きっかけ（ほかのきっかけを含む）が編集されることがある。応答は最新の状態に当てる。
  const latest = React.useRef({ trigger, onChange });
  React.useEffect(() => {
    latest.current = { trigger, onChange };
  });

  const load = React.useCallback(() => {
    setLoadError(null);
    listWebhooks(workflowId)
      .then(setList)
      .catch((e: unknown) => setLoadError(message(e)));
  }, [workflowId]);
  React.useEffect(load, [load]);

  const current = webhookIdOf(trigger);
  const hook = list?.webhooks.find((w) => w.webhook_id === current) ?? null;
  // 発行したが、どのきっかけにも書いていない受け口（エディタの変更を捨てたときなど）。
  const unused = list?.webhooks.find(
    (w) => w.webhook_id !== current && !otherTriggerHooks.includes(w.webhook_id),
  );

  if (loadError) {
    return (
      <div role="alert" className="flex items-start gap-1.5 text-xs text-destructive">
        <AlertCircle className="mt-0.5 size-3.5 shrink-0" aria-hidden />
        <span className="min-w-0 flex-1">受け口を読み込めませんでした（{loadError}）</span>
        <Button variant="outline" size="sm" className="h-7 text-xs" onClick={load}>
          再読み込み
        </Button>
      </div>
    );
  }
  if (!list) return <Skeleton className="h-8" aria-label="受け口を読み込んでいます" />;

  const writable = list.available && list.tenant_enabled;
  const use = (webhookId: string) =>
    onChange({ ...trigger, scope: { webhook: webhookId } } as unknown as Trigger);

  const run = async (op: () => Promise<void>) => {
    setBusy(true);
    try {
      await op();
    } catch (e) {
      toast({ variant: "destructive", title: "操作できませんでした", description: message(e) });
      load();
    } finally {
      setBusy(false);
    }
  };

  const issue = () =>
    run(async () => {
      const before = trigger;
      const issued = await issueWebhook(workflowId);
      setRevealed({ webhookId: issued.webhook_id, secret: issued.secret });
      // 読み直しの前に一覧へ足す（きっかけが指す受け口が「見つからない」と一瞬出ないように）。
      setList((l) =>
        l
          ? {
              ...l,
              webhooks: [
                ...l.webhooks,
                {
                  webhook_id: issued.webhook_id,
                  url: issued.url,
                  created_at: new Date().toISOString(),
                  rotated_at: null,
                  prev_secret_expires_at: null,
                },
              ],
            }
          : l,
      );
      // このきっかけが待つ間に変わった（種類を変えた・消した・別のきっかけを選んだ）なら書かない。発行した
      // 受け口は「発行済みの URL を使う」で選べる。
      const now = latest.current;
      if (now.trigger === before) {
        now.onChange({ ...now.trigger, scope: { webhook: issued.webhook_id } } as unknown as Trigger);
      }
      load();
    });

  const rotate = () =>
    run(async () => {
      if (!hook) return;
      if (confirm === "secret") {
        const secret = await rotateWebhookSecret(workflowId, hook.webhook_id, revokePrevious);
        setRevealed({ webhookId: hook.webhook_id, secret });
        toast({ description: "鍵を作り直しました" });
      } else if (confirm === "url") {
        await rotateWebhookUrl(workflowId, hook.webhook_id);
        toast({ description: "URL を作り直しました" });
      }
      setConfirm(null);
      setRevokePrevious(false);
      load();
    });

  const graceUntil = hook?.prev_secret_expires_at ?? null;
  const secret = revealed && hook && revealed.webhookId === hook.webhook_id ? revealed.secret : null;

  return (
    <div className="space-y-3" data-testid="webhook-trigger">
      {!list.available ? (
        <Notice testId="webhook-unavailable">
          この環境では Webhook を受けられません。サーバーの設定を管理者に依頼してください。
        </Notice>
      ) : !list.tenant_enabled ? (
        <Notice testId="webhook-disabled">
          管理者が Webhook を止めています。URL の発行と作り直しはできず、届いた呼び出しでは動きません。
        </Notice>
      ) : null}

      <Field
        label="URL"
        hint={hook ? "外部のシステムから、この URL へ署名した POST を送ると動きます（保存して自動実行をオンにした後）" : undefined}
        error={error ?? fieldError(current, hook !== null, unbound, writable)}
      >
        {hook ? (
          <div className="flex items-start gap-1.5">
            {/* 1 行の欄だと頭（ホスト）しか見えず、作り直しても見た目が変わらないので、折り返して全部見せる
                （高さは中身に合わせる。field-sizing の無いブラウザは 3 行）。 */}
            <FieldTextarea
              value={hook.url}
              readOnly
              rows={3}
              spellCheck={false}
              className="min-h-0 flex-1 resize-none break-all [field-sizing:content] px-2.5 py-1.5 font-mono text-xs leading-5 md:text-xs max-md:text-base"
              data-testid="webhook-url"
              onFocus={(e) => e.currentTarget.select()}
            />
            <CopyButton value={hook.url} label="URL をコピー" testId="webhook-url-copy" />
          </div>
        ) : (
          <div className="flex flex-wrap items-center gap-1.5">
            <Button size="sm" className="h-8" onClick={() => void issue()} disabled={!writable || busy}>
              {busy ? <Loader2 className="size-3.5 animate-spin" aria-hidden /> : null}
              URL を発行
            </Button>
            {unused ? (
              <Button variant="outline" size="sm" className="h-8" onClick={() => use(unused.webhook_id)} disabled={busy}>
                発行済みの URL を使う
              </Button>
            ) : null}
          </div>
        )}
      </Field>

      {hook ? (
        <>
          <Field label="署名の鍵">
            {secret ? (
              <div
                className="space-y-1.5 rounded-md border border-[var(--season-autumn)]/50 bg-[var(--season-autumn)]/5 p-2"
                data-testid="webhook-secret-revealed"
              >
                <div className="flex items-start gap-1.5">
                  <FieldTextarea
                    value={secret}
                    readOnly
                    rows={3}
                    spellCheck={false}
                    className="min-h-0 flex-1 resize-none break-all [field-sizing:content] px-2.5 py-1.5 font-mono text-xs leading-5 md:text-xs max-md:text-base"
                    data-testid="webhook-secret"
                    onFocus={(e) => e.currentTarget.select()}
                  />
                  <CopyButton value={secret} label="鍵をコピー" testId="webhook-secret-copy" />
                </div>
                <p className="text-[11px] leading-relaxed">
                  この鍵は今だけ表示します。送り手に設定してください（あとから見ることはできません）。
                </p>
              </div>
            ) : (
              <p className="flex items-center gap-1.5 text-xs text-muted-foreground">
                <KeyRound className="size-3.5 shrink-0" aria-hidden />
                鍵は発行と作り直しのときだけ表示します
              </p>
            )}
            {graceUntil ? (
              <p className="text-[11px] text-muted-foreground" data-testid="webhook-grace">
                前の鍵も <DateTime iso={graceUntil} /> まで受け付けます
              </p>
            ) : null}
          </Field>

          {confirm ? (
            <div
              role="alertdialog"
              aria-labelledby="webhook-confirm-title"
              className="space-y-2 rounded-md border border-border/60 bg-card/40 p-3 text-xs"
              data-testid="webhook-rotate-confirm"
            >
              <p id="webhook-confirm-title" className="text-sm font-medium">
                {confirm === "secret" ? "鍵を作り直しますか？" : "URL を作り直しますか？"}
              </p>
              {confirm === "secret" ? (
                <>
                  <p className="leading-relaxed text-muted-foreground">
                    {revokePrevious
                      ? "今の鍵はすぐに使えなくなります。"
                      : graceUntil
                        ? "今の鍵は 24 時間受け付けます。猶予中の前の鍵はすぐに使えなくなります。"
                        : "今の鍵も 24 時間は受け付けます。その間に送り手の設定を新しい鍵に変えてください。"}
                  </p>
                  <label className="flex cursor-pointer items-start gap-2">
                    <input
                      type="checkbox"
                      checked={revokePrevious}
                      onChange={(e) => setRevokePrevious(e.target.checked)}
                      className="mt-0.5 size-4 shrink-0 accent-[var(--primary)]"
                    />
                    <span>今の鍵をすぐ無効にする（漏れたとき）</span>
                  </label>
                </>
              ) : (
                <p className="leading-relaxed text-muted-foreground">
                  今の URL はすぐに使えなくなります。送り手の設定を新しい URL に変えてください。鍵はそのままです。
                </p>
              )}
              <div className="flex flex-wrap justify-end gap-2">
                <Button
                  variant="outline"
                  size="sm"
                  onClick={() => {
                    setConfirm(null);
                    setRevokePrevious(false);
                  }}
                  disabled={busy}
                >
                  キャンセル
                </Button>
                <Button
                  size="sm"
                  variant={confirm === "url" || revokePrevious ? "destructive" : "default"}
                  onClick={() => void rotate()}
                  disabled={busy}
                >
                  {busy ? <Loader2 className="size-3.5 animate-spin" aria-hidden /> : null}
                  作り直す
                </Button>
              </div>
            </div>
          ) : (
            <div className="flex flex-wrap gap-1.5">
              <Button
                variant="outline"
                size="sm"
                className="h-7 text-xs"
                onClick={() => setConfirm("secret")}
                disabled={!writable || busy}
              >
                鍵を作り直す
              </Button>
              <Button
                variant="outline"
                size="sm"
                className="h-7 text-xs"
                onClick={() => setConfirm("url")}
                disabled={!writable || busy}
              >
                URL を作り直す
              </Button>
            </div>
          )}

          <SignatureExamples url={hook.url} />
          <RecentDeliveries workflowId={workflowId} webhookId={hook.webhook_id} />
        </>
      ) : null}
    </div>
  );
}

function Notice({ children, testId }: { children: React.ReactNode; testId: string }) {
  return (
    <p
      className="flex items-start gap-1.5 rounded-md border bg-muted/40 px-2.5 py-2 text-xs leading-relaxed text-muted-foreground"
      data-testid={testId}
    >
      <AlertCircle className="mt-0.5 size-3.5 shrink-0" aria-hidden />
      <span className="min-w-0">{children}</span>
    </p>
  );
}

/// 畳める欄（署名の付け方・最近の受信）の見た目（ブラウザの三角ではなく、ほかの畳める欄と同じ山形）。
const DISCLOSURE = "group rounded-md border border-border/60 bg-card/40 px-3 py-2 text-xs";
const DISCLOSURE_SUMMARY =
  "flex cursor-pointer list-none select-none items-center gap-1.5 rounded-sm font-medium outline-none focus-visible:ring-2 focus-visible:ring-ring [&::-webkit-details-marker]:hidden";
const DISCLOSURE_CHEVRON = "size-3.5 shrink-0 text-muted-foreground transition-transform duration-fast group-open:rotate-90";

/// 署名の付け方の例（curl と Node.js・鍵は環境変数から読む形で出す）。
function SignatureExamples({ url }: { url: string }) {
  const [lang, setLang] = React.useState<"curl" | "node">("curl");
  // 開くまで例を描かない（コードの色付けは shiki を読み込むので、開かない人に払わせない）。
  const [open, setOpen] = React.useState(false);
  return (
    <details className={DISCLOSURE} data-testid="webhook-examples" onToggle={(e) => setOpen(e.currentTarget.open)}>
      <summary className={DISCLOSURE_SUMMARY}>
        <ChevronRight className={DISCLOSURE_CHEVRON} aria-hidden />
        署名の付け方
      </summary>
      <div className="mt-2 space-y-2">
        <p className="leading-relaxed text-muted-foreground">
          <code>Shiki-Signature</code> に、時刻・冪等キー・本文を鍵で署名した値を付けます。冪等キー（
          <code>Shiki-Idempotency-Key</code>）を付けると、同じ呼び出しを送り直しても 1 回しか動きません。
        </p>
        <SegmentedControl
          aria-label="例の言語"
          size="sm"
          value={lang}
          onValueChange={(v) => setLang(v as "curl" | "node")}
          options={[
            { value: "curl", label: "curl" },
            { value: "node", label: "Node.js" },
          ]}
        />
        {open ? (
          <CodeBlock code={lang === "curl" ? curlExample(url) : nodeExample(url)} lang={lang === "curl" ? "bash" : "js"} />
        ) : null}
      </div>
    </details>
  );
}

/// 最近の受信（開いたときに読む・直近 50 件）。
function RecentDeliveries({ workflowId, webhookId }: { workflowId: string; webhookId: string }) {
  const [open, setOpen] = React.useState(false);
  const [items, setItems] = React.useState<WebhookDelivery[] | null>(null);
  const [error, setError] = React.useState<string | null>(null);
  const [loading, setLoading] = React.useState(false);

  const load = React.useCallback(() => {
    setLoading(true);
    setError(null);
    listWebhookDeliveries(workflowId, webhookId)
      .then(setItems)
      .catch((e: unknown) => setError(message(e)))
      .finally(() => setLoading(false));
  }, [workflowId, webhookId]);

  React.useEffect(() => {
    if (open) load();
  }, [open, load]);

  return (
    <details
      className={DISCLOSURE}
      data-testid="webhook-deliveries"
      onToggle={(e) => setOpen(e.currentTarget.open)}
    >
      <summary className={DISCLOSURE_SUMMARY}>
        <ChevronRight className={DISCLOSURE_CHEVRON} aria-hidden />
        最近の受信
      </summary>
      <div className="mt-2 space-y-2">
        <div className="flex min-h-7 items-center justify-between gap-2">
          {error ? (
            <p role="alert" className="min-w-0 text-destructive">
              受信を読み込めませんでした（{error}）
            </p>
          ) : items === null ? (
            <Skeleton className="h-4 w-32" />
          ) : items.length === 0 ? (
            <p className="text-muted-foreground">まだ受信していません</p>
          ) : (
            <span />
          )}
          <Button variant="ghost" size="sm" className="h-7 shrink-0 text-xs" onClick={load} disabled={loading}>
            <RefreshCw className={loading ? "size-3.5 animate-spin" : "size-3.5"} aria-hidden />
            読み直す
          </Button>
        </div>
        {error || items === null || items.length === 0 ? null : (
          <ul className="divide-y" data-testid="webhook-delivery-list">
            {items.map((d) => (
              <li key={d.delivery_id} className="flex items-center gap-2 py-1.5">
                <DateTime iso={d.received_at} className="shrink-0 tabular-nums text-muted-foreground" />
                <span className="min-w-0 flex-1 truncate" data-outcome={d.outcome}>
                  {OUTCOME_LABELS[d.outcome] ?? d.outcome}
                </span>
                <span className="shrink-0 tabular-nums text-muted-foreground">{formatBytes(d.body_bytes)}</span>
              </li>
            ))}
          </ul>
        )}
      </div>
    </details>
  );
}
