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
| web（Next.js サーバ）の span: `{method} {route}`（例 `GET /drive/[id]`）・`http.route`・整数の `http.response.status_code` | web の生パス・クエリ（`http.target`・`http.url`・`url.full`・`resource.name`・`next.span_name` は落として出す） |

生 URL が無いので「どのファイルか」はトレースからは分からない。**どの操作（ルート）のどの工程が遅いか**をトレースで掴み、対象の特定は監査ログ側で行う。

## 信頼境界: trace_id はどこで発行し、どこから引き継ぐか

```
ブラウザ・外部 ──(traceparent / tracestate / baggage は捨てる)──▶ web（公開入口）
                                                                  │ Shiki 発行の traceparent（BACKEND_ORIGIN 宛てだけ）
                                                                  ▼
                                                         shiki-server（api）
                                          trust_incoming_trace_context=false（既定）: 受信値を読まず api が発行
                                          true: 受信値を継続（信頼済みの内部経路だけにする）
```

- **web は外部のトレース文脈を一切使わない。** Next.js の計装が受信ヘッダを読む経路は OTel の伝搬器の `extract` だけで、
  web はここで何も取り出さない伝搬器を入れている（`web/src/instrumentation-sanitize.ts`）。Next.js の span は常に
  新しい trace_id で始まる。
- **web は上流へ外部のヘッダを渡さない。** 中継の route handler（`web/src/app/api/**/route.ts`）と、route handler を
  通らない rewrites の素通し（`/auth/*`・共同編集の WebSocket。`web/src/middleware.ts`）で `traceparent` /
  `tracestate` / `baggage` を落とす（`web/src/lib/trace-headers.ts`）。OTel が有効なら、fetch の計装が Shiki 発行の
  `traceparent` を `BACKEND_ORIGIN` 宛てにだけ付け直す。OTel が無効なら何も付かない。
- **api は既定で受信値を信頼しない**（`telemetry.trust_incoming_trace_context=false`）。web → api を一つのトレースで
  見たいときに `true` にするが、その前に次を満たすこと:
  1. api に届く経路が web（と信頼済みの内部サービス）だけである。api のポートを公開入口やロードバランサから直接
     出していない（直接届くなら、外部が送った `traceparent` がそのまま継続される）。
  2. web の前段（リバースプロキシ・ロードバランサ）が独自に `traceparent` を付けたり素通ししたりしても、web が
     捨てるので影響しない。web より後ろ（web → api の間）に別の入口を足さない。
  3. 下の「確認手順」で、外部ヘッダが引き継がれないことと、web → api が同じトレースで見えることを確かめた。
- **監査ログの突合には api が記録した trace_id を使う。** ブラウザが持ち込んだ ID は、どの設定でも監査ログに入らない
  （web で捨てるので、`true` にしても api に届くのは web が発行した値だけ）。

## 確認手順（プレビュー・合成データ）

自動テストは `web/e2e/otel-export.spec.ts`（ビルド済みの web を偽の collector・偽の上流に向けて起動し、外部ヘッダの
破棄・上流への `traceparent`・span の中身を確かめる。compose は不要）。実環境（プレビュー）では次の順に確かめる。
利用者のデータではなく、テスト用のアカウントと合成データを使う。

1. **起動。** compose を observability profile で起動し（冒頭の起動コマンド）、web の起動時に collector の OTLP/HTTP
   （`OTEL_EXPORTER_OTLP_ENDPOINT=http://<collector>:4318`）を渡す。api の `telemetry.trust_incoming_trace_context` は、
   まず `false` のまま。
2. **外部ヘッダが引き継がれないこと。** 外部の値を付けて web にリクエストを送る。
   ```sh
   curl -s -o /dev/null -H 'traceparent: 00-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-01' \
     -H 'tracestate: ext=leak' -b 'shiki_session=<テスト用アカウントのセッション>' http://<web>/api/me
   ```
   Tempo で TraceQL `{ trace:id = "0af7651916cd43dd8448eb211c80319c" }` が**何も返さない**こと、
   `{ resource.service.name = "shiki-web" && span.http.route = "/api/[...path]/route" }` で新しいトレースが出ることを見る。
3. **生 URL が出ないこと。** 2. のトレースの span（web・api とも）の名前と属性に、ID 入りのパスやクエリが無いこと。
   `span.http.route` と `span.http.response.status_code = 200`（整数）で絞れること。
4. **web → api が同じトレースで見えること（信頼済みの内部経路）。** api の
   `SHIKI__TELEMETRY__TRUST_INCOMING_TRACE_CONTEXT=true` で起動し直し、2. と同じリクエストを送る。web の
   `GET /api/[...path]/route` の下に api の `GET /me` がぶら下がり、trace_id が外部の値と違うことを見る。監査ログに残る
   trace_id も同じ値になる。
5. 確かめ終わったら、本番の設定は上の 3 条件を満たすまで `false` に戻す。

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

- ブラウザで応答を受け取るまでの計測と、問い合わせ番号の返却・trace_id との突合。
- api の `telemetry.trust_incoming_trace_context` の既定は `false` のまま。web 側の破棄は入ったので、上の
  「信頼境界」の 3 条件を環境ごとに確かめてから有効にする。
- 内部サービス（OpenFGA・Qdrant・ingestion-worker）への伝搬、認可・ストレージ・RAG・LLM・DB の子 span、
  ジョブ実行の継続。いまは api の span の中で何に時間を使ったかまでは見えない。

## 旧 `path` 属性からの移行

リポジトリ内のダッシュボード・アラート（`deploy/otel/grafana` は datasource の定義だけ）に旧 `path` を参照するものは無い。手元で作ったものがあれば次のように置き換える。

| 旧 | 新 |
| --- | --- |
| TraceQL `{ span.path = "/files/0f3a…" }` | `{ span.http.route = "/files/{id}" }`（個別 ID では絞れない。対象は監査ログで特定する） |
| Loki（JSON ログ）`\| json \| fields_path="…"`（完了ログ `request`）や `span_path="…"` | `\| json \| fields_http_route="/files/{id}"`（完了ログ `request` の `http.route`）や `span_http_route="…"` |
| 集計の `by (fields_path)` | `by (fields_http_route)`（ルート単位なので系列数も抑えられる） |
