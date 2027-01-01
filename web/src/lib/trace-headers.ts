/// 公開入口（ブラウザ・外部から来たリクエスト）のトレース文脈ヘッダ。
///
/// 外部が送ってきた W3C Trace Context（`traceparent` / `tracestate`）と `baggage` は、Shiki が発行した値では
/// ないので、上流（shiki-server）へ引き継がない（design.md §4.9・docs/guides/tracing.md「信頼境界」）。
/// 監査ログの突合に使う trace_id がブラウザ由来にならないよう、BFF の中継と middleware の素通しの両方で落とす。
/// OTel が有効なら、上流へ送る fetch に Shiki 発行の `traceparent` を計装が付け直す（instrumentation-node.ts）。
///
/// edge（middleware）と nodejs（route handler）の両方から読むので、OTel には依存しない。
export const EXTERNAL_TRACE_HEADERS = ["traceparent", "tracestate", "baggage"] as const;

/// `headers` から外部のトレース文脈ヘッダを落とす。1 つでも落としたら `true`。
export function dropTraceHeaders(headers: Headers): boolean {
  let dropped = false;
  for (const name of EXTERNAL_TRACE_HEADERS) {
    if (headers.has(name)) {
      headers.delete(name);
      dropped = true;
    }
  }
  return dropped;
}
