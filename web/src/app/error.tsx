"use client";

import * as React from "react";
import { TriangleAlert } from "lucide-react";

import { Button } from "@/components/ui/button";
import { EmptyState } from "@/components/ui/empty-state";
import { reportClientError } from "@/lib/client-error";

/// 画面の描画中に例外が出たときのエラー画面。例外を記録し、日本語の案内と再試行を出す。
/// 例外の文言は画面に出さない（利用者の入力や内部の情報が入りうる）。
///
/// 再試行は `reset()`（部分的な描き直し）ではなく読み込み直す。描画中の例外を受けた後は、アプリ内の移動や先読みで
/// Next.js のルーター自身が「Minified React error #310」で落ちることがあるため（Next.js 15.1.12 で確認）。
/// 同じ理由で、アプリ内の移動ができるシェルは残さず、画面全体をこの案内に置き換える。
export default function ErrorPage({ error }: { error: Error & { digest?: string } }) {
  React.useEffect(() => reportClientError("render", error), [error]);

  return (
    <main className="flex min-h-dvh w-full items-center justify-center p-4">
      <EmptyState
        role="alert"
        className="w-full max-w-lg"
        icon={TriangleAlert}
        title="画面を表示できませんでした"
        description="問題が起きて、画面を表示できませんでした。もう一度お試しください。直らないときは、時間をおいて開き直してください。"
        action={
          <div className="flex flex-wrap justify-center gap-2">
            <Button onClick={() => window.location.reload()}>再試行</Button>
            <Button variant="outline" onClick={() => window.location.assign("/")}>
              ホームへ戻る
            </Button>
          </div>
        }
      />
    </main>
  );
}
