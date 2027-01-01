# トレースでの遅延調査（生 URL なし）

「〇〇が遅い」と言われたとき、Tempo のトレースからどこを順に見るか。

> 方針の正本は [design.md](../design.md) §4.9（トレースの URL 情報と trace_id の出どころ）。本書はその運用手順。
> 初回の起動は `OTLP_ENDPOINT=http://otel-collector:4317 docker compose --profile observability up -d`。
> 監視を起動したことがある環境では、これを流す前に [db-observability.md](./db-observability.md) の
> 「稼働中の環境に設定を反映する」に従う（先に移さないと、以前の版の Loki のログが消える）。その手順は監視のサービスだけを
> 作り直すので、api のトレースの送信先が未設定なら、続けて下の「確認手順」1 の「api の送信先」を行う。
> Tempo は Grafana（`http://localhost:3001`）の Explore から見る。ログインの設定・別の端末から見る手順は
> [db-observability.md](./db-observability.md) の「起動」。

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

1. **起動。** compose を observability profile で起動し（初回と、起動したことがある環境とで手順が違う。冒頭の案内に従う）、web の起動時に collector の OTLP/HTTP
   （`OTEL_EXPORTER_OTLP_ENDPOINT=http://<collector>:4318`）を渡す。api の `telemetry.trust_incoming_trace_context` は、
   まず `false` のまま。`<collector>` は web を動かす場所で決まる:
   - compose と同じホストで直接動かす: `127.0.0.1`（既定のままで届く）。
   - 同じホストの別のコンテナで動かす: web を compose のネットワーク（`shiki_default`）に入れ、`otel-collector` を指定する。
   - 別の端末で動かす: collector は平文で受けるので、暗号化された経路で送る。SSH の転送（web の端末で
     `ssh -L 4318:127.0.0.1:4318 <compose のホスト>`）なら、設定を変えずに `127.0.0.1` を指定できる。常に送る配備では、接続元の
     制限を設定してから、`deploy/compose/.env` の `OTEL_COLLECTOR_BIND` を暗号化された VPN の番地にし、監視が稼働中の状態で
     `docker compose --profile observability up -d --no-deps otel-collector` を流して作り直し、その番地を指定する。
   **api の送信先。** `OTLP_ENDPOINT` を渡さずに監視を起動した環境（DB の観測だけに使っていた環境など）では、api の span が
   出ない。監視のサービスを反映した後に、`deploy/compose` で送信先を確かめ、空なら `.env` に書いて反映する。
   ```sh
   docker compose exec shiki-server printenv SHIKI__TELEMETRY__OTLP_ENDPOINT   # 空なら未設定
   # .env: OTLP_ENDPOINT=http://otel-collector:4317
   docker compose up -d --no-deps shiki-server   # api が作り直される（数秒〜数十秒、応答が止まる）
   ```
   取り込み（ingestion-worker）のトレースも見るなら、同じように `ingestion-worker` も反映する。
2. **外部ヘッダが引き継がれないこと。** 外部の値を付けて web にリクエストを送る。
   ```sh
   curl -s -o /dev/null -H 'traceparent: 00-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-01' \
     -H 'tracestate: ext=leak' -b 'shiki_session=<テスト用アカウントのセッション>' http://<web>/api/me
   ```
   Tempo で TraceQL `{ trace:id = "0af7651916cd43dd8448eb211c80319c" }` が**何も返さない**こと、
   `{ resource.service.name = "shiki-web" && span.http.route = "/src/app/api/[...path]/route" }` で新しいトレースが出ることを見る。
   > **中継のルート名は、web をビルドした場所で変わる。** Next.js（15.1）は route handler のルート名を、ファイルの絶対パスを
   > 最初の `/app/` で切って作る。配布イメージ（`web/Dockerfile`）は `/app` でビルドするので `/src/app/api/[...path]/route`、
   > リポジトリを直接ビルドしたとき（`web/e2e/otel-export.spec.ts`）は `/api/[...path]/route` になる。
3. **生 URL が出ないこと。** 2. のトレースの span（web・api とも）の名前と属性に、ID 入りのパスやクエリが無いこと。
   `span.http.route` と `span.http.response.status_code = 200`（整数）で絞れること。
