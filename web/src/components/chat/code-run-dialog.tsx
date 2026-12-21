"use client";

/// コード実行の詳細（ツール実行の展開タイムラインで、コード実行の行を押すと開く）。
///
/// タイムラインの行は高さ固定の 1 行で、結果も先頭しか出せない。コード実行は「何を動かして何が
/// 返ったか」を確かめたい場面が多いので、実行したコード（コマンド）と、会話に記録された出力を
/// ここで見せる。中身はフロントに既にあるもの（ツール入力と tool_result の本文）だけで、取り直しはしない。
///
/// **開けるのは結果の本文が届いた行だけ**（[`codeRunOf`]）。サーバは tool_result の本文を実行した本人
/// 以外（共有の相手）には空にして返す（`crates/chat/src/store/message_view.rs`）一方、ツール入力は
/// 残す（PIT-86 の 1）。本文が空なら詳細を出さないことで、共有の相手に実行コードの全文という新しい
/// 欄を足さない。実行した本人のコード実行は、出力が無くても必ず本文（「出力なし・終了コード 0」等）を持つ。
/// 承認待ち・生成の中断で結果が無い行も、実行したかどうかが分からないので開かない。

import * as React from "react";

import { AlertTriangle, Ban, Check, Copy } from "lucide-react";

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

/// 詳細を開けるコード実行の行なら、実行したコード（コマンド）を取り出す。対象外のツール・入力に
/// コードが無い・結果の本文が無い（実行中・承認待ち・中断・共有の相手）なら null。
export function codeRunOf(name: string, input: unknown, result: string | undefined): CodeRun | null {
  if (!result) return null;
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
/// 押し先は必ず Trigger として渡す）。開閉は呼び出し側が持つ（回答の確定で行が作り直されても開いたまま
/// にするため。作り直した後は新しい行の押し先へ戻る）。
export function CodeRunDialog({
  trigger,
  open,
  onOpenChange,
  run,
  title,
  failed,
  rejected,
  output,
}: {
  trigger: React.ReactElement;
  open: boolean;
  onOpenChange: (open: boolean) => void;
  run: CodeRun;
  /// 行と同じ文言（「コードを実行しました」など）。
  title: string;
  failed: boolean;
  /// 承認を求めて却下された（実行していない）。
  rejected: boolean;
  /// tool_result の本文（標準出力・エラー・成果物の注記）。**加工せずに**表示とコピーへ渡す。
  output: string;
}) {
  const sourceLabel = run.kind === "python" ? "Python コード" : "コマンド";
  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogTrigger asChild>{trigger}</DialogTrigger>
      <DialogContent className="max-w-3xl" data-testid="code-run-dialog">
        <DialogHeader>
          <DialogTitle className="text-base">{title}</DialogTitle>
          <DialogDescription data-testid="code-run-description">
            {rejected
              ? `承認されなかったため実行していません。依頼された${sourceLabel}と、会話に記録された結果です。`
              : `${failed ? "実行に失敗しました。" : ""}実行した${sourceLabel}と、会話に記録された出力です。長い出力は AI に渡したときと同じく途中で打ち切られています。`}
          </DialogDescription>
        </DialogHeader>
        <Pane
          title={rejected ? `依頼された${sourceLabel}（未実行）` : sourceLabel}
          copyText={run.source}
          copyLabel={sourceLabel}
          testId="code-run-source"
        >
          <pre className={PRE_CLASS}>
            <code>{run.source}</code>
          </pre>
        </Pane>
        <Pane
          title={
            rejected ? (
              <>
                <Ban className="size-3" aria-hidden />
                結果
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
          copyText={output}
          copyLabel={rejected ? "結果" : "出力"}
          tone={failed && !rejected ? "error" : "default"}
          testId="code-run-output"
        >
          <pre
            // 出力（ログ・トレースバック）は折り返す。スマホ幅で長い行の末尾が横スクロールの先に隠れないように。
            className={cn(PRE_CLASS, "whitespace-pre-wrap break-words", failed && !rejected && "border-destructive/40")}
          >
            <code>{output}</code>
          </pre>
        </Pane>
      </DialogContent>
    </Dialog>
  );
}
