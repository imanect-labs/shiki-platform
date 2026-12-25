"use client";

/// ファイルの「解析の結果」画面（#44）。区切りの一覧と解析の出来を見る。
import { useParams } from "next/navigation";

import { FileAnalysisView } from "@/components/file-analysis/file-analysis-view";

export default function FileChunksPage() {
  const { id } = useParams<{ id: string }>();
  return <FileAnalysisView key={id} id={id} />;
}
