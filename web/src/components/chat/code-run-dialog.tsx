"use client";

/// コード実行の詳細（ツール実行の展開タイムラインで、コード実行の行を押すと開く）。
///
/// タイムラインの行は高さ固定の 1 行で、結果も先頭しか出せない。コード実行は「何を動かして何が
/// 返ったか」を確かめたい場面が多いので、実行したコード（コマンド）と出力の全文をここで見せる。
/// 中身はフロントに既にあるもの（ツール入力と tool_result の本文）だけで、取り直しはしない。

import * as React from "react";

import { AlertTriangle, Check, Copy, Loader2 } from "lucide-react";

import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogHeader,
  DialogTitle,
  DialogTrigger,
} from "@/components/ui/dialog";
import { cn } from "@/lib/utils";

/// 詳細を開けるコード実行の中身。対象外のツールなら [`codeRunOf`] は null を返す。
export type CodeRun = {
  /// 見出し（「Python コード」「コマンド」）。
  kind: "python" | "shell";
  /// 実行したコード（コマンド）。
  source: string;
};

/// コード実行の行なら、実行したコード（コマンド）を取り出す。入力にコードが無ければ null。
export function codeRunOf(name: string, input: unknown): CodeRun | null {
  const o = input && typeof input === "object" ? (input as Record<string, unknown>) : null;
  if (!o) return null;
  if (name === "code_interpreter" && typeof o.code === "string" && o.code.trim()) {
    return { kind: "python", source: o.code };
  }
  if (name === "shell" && typeof o.cmd === "string" && o.cmd.trim()) {
    return { kind: "shell", source: o.cmd };
  }
  return null;
}

function CopyButton({ text, label }: { text: string; label: string }) {
  const [copied, setCopied] = React.useState(false);
  React.useEffect(() => {
    if (!copied) return;
    const t = setTimeout(() => setCopied(false), 1500);
    return () => clearTimeout(t);
  }, [copied]);
  return (
    <button
      type="button"
      onClick={() => {
        void navigator.clipboard?.writeText(text).then(
          () => setCopied(true),
          () => undefined,
        );
      }}
      aria-label={`${label}をコピー`}
      className="flex items-center gap-1 rounded-md px-1.5 py-0.5 text-[11px] text-muted-foreground transition-colors hover:bg-accent hover:text-foreground focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
    >
      {copied ? <Check className="size-3" aria-hidden /> : <Copy className="size-3" aria-hidden />}
      {copied ? "コピーしました" : "コピー"}
    </button>
  );
}

function Pane({
  title,
  copyText,
  copyLabel,
  tone = "default",
  testId,
  children,
}: {
  title: React.ReactNode;
  copyText?: string;
  copyLabel: string;
  tone?: "default" | "error";
  testId: string;
  children: React.ReactNode;
}) {
  return (
    <section className="min-w-0" data-testid={testId}>
      <div className="mb-1 flex min-h-6 items-center justify-between gap-2">
        <h3
          className={cn(
            "flex items-center gap-1.5 text-[12px] font-medium",
            tone === "error" ? "text-destructive" : "text-muted-foreground",
          )}
        >
          {title}
        </h3>
        {copyText ? <CopyButton text={copyText} label={copyLabel} /> : null}
      </div>
      {children}
    </section>
  );
}

const PRE_CLASS =
  "max-h-[40vh] overflow-auto rounded-lg border border-border bg-muted/50 p-3 font-mono text-[12px] leading-relaxed whitespace-pre text-foreground";

/// 押し先（`trigger`）とダイアログ。閉じたら押し先へフォーカスを戻す（Radix は Trigger へ戻すため、
/// 押し先は必ず Trigger として渡す）。
export function CodeRunDialog({
  trigger,
  run,
  title,
  running,
  failed,
  output,
}: {
  trigger: React.ReactElement;
  run: CodeRun;
  /// 行と同じ文言（「コードを実行しました」など）。
  title: string;
  running: boolean;
  failed: boolean;
  /// tool_result の本文（標準出力・エラー・成果物の注記）。実行中は undefined。
  output?: string;
}) {
  const sourceLabel = run.kind === "python" ? "Python コード" : "コマンド";
  const out = output?.replace(/\s+$/, "") ?? "";
  return (
    <Dialog>
      <DialogTrigger asChild>{trigger}</DialogTrigger>
      <DialogContent className="max-w-3xl" data-testid="code-run-dialog">
        <DialogHeader>
          <DialogTitle className="text-base">{title}</DialogTitle>
          <DialogDescription>
            {running ? "実行中です。" : failed ? "実行に失敗しました。" : "実行が終わりました。"}
            実行した{sourceLabel}と出力の全文です。
          </DialogDescription>
        </DialogHeader>
        <Pane title={sourceLabel} copyText={run.source} copyLabel={sourceLabel} testId="code-run-source">
          <pre className={PRE_CLASS}>
            <code>{run.source}</code>
          </pre>
        </Pane>
        <Pane
          title={
            running ? (
              <>
                <Loader2 className="size-3 animate-spin" aria-hidden />
                出力
              </>
            ) : failed ? (
              <>
                <AlertTriangle className="size-3" aria-hidden />
                出力（エラー）
              </>
            ) : (
              "出力"
            )
          }
          copyText={out || undefined}
          copyLabel="出力"
          tone={failed ? "error" : "default"}
          testId="code-run-output"
        >
          {running ? (
            <p className="rounded-lg border border-dashed border-border p-3 text-[12px] text-muted-foreground">
              実行中…
            </p>
          ) : out ? (
            <pre
              // 出力（ログ・トレースバック）は折り返す。スマホ幅で長い行の末尾が横スクロールの先に隠れないように。
              className={cn(PRE_CLASS, "whitespace-pre-wrap break-words", failed && "border-destructive/40")}
            >
              <code>{out}</code>
            </pre>
          ) : (
            <p className="rounded-lg border border-dashed border-border p-3 text-[12px] text-muted-foreground">
              出力はありません
            </p>
          )}
        </Pane>
      </DialogContent>
    </Dialog>
  );
}
