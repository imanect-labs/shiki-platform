"use client";

import dynamic from "next/dynamic";

const FeatureRequestForm = dynamic(
  () => import("./feature-request-form").then((m) => m.FeatureRequestForm),
  { loading: () => <Preparing /> },
);

function Preparing() {
  return (
    <p role="status" className="my-3 text-sm text-muted-foreground">
      要望のフォームを用意しています…
    </p>
  );
}

/// 回答の下に出す、機能の要望のフォーム。会話には下書きの ID だけが残り、中身は本人の権限で読む。
///
/// 回答を書き終える（保存した行に置き換わる）までは入力欄を出さない。置き換わりで入力中のカーソルが外れるため。
export function FeatureRequestCard({ reportId, ready }: { reportId: string; ready: boolean }) {
  return ready ? <FeatureRequestForm reportId={reportId} /> : <Preparing />;
}