4. **web → api が同じトレースで見えること（信頼済みの内部経路）。** api の
   `SHIKI__TELEMETRY__TRUST_INCOMING_TRACE_CONTEXT=true` で起動し直し、2. と同じリクエストを送る。web の
   `GET /src/app/api/[...path]/route` の下に api の `GET /me` がぶら下がり、trace_id が外部の値と違うことを見る。監査ログに残る
   trace_id も同じ値になる。
5. 確かめ終わったら、本番の設定は上の 3 条件を満たすまで `false` に戻す。

## 問い合わせ番号から調べる

**問い合わせ番号**は、Web 中継（BFF・`web/src/app/api/[...path]/route.ts`）が `/api/*` の 1 リクエストごとに発行する
UUID v4。応答ヘッダ `x-shiki-inquiry-id` でブラウザへ返す（上流に届かなかった 503 にも付く）。利用者には開発者ツールの
ネットワーク欄から、該当リクエストの応答ヘッダを写してもらう（画面への表示はまだ無い）。この中継を通った 5xx なら、
写してもらわなくても画面の記録に番号が残っていることがある（`apiFetch` の呼び出しで、記録が web に届き、1 つのタブの上限に
達していないとき。「API の失敗を、画面の記録から辿る」）。CSV の取り込みと表の購読（SSE）は専用の
中継を通るので、番号も `bff.relay` も付かない。

- ブラウザが送ってきた `x-shiki-inquiry-id` は捨てて付け直す。上流（api）へは同じ名前の内部ヘッダで、発行した値だけを渡す。
- api は形式（小文字の UUID v4）を確かめたうえで、リクエスト span の `shiki.inquiry_id` と完了ログ `request` の
  `inquiry_id` に載せる。**監査ログには載せない**（監査ログの突合の鍵は api 発行の trace_id のまま）。

### 記録の在りか

| 記録 | 出どころ | いつ出るか | 中身 |
| --- | --- | --- | --- |
| `event: "bff.relay"` | web の標準出力（JSON 1 行） | 名前検索（`GET /nodes` の `q` 指定時）・本文検索（`POST /search`）は毎回。それ以外のルートは `outcome` が `upstream` 以外のときだけ | `inquiry_id`・`operation`（`drive_name_search` / `content_search` / `other`）・`status`・`outcome`・`upstream_ms`・`trace_id`（web の OTel が有効なとき） |
| `event: "web.client_timing"` | web の標準出力（JSON 1 行） | ブラウザが名前検索・本文検索の応答の本文を受け取り終えたとき、または読む途中で失敗したとき（`navigator.sendBeacon` で `/api/client-timing` へ） | `inquiry_id`・`kind`（`drive_name_search` / `content_search`）・`status`・`outcome`（`received` / `body_failed`）・`headers_ms`・`received_ms` |
| `event: "web.error.raised"`（`source: "api_5xx"`） | web の標準出力（JSON 1 行） | 画面の `apiFetch` が 5xx を受け取り、記録が web に届き、1 つのタブの上限に達していないとき | `inquiry_id`・`method`・`status`・`route`（画面のひな形）ほか（「画面で起きたエラーを調べる」の表） |
| 完了ログ `request` | api の標準出力 | api がレスポンスを組み立てた時点（本文を送り終えたか・ブラウザが受け取ったかは分からない。処理の途中のものには無い） | `inquiry_id`・`trace_id`・`http.route`・status・所要時間 |
| span | Tempo | api（と web の OTel が有効なら web）| `shiki.inquiry_id`（api の span）・`trace_id` |
| `rag_search_log` | DB | 本文検索ごと | `trace_id` |

どの記録にも生 URL・クエリ・検索語・ファイル名は入らない（固定語彙・整数・ID だけ）。

`outcome`（`bff.relay`）の意味:

| 値 | 意味 | status |
| --- | --- | --- |
| `upstream` | 上流（api）が応答した | 上流の status |
| `upstream_unavailable` | 上流との接続を確立できなかった（接続拒否・名前解決の失敗・接続の時間切れ。停止・再起動中など）。api には届いていない | 503 に置き換え |
| `upstream_disconnected` | 接続した後、応答ヘッダの前に切れた（送信後の切断など）。api に届いて処理が進んでいることがある | 503 に置き換え |
| `gateway_failure` | JSON でない 502/504 が返った。多くは上流の手前の経路（ロードバランサ等）のものだが、**api 自身が返した応答のこともある**（画像の代理取得で取得先が失敗したときなど）。504（時間切れ）などでは api に届いて処理が進んでいることがある | 503 に置き換え |
| `client_aborted` | 上流の応答ヘッダが来る前にブラウザが離れた。要求はすでに api へ送られていて、api 側では処理が終わっていることがある | 499 |

