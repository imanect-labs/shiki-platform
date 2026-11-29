# トレースでの遅延調査（生 URL なし）

「〇〇が遅い」と言われたとき、Tempo のトレースからどこを順に見るか。

> 方針の正本は [design.md](../design.md) §4.9（トレースの URL 情報と trace_id の出どころ）。本書はその運用手順。
> 起動は `OTLP_ENDPOINT=http://otel-collector:4317 docker compose --profile observability up -d`。

## 前提: トレースに何が載り、何が載らないか

| 載る | 載らない |
| --- | --- |
| ルートテンプレート `http.route`（例 `GET /files/{id}`。span 名も `{method} {route}`） | 生パス（`/files/0f3a…` のような ID 入り）・旧 `path` 属性 |
| `http.request.method`・`http.response.status_code`（整数）・所要時間・5xx の ERROR | クエリ文字列（WOPI の `access_token` など資格情報が来うる） |
| api が発行した `trace_id`（監査ログ・Langfuse と同じ値） | ブラウザが持ち込んだ `traceparent` / `tracestate`（既定では読まない） |

生 URL が無いので「どのファイルか」はトレースからは分からない。**どの操作（ルート）のどの工程が遅いか**をトレースで掴み、対象の特定は監査ログ側で行う。

## 調査手順

1. **問い合わせ番号から該当操作を探す。** 問い合わせ番号（利用者に返す ID）と trace_id の突合は別 PR で入る予定（下の「まだできないこと」）。それまでは、利用者の報告した時刻・操作から `http.route` と時間帯で絞る（TraceQL 例: `{ span.http.route = "/files/{id}" && duration > 2s }`）。
2. **trace_id で監査ログを引く。** 監査ログの `trace_id` は span と同じ値なので、どの利用者・どのファイルへの操作だったかは監査ログで確かめる（監査ログの閲覧権限の範囲で）。
3. **ドライブは「ファイル名検索」と「本文検索」を分けて見る。** 名前検索は `GET /nodes`（`q` 指定時。一覧表示と同じルートで、トレース上は区別できない）、本文検索は `POST /search`。別のルートとして出るので、遅いのがどちらの工程かを先に分ける。
4. **まとめて処理する箇所は個別ファイルに帰属させない。** 取り込みジョブ・一括処理などは複数ファイルを 1 回で扱うため、その所要時間を特定のファイルのせいにしない。バッチ単位（ジョブ単位）の遅さとして扱う。

## 今回（#1380）できる範囲

- api の入口の span（`http_request`）で、ルート別の所要時間・status・5xx が見える。
- trace_id は常に api が発行し、監査ログ・Langfuse と突合できる。
- サンプリングは api 側だけで決める（`OTEL_TRACES_SAMPLER` / `OTEL_TRACES_SAMPLER_ARG`、既定は全量）。

## まだできないこと（別 PR）

- ブラウザ受信までの計測（web の計装）と、問い合わせ番号の返却・trace_id との突合。
- 公開入口（BFF）で外部ヘッダを捨て、Shiki 発行の ID を内部経路で渡すこと。揃うまで api の
  `telemetry.trust_incoming_trace_context` は `false` のまま。
- 内部サービス（OpenFGA・Qdrant・ingestion-worker）への伝搬、認可・ストレージ・RAG・LLM・DB の子 span、
  ジョブ実行の継続。いまは api の span の中で何に時間を使ったかまでは見えない。

## 旧 `path` 属性からの移行

リポジトリ内のダッシュボード・アラート（`deploy/otel/grafana` は datasource の定義だけ）に旧 `path` を参照するものは無い。手元で作ったものがあれば次のように置き換える。

| 旧 | 新 |
| --- | --- |
| TraceQL `{ span.path = "/files/0f3a…" }` | `{ span.http.route = "/files/{id}" }`（個別 ID では絞れない。対象は監査ログで特定する） |
| Loki（JSON ログ）`\| json \| fields_path="…"`（完了ログ `request`）や `span_path="…"` | `\| json \| fields_http_route="/files/{id}"`（完了ログ `request` の `http.route`）や `span_http_route="…"` |
| 集計の `by (fields_path)` | `by (fields_http_route)`（ルート単位なので系列数も抑えられる） |
