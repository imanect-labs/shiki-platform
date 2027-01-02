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
/// 書き終えた回答の行にだけ置く。終わった直後の行は、読み直さない限りそのまま残るので、保存した行に
/// 置き換わるのを待たずに出す（置き換わっても、書きかけの内容はフォームが覚えている）。
export function FeatureRequestCard({ reportId }: { reportId: string }) {
  return <FeatureRequestForm reportId={reportId} />;
}