### 手順

1. **番号で Web の記録を引く。** Loki なら web のログに `|= "<番号>"` か `| json | inquiry_id="<番号>"`。
   どの記録がいつ出るかは上の表。`bff.relay` があれば手順 2 へ、無ければ（検索以外で api の応答をそのまま返したときなど）
   手順 3 へ進む。
2. **`bff.relay` があれば、上流に届いたかを `outcome` で分ける。** api に届いていないと言い切れるのは `upstream_unavailable` だけ（api の停止・再起動・
   接続先の設定を疑う）。`upstream_disconnected`（api の異常終了・接続の切断を疑う）・`gateway_failure`（web と api の間の経路か、api 自身の 502/504 を疑う）・
   `client_aborted` は、api に届いている場合がある
   ので、**必ず次の手順で api の完了ログを同じ番号で引く**。あれば api に届き、レスポンスの組み立てまで進んでいる（本文を
   送り終えたかは分からない）。**無いことだけでは、届かなかったとは言えない**（処理の途中・途中で落ちた・ログが欠けた場合も無い）。
3. **api の完了ログを同じ番号で引く。** api がレスポンスを組み立てるところまで進んでいれば 1 行ある。`| json | fields_inquiry_id="<番号>"`（完了ログ `request`）。
   そこにある `trace_id` で、Tempo（TraceQL `{ trace:id = "<trace_id>" }`、または `{ span.shiki.inquiry_id = "<番号>" }`）と、
   本文検索なら `rag_search_log`（`trace_id` 列）を引く。Tempo の span は OTLP のエクスポートが有効なときだけある。
   既定の compose（OTLP 無効・Loki も起動しない）では、完了ログは `docker compose logs shiki-server | grep '<番号>'` で探し、
   そこにある `trace_id` で、その操作で残る記録だけを引く（下の「既定構成での調べ方」）。
4. **trace_id で監査ログを引く。** どの利用者・どのファイルへの操作だったかは監査ログで確かめる（閲覧権限の範囲で）。
   監査ログに行があるのは監査対象の操作だけ（検索・一覧の表示などには無い。下の「既定構成での調べ方」の表）。
   監査ログの突合には api 発行の trace_id を使い、ブラウザ由来の値（問い合わせ番号を含む）は使わない。
   - **例外: 承認／却下の判定（`agent.approval.decision`）は、承認 POST ではなく run の trace_id で記録される**
     （生成と承認判定を同じ trace_id で追えるように・#666）。承認 POST の完了ログの trace_id では見つからないので、
     run の trace_id（`generation_run.trace_id`）か、監査の対象 ID（`object_id` = run ID）で引く。
     run の trace_id が NULL の古い run の判定と、入口の権限拒否（`agent.approval.decide`）は承認 POST の trace_id で記録される。

### どの工程が遅いかの切り分け（名前検索・本文検索）

名前検索と本文検索は別々のリクエスト（別の番号）なので、先にどちらが遅いかを分ける（`operation` / `kind`）。
そのうえで、同じ番号の値を外側から順に引き算する。

| 工程 | 求め方 | 遅いときに見るもの |
| --- | --- | --- |
| ブラウザ受信（本文の転送・ブラウザの混み） | `received_ms - headers_ms` | 応答の大きさ・利用者の回線・端末の負荷 |
| ブラウザ ↔ Web（送信と応答ヘッダの往復） | `headers_ms - upstream_ms` | 公開入口・利用者の回線（`headers_ms` は送信から応答ヘッダ受信まで） |
| Web 中継 → api（api の処理全体） | `upstream_ms`（web）と api の完了ログの所要時間の差 | web と api の間の経路・接続の確立 |
| api の中（検索内部） | api の span（子 span が付いていればその内訳） | 本文検索は RAG の子 span と `rag_search_log`、名前検索は `GET /nodes` の DB・認可 |

