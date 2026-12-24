"use client";

import * as React from "react";
import { useRouter } from "next/navigation";
import { TriangleAlert } from "lucide-react";

import { Button } from "@/components/ui/button";
import { EmptyState } from "@/components/ui/empty-state";
import { reportClientError } from "@/lib/client-error";

/// Next.js の `error.tsx` の中身。描画中の例外を記録し、日本語の案内と再試行を出す。
/// 例外の文言は画面に出さない（利用者の入力や内部の情報が入りうる）。
export function ErrorScreen({ error, reset }: { error: Error & { digest?: string }; reset: () => void }) {
  const router = useRouter();
  const [retrying, startRetry] = React.useTransition();

  React.useEffect(() => reportClientError("render", error), [error]);

  // サーバー描画の失敗は手元の描き直しだけでは直らないので、サーバーからも取り直す。
  const retry = () =>
    startRetry(() => {
      router.refresh();
      reset();
    });

  return (
    <div className="flex min-h-[70dvh] w-full items-center justify-center p-4">
      <EmptyState
        role="alert"
        className="w-full max-w-lg"
        icon={TriangleAlert}
        title="画面を表示できませんでした"
        description="問題が起きて、この画面を表示できませんでした。もう一度お試しください。直らないときは、時間をおいて開き直してください。"
        action={
          <div className="flex flex-wrap justify-center gap-2">
            <Button onClick={retry} loading={retrying}>
              再試行
            </Button>
            {/* 画面の状態ごと作り直すため、アプリ内の移動ではなく読み込み直す。 */}
            <Button variant="outline" onClick={() => window.location.assign("/")}>
              ホームへ戻る
            </Button>
          </div>
        }
      />
    </div>
  );
}