- `headers_ms` と `upstream_ms` は別の時計（ブラウザ・web サーバ）で測った所要時間なので、差は目安として読む。
- 名前検索は `GET /nodes`（`q` 指定時）で、トレース上は一覧表示と同じルートになる。区別は `bff.relay` の `operation` で付ける。
- `web.client_timing` が無いときは、ブラウザが応答を受け取る前に離れた（画面を閉じた・入力を続けて前の検索を捨てた）か、
  送信が失敗した。検索の結果は変わらない（計測の失敗は検索を止めない）。

### 一括処理は特定ファイルに帰属させない

取り込みジョブ・一括処理などは複数ファイルを 1 回で扱うため、その所要時間を特定のファイルのせいにしない。
バッチ単位（ジョブ単位）の遅さとして扱う。本文検索の所要時間も、ヒットした個々のファイルではなく検索 1 回の遅さとして扱う。

## 画面で起きたエラーを調べる

画面が落ちる・ボタンが効かないといったエラーは、web の標準出力に `event: "web.error.raised"` の JSON 1 行で残る
（形の定義は `web/src/lib/web-error.ts`）。外部のサービスは使わないので、外に送れないオンプレでも同じように動く。
画面の描画中に落ちたときは、利用者には日本語のエラー画面と「再試行」（読み込み直し）が出る（例外の文言は出さない）。

| `source` | 何が起きたか | どこで拾うか |
| --- | --- | --- |
| `render` | 描画中の例外。エラー画面が出た | `error.tsx`・`global-error.tsx` → `/api/client-error` |
| `uncaught` | ボタンなどの操作・タイマーの中の例外。画面は残っている | `window` の `error` → `/api/client-error` |
| `unhandled_rejection` | 受け手の無い Promise の失敗 | `window` の `unhandledrejection` → `/api/client-error` |
| `server_render` | サーバーでの描画の失敗 | `web/src/instrumentation.ts` の `onRequestError` |
| `api_5xx` | API 呼び出しに 5xx が返った。画面は残っている | `apiFetch`（`web/src/lib/api.ts`）→ `/api/client-error` |
| `api_network` | API 呼び出しの通信が切れ、応答を受け取れなかった | 同上 |

| 項目 | 中身 |
| --- | --- |
| `schema_version` | 記録の形式の番号（いまは 1） |
| `error_type` | エラーの種類（`TypeError` など、決まった語彙だけ）。語彙に無いものは `Other`、Error でない値は `NonError`。`api_*` には付かない |
| `method` | HTTP のメソッド（`api_*` だけ） |
| `status` | 応答の status（`api_5xx` だけ） |
| `inquiry_id` | 問い合わせ番号（`api_5xx` だけ）。中継（`/api/[...path]`）を通らない応答（CSV の取り込みなど）には付かない |
| `route` | 画面のひな形（`/drive/[id]` の形）。分からないとき（土台のレイアウトごと落ちた・実在しない画面など）は付かない |
| `file`・`line`・`column` | 起きた位置。`/_next/static/` 以下のファイル名と、圧縮後の行・列（ブラウザの記録だけ。`api_*` には付かない）。受けた web のビルドに実在するファイルのときだけ付く（更新の直後に、前の版を開いたままの画面で起きたもののうち、その JS が新しい版に無いものには付かない。同じ名前の JS が残っていれば付く）。JS を取得できたことをブラウザの履歴で確かめられないとき（取得の結果を返さないブラウザなど）も付かない |
| `src_file`・`src_line`・`src_column` | 上の位置を、ビルドの対応表（source map）で元に戻したもの。`src/` で始まる web/ からのパスと、行・列（1 から）。戻せないとき（下の「元の行が付かないとき」）は付かない |
| `digest` | Next.js が付けた番号（`server_render` だけ） |
| `release` | Web のコミット（イメージのビルドで `SHIKI_BUILD_COMMIT` を渡したときだけ） |
| `tab_id` | タブごとの使い捨ての番号（ブラウザの記録だけ）。同じタブで続けて起きたかを見る。利用者とは結び付かない |

**例外の文言・生の URL・クエリ・入力や文書の中身・利用者の ID は、どの項目にも入らない。** 文言には利用者の入力が
そのまま入ることがある（`JSON.parse` の失敗など）ため、伏せ字にしても残さない。

### 手順

1. **web の標準出力から引く。** コンテナのログをそのまま絞る。
   ```sh
   docker logs <web のコンテナ> 2>&1 | grep '"web.error.raised"'
   kubectl logs deploy/<web> | grep '"web.error.raised"'
   ```
   コンテナの標準出力を Loki に集めている環境なら、web のログに `| json | event="web.error.raised"`、画面で絞るなら
   `| route="/drive"`。リポジトリの Compose の監視構成（otel-collector）は OTLP で届いたログだけを Loki に送るので、
   標準出力を集める仕組みが別に要る。アプリ全体が落ちたときは `route` が付かないので、件数を見るときは画面で絞らない。
   新しい版で増えたかは `release` か `file`（名前にビルドのハッシュが付く）で分ける。
2. **位置を見る。** `src_file`・`src_line` が、落ちた元のファイルと行（`release` のコミットで開く。新しい main では行がずれる）。
   同じ場所で絞るなら `| json | src_file="src/components/…"`。付いていなければ `file`・`line`・`column` を見る
   （`chunks/app/` で始まれば、その画面のコード）。
3. **`server_render` は `digest` で引く。** Next.js 自身が同じ番号でエラーを標準エラー出力に書く（こちらには**例外の文言が
   入りうる**ので、写すときは中身を確かめる）。

### 元の行が付かないとき

対応表は web のビルドが `.next/source-maps`（イメージでは `/app/.next/source-maps`）に作り、受け口だけが読む
（`web/src/lib/source-position.ts`）。`/_next/static` の外なのでブラウザからは取れず、ソースの中身も入れていない。
次のときは `src_*` が付かない。記録そのものは落ちず、圧縮後の位置も、受け口の検査を通っていれば残る。

- 起きた場所が `src/` の外（`node_modules` の部品や Next.js の中）。画面のコードが渡した値が原因のこともあるので、`route` と
  `error_type` から当たりを付ける。
- `file` も付いていない（上の表のとおり。前の版の画面で起き、その JS が新しい版に無いときなど）。
- 画面と受け口の版（`release`）が違う（更新の直後に、前の版を開いたままの画面など）。改行やコメントだけの変更では JS の名前が変わらず、別の版の行が付いてしまうため戻さない。
  `SHIKI_BUILD_COMMIT` を渡さないビルドでは版を見分けられないので、更新の直後の記録では行がずれていることがある。
- 対応表が無い。`next dev` と、`SHIKI_SOURCE_MAPS=0` でのビルド（イメージなら同じ名前の `--build-arg`）では作らない。
- 対応表が壊れているか、読む上限（1 つの大きさ・1 分間に新しく読む数・読み込みを待つ数と時間）を超えた。

### API の失敗を、画面の記録から辿る

どの API かは画面の記録には載せない（URL には ID やクエリが混ざる）。`api_5xx` の行に `inquiry_id` があれば番号で引き、無ければ
（CSV の取り込みなど）下の「番号が無いとき」で候補を絞る。

**番号があるとき（`api_5xx`）**

1. **web の標準出力から API の失敗を引く。** 画面（`route`）・時刻・`release` で絞り、`inquiry_id` を控える。
   ```sh
   docker logs <web のコンテナ> 2>&1 | grep '"web.error.raised"' | grep '"api_5xx"'
   ```
2. **同じ番号で api の完了ログを引く。** `http.route`・status・所要時間・`trace_id` が分かる。
   ```sh
   docker logs <api のコンテナ> 2>&1 | grep '<番号>'
   ```
   Loki なら `| json | fields_inquiry_id="<番号>"`。失敗の理由は、同じ番号の `ERROR`・`WARN` の行に出ることが
   多いが、理由を出さない 5xx もある（データの読み取りの時間切れの 503 など）。そのときは `http.route` と所要時間から見当を付ける。
3. **トレースを開く。** Tempo で `{ trace:id = "<trace_id>" }` か `{ span.shiki.inquiry_id = "<番号>" }`。
4. **api の完了ログに無いとき**は、web の `bff.relay` を同じ番号で引き、`outcome` で分ける（「問い合わせ番号から調べる」の
   手順 2）。api に届いていないと言い切れるのは `upstream_unavailable` だけ。

**番号が無いとき（`api_network` と、番号の付かない `api_5xx`）**

`api_network` は応答を受け取れていないので、ブラウザは番号を知らない。1 件に決める鍵は無く、次の順で候補を絞る。

1. 記録の `ts`（失敗が web に届いた時刻。呼び出しを始めたのはその前）・`route`・`method` から、その画面が呼ぶ API の見当を付ける。
2. api の完了ログを、その時間帯と `http.route`・`method` で絞る。時間のかかる処理は、完了ログが画面の記録より後に出ることもある。
   **画面の記録の `status` では候補を外さない。** 専用の中継も、JSON でない 502・504 と接続の失敗を 503 に置き換えて
   返すので、api の完了ログの status と違うことや、完了ログが無いことがある。
3. `api_network` なら、同じ時間帯の web の `bff.relay` も見る（`client_aborted` は、応答の前にブラウザとの通信が切れたもの）。
   出る条件は「記録の在りか」の表。専用の中継は、どの場合も出さない。

**どちらにも見つからなくても、届かなかった・処理されなかったとは言えない。** 検索以外の操作では、api が応答した直後にブラウザとの
通信だけが切れても `bff.relay` は出ず（`outcome` が `upstream` のため）、api が処理の途中なら完了ログもまだ無い。
更新の操作は反映されていることがあるので、データか監査ログ（監査対象の操作なら）で確かめる。

読むときの注意:

- **web に届かない間の失敗は、記録も届かない**（送り先が同じ web なので）。残るのは、その 1 回の通信だけが切れたときなど。
  web が止まっている間の失敗も送った数に入るので、復旧した後の `api_network` はそのタブからは出ないことがある
  （`api_5xx` の枠は別。端末が通信できない間は数えない）。
- 4xx、呼び出し側の中断、画面の移動や再読み込みで切れた通信は記録しない。画面の移動は `pagehide` で見分ける（Chromium で
  確かめた。ほかのブラウザでは、移動で切れた通信が `api_network` に混ざることがある）。
- `route` は呼び出しを始めたときの画面。
- 同じ画面・同じ失敗（種類・メソッド・status）は 1 つのタブから 3 件まで、`api_5xx` と `api_network` はそれぞれ 5 件まで（下の 20 件の内数）。
  件数は失敗の回数ではない。api の完了ログで数えられるのは **api 自身が返した 5xx** だけで、中継が返した 503（api の停止中など）や、
  ブラウザと web の間で切れた通信は入らない。ブラウザから見た失敗の全体の回数は、これらの記録からは出せない。
- 5xx を受けた画面のコードが自分で投げた例外を誰も受け止めないと、`api_5xx` のほかに `unhandled_rejection` も 1 行出る
  （画面が案内を出せていない、という別の不具合）。通信の失敗は、受け止められなくても `api_network` の 1 行だけ。

### 数えるときの注意

- 同じエラー（種類・位置・画面のひな形が同じ）は、タブごとに 1 回だけ送る。位置が分からないものはまとめない。1 つのタブから送るのは 20 件まで。
  位置が分かるものは読み込み直しても増えない（同じ部品がビルドで複数の JS に複製されていると、その数までは分かれて出る）。**行の数は「起きた回数」ではなく、おおよそ「起きたタブの数」。**
  番号と送信済みの控えはタブを閉じるまで残る（同じタブでログインし直しても続き、タブを複製すると複製先にも写る）。
- サーバー描画の失敗はサーバー側だけが記録し、ブラウザからは送らない。ただし、同じ画面がサーバーでもブラウザでも
  落ちるときは別々の失敗なので、`server_render` と `render` が 1 行ずつ出る。
- 受け口はセッション Cookie の有無と同一オリジンだけを見る（検索の計測と同じ。有効性は確かめない）。急に増えたときは、
  利用者の画面以外から送られた可能性も考える。
- 画面には見えない失敗も `uncaught` に出ることがある（サーバーとブラウザの描画の食い違いを React が直したときなど）。

### 拾えないもの

- ログイン前の画面（セッションが無いので受け口が受けない）と、別オリジンで動くミニアプリ・スライドの砂箱の中のエラー。
- 画面の JavaScript が動き出す前の失敗（最初の JS が読み込めないなど）。
- 画面のコードが受け止めて案内を出しているもの。ただし API の 5xx と通信の失敗は `api_*` として残る（4xx は残らない）。
- 応答ヘッダを受け取った後、本文の途中で切れた通信（`api_network` にはならない）。
- `apiFetch` を通らない通信（`/auth/*`、購読の SSE、WebSocket など）の失敗。
- 送信の失敗。`navigator.sendBeacon` が無い・通信できないときは記録されない（画面の動きは変わらない）。
- `window` の `error` のうち例外の値が無いもの（ResizeObserver の通知・別オリジンのスクリプト）。画面のエラーではないので捨てる。
- route handler（`/api/*` の中継）の例外と、サーバーで Error ではなく文字列を投げたもの。

## 番号が無いときの調べ方

利用者の報告した時刻・操作から `http.route` と時間帯で絞る（TraceQL 例: `{ span.http.route = "/files/{id}" && duration > 2s }`）。
`/auth/*` と共同編集の WebSocket は rewrites の素通しで BFF の中継を通らないので、番号は付かない。

## できる範囲

- api の入口の span（`http_request`）で、ルート別の所要時間・status・5xx が見える。
- trace_id は常に api が発行し、その操作で残った記録（監査ログ・`rag_search_log`・LLM 会計 `llm_usage`・Langfuse）と
  突合できる。どの記録が残るかは操作による（下の表）。OTel を無効にした構成（`OTLP_ENDPOINT` が空。compose の既定）でも、
  api がリクエストごとに同じ形式（16 進 32 桁）で採番して、完了ログとその操作で残る記録に同じ値を載せる。
- span（Tempo の TraceQL での検索・内訳）は OTLP のエクスポートを有効にしたときだけ残る。既定構成で調べるときは、
  api の完了ログ（`request`）か監査ログの `trace_id` を起点にする（下の「既定構成での調べ方」）。

### 既定構成での調べ方（OTLP 無効）

完了ログは `docker compose logs shiki-server`（JSON の `fields.trace_id`）で探す（既定では Loki・Tempo は起動しない）。
その `trace_id` で引ける記録は、操作によって違う。どの操作でも全部が残るわけではない。

| 記録 | 残る操作 |
| --- | --- |
| 監査ログ（`audit_log.trace_id`） | 監査対象の操作（ファイル操作・共有・スレッド作成など） |
| `rag_search_log`（`trace_id` 列） | 本文検索（`POST /search`）、チャットの事前検索（古典 RAG）、エージェントの `doc_search`、ミニアプリ・ワークフローからの検索。名前検索では残らない |
| `llm_usage`（`trace_id` 列） | LLM を呼ぶ操作（チャットの発話・再生成・手動圧縮・自動タイトルなど）。名前検索・本文検索では残らない |
| Langfuse の trace（id ＝ trace_id） | LLM を呼ぶ操作のうち、Langfuse への送信に成功したもの（送信は best-effort。失敗・期限切れは server の warn ログに出る） |
- サンプリングは api 側だけで決める（`OTEL_TRACES_SAMPLER` / `OTEL_TRACES_SAMPLER_ARG`、既定は全量）。
- BFF が発行する問い合わせ番号から、Web の記録・ブラウザの受信時間（名前検索・本文検索）・api の完了ログと span を辿れる。

## まだできないこと（別 PR）

- api の `telemetry.trust_incoming_trace_context` の既定は `false` のまま。web 側の破棄は入ったので、上の
  「信頼境界」の 3 条件を環境ごとに確かめてから有効にする。
- 問い合わせ番号を画面に出してコピーさせる UI。いまは開発者ツールで応答ヘッダから取る。
- ブラウザ計測は名前検索・本文検索の 2 種だけ。ほかの画面の受信時間は測らない。
- 内部サービス（OpenFGA・Qdrant・ingestion-worker）への伝搬、認可・ストレージ・RAG・LLM・DB の子 span、
  ジョブ実行の継続。いまは api の span の中で何に時間を使ったかまでは見えない。

## 旧 `path` 属性からの移行

リポジトリ内のダッシュボード・アラート（`deploy/otel/grafana` は datasource の定義だけ）に旧 `path` を参照するものは無い。手元で作ったものがあれば次のように置き換える。

| 旧 | 新 |
| --- | --- |
| TraceQL `{ span.path = "/files/0f3a…" }` | `{ span.http.route = "/files/{id}" }`（個別 ID では絞れない。対象は監査ログで特定する） |
| Loki（JSON ログ）`\| json \| fields_path="…"`（完了ログ `request`）や `span_path="…"` | `\| json \| fields_http_route="/files/{id}"`（完了ログ `request` の `http.route`）や `span_http_route="…"` |
| 集計の `by (fields_path)` | `by (fields_http_route)`（ルート単位なので系列数も抑えられる） |
