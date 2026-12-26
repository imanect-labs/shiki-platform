# DB パフォーマンスの観測

Postgres のクエリ性能・vacuum 状況を見るための手順書。「遅い」と言われたとき、どこを順に見るか。

> 監視スタック全体の位置づけは [design.md](../design.md) §4.9。本書はその Postgres 部分の詳細。
> テーブル個別の autovacuum 設定は `migrations/0063_autovacuum_hot_tables.sql` が正。

## なぜ SaaS（pganalyze 等）を土台にしないか

pganalyze・Datadog DBM 等は良いツールだが、**中身は `pg_stat_statements` を読んでいるだけ**である。そして本プロダクトはオンプレ／エアギャップ配布を前提とするため、

- SaaS 版は顧客のクエリ形状（＝業務の形）を外部へ送る。持ち込めない。
- 通信自体が通らない環境がある。
- 自己ホスト版は有償かつ運用部品が増え、design.md §1 の「新規ステートフル依存ゼロ・部品点数最小」と衝突する。

よって **`pg_stat_statements` ＋ `auto_explain` ＋ `postgres_exporter` → 既存 Prometheus/Grafana** を正の構成とする。既に Prometheus・Grafana・Tempo・Loki が居るので、新しい監視基盤を足すのではなく Postgres の口を 1 つ生やすだけで済む。

自社クラウド環境に限って商用ツールを足すのは有りだが、**オンプレ顧客の障害調査で手札が無くなる**ため、正の手順は必ず OSS 側で完結させること。

## 起動

初回は、`deploy/compose/.env` に Grafana の管理者パスワードを設定してから、`deploy/compose` で起動する
（監視を起動したことがある環境では、次のコマンドを流さず、下の「稼働中の環境に設定を反映する」に従う）。

```bash
# .env: GRAFANA_ADMIN_PASSWORD=<推測できない値。例: openssl rand -hex 16 の出力。`$` と `%(` は使えない>
docker compose --profile observability up -d
```

`http://localhost:3001` を開き、ユーザー `admin`（`GRAFANA_ADMIN_USER` で変えられる）とそのパスワードでログインする。
開けないときは `docker compose logs grafana` を見る。パスワードが未設定か、使えない文字を含むなら、
Grafana だけが起動せず、その旨がログに出る。`.env` を直して `docker compose --profile observability up -d --no-deps grafana` を流す。

- **稼働中の環境に設定を反映する**（この設定の取り込み直後も、パスワードや公開先を変えたときも）: `.env` を直し、コンテナを作り直す。
  `docker compose restart` では旧設定のまま残る。
  監視のサービスだけを名指しし、`--no-deps` を付ける（付けないと、依存先の Postgres や、`OTLP_ENDPOINT` をコマンドで
  渡していた shiki-server まで作り直されることがある）。
  ```bash
  docker compose ps postgres                  # Up (healthy) であること（postgres-exporter の接続先）
  # loki-data volume が無い版から更新するなら、ここで先に下の「Loki のログを引き継ぐ」を行う
  docker compose --profile observability up -d --no-deps tempo loki prometheus postgres-exporter otel-collector grafana
  docker compose --profile observability ps   # PORTS 欄の公開先が 127.0.0.1（または指定した番地）になったこと
  ```
  Grafana の DB は volume に置いていないので、作り直すと画面で作ったダッシュボード・ユーザーは消える。残すものは先に書き出す
  （データソースは `deploy/otel/grafana/provisioning` から毎回作られる）。画面で変えたパスワードも `.env` の値に戻る。
- **Loki のログを引き継ぐ**（`loki-data` volume が無かった版から更新するときの 1 回だけ）: 以前の版はログをコンテナの中に
  置いていたので、そのまま作り直すと消える。残すなら、上の `up` の**前に** volume へ移す。以後は作り直しても残る。
  ```bash
  docker inspect -f '{{range .Mounts}}{{.Name}} {{end}}' "$(docker compose --profile observability ps -aq loki)"   # loki-data が出たら移行済み（以下は不要）
  docker compose --profile observability stop loki        # 書き込み途中のログをファイルへ出し切る
  docker compose --profile observability cp loki:/loki - \
    | docker compose --profile observability run --rm --no-deps -T --user root --entrypoint tar loki -x -C / -f -
  ```
  続けて上の `up` を流し、Grafana の Explore（Loki）で更新前の時刻のログが引けることを確かめる。
  作り直すと元のコンテナは消えるので、移す途中でエラーが出たら `up` へ進まない。
- **Loki のログの容量**: ログは `loki-data` volume に溜まり、既定（`LOKI_RETENTION=0s`）では自動で消えない。Postgres の
  volume と同じディスクに載る配備では、空きを使い切ると DB の書き込みも止まるので、次のどちらかを行う。
  - 保持期間を決める: `.env` に `LOKI_RETENTION`（24h 以上。例: `720h` で 30 日）を書き、
    `docker compose --profile observability up -d --no-deps loki` で反映する。期間を過ぎたログは既存の分も消え、戻せない。
    消えるのは期間を過ぎてすぐではなく、数時間後になる。
  - 消さずに使う: 使用量（`docker system df -v` の `shiki_loki-data`）とディスクの空き（`df -h`）を定期的に見る。
- **Docker Engine の版**: 監視のポートは、既定ではどれも `127.0.0.1` で待ち受ける。同じホストからだけ繋がる状態になるのは
  Docker Engine 28.0.0 以降（`docker version`）。それより古い版では、同じ L2 セグメントの別のホストから届くことがあるので
  （[Docker の説明](https://docs.docker.com/engine/network/port-publishing/)）、Engine を上げるか、ホストの FW で外からの到達を止める。
- **別の端末から見る**: まず SSH の転送を使う。設定を変えずに、暗号化された経路で見られる（`ssh -L 3001:127.0.0.1:3001 <ホスト>`）。
  公開先を変えるのは、次の 2 つを用意してからにする。監視のポートはどれも HTTP などの平文で受けるので、接続元の制限だけでは
  パスワードやトレースが暗号化されずに流れる。
  1. 接続元の制限（FW 等）
  2. 暗号化された経路: 暗号化された VPN の番地を `*_BIND` に指定する。または `*_BIND` は `127.0.0.1` のまま、同じホストの
     リバースプロキシで TLS を終端する

  `.env` で要るものだけを変えて、上の手順で反映する。`0.0.0.0`（全インターフェース）は使わない。

  | 変数 | 対象（ホスト側のポート） |
  |---|---|
  | `GRAFANA_BIND` | Grafana（3001） |
  | `OTEL_COLLECTOR_BIND` | OTel collector の受信（4317・4318）。使い方は [tracing.md](./tracing.md) の確認手順 |
  | `TEMPO_BIND` / `LOKI_BIND` / `PROMETHEUS_BIND` / `POSTGRES_EXPORTER_BIND` | Tempo（3200）・Loki（3100）・Prometheus（9090）・postgres-exporter（9187） |

  Grafana は compose の中のサービス名で各データソースに繋ぐので、Grafana を見るだけなら `GRAFANA_BIND` 以外は変えなくてよい。

- `pg_stat_statements` / `auto_explain` は `shared_preload_libraries` で読み込む（compose の `postgres` サービスに設定済み）。**後付けには再起動が要る。**
- 統計を読む extension は DB ごとに必要。`init-multiple-dbs.sh` が初回起動時に作る。**既存ボリュームでは再実行されない**ので、その場合は 1 回だけ手で:
  ```bash
  docker compose exec postgres psql -U postgres -d shiki \
    -c 'CREATE EXTENSION IF NOT EXISTS pg_stat_statements'
  ```
- Prometheus は `postgres-exporter:9187` を scrape する（`deploy/otel/prometheus.yml`）。

> **例外: CI の結合テスト（Coverage・Data ジョブ）だけは `auto_explain` を無効にする。** 両ジョブは
> `deploy/compose/docker-compose.ci-test.yml` を重ね、postgres を `auto_explain` 無し・`fsync` / `synchronous_commit` /
> `full_page_writes` を off・データは tmpfs で起動する（使い捨ての DB で、テストは観測機能に依存しないため）。
> `pg_stat_statements` は CI でも引き続き有効（読み込みと拡張の作成は上記のまま）。
> ローカル開発・compose-smoke・Web E2E・本番相当の構成は `auto_explain` を含め上記のまま常時有効で、本書の手順はそちらが前提。

## 1. どのクエリが DB を食っているか

```sql
SELECT calls,
       round(total_exec_time::numeric)             AS total_ms,
       round(mean_exec_time::numeric, 2)           AS mean_ms,
       round((100 * total_exec_time / sum(total_exec_time) OVER ())::numeric, 1) AS pct,
       query
  FROM pg_stat_statements
 ORDER BY total_exec_time DESC
 LIMIT 20;
```

> **`mean_exec_time` で並べてはいけない。** ワークフローの claim のように「1 回 1ms 未満だがワーカーが常時ポーリングする」クエリは平均では絶対に浮かんでこないが、合計では上位に来る。**「速いけど超高頻度」が DB を殺す**のが典型的な壊れ方で、平均値だけ見ていると一生気づけない。

リセットして期間を区切りたいとき: `SELECT pg_stat_statements_reset();`

## 2. 遅かった瞬間の実行計画

「本番では遅かったのに、後から手で流すと速い」を潰すための仕掛け。`auto_explain` が 200ms を超えたクエリの計画を Postgres のログへ吐く。

```bash
docker compose logs postgres | grep -A 30 "duration:"
```

`auto_explain.log_timing` は既定で **off** にしてある。ノード単位の計時はそれ自体が重く、`log_analyze` と併用する際に off にするのが定石だからである。行数とバッファ数は取れるので、計画の形（`Seq Scan` / `Sort` / `Bitmap` への退化）を見る用途には十分足りる。

## 2.5 このリクエストのどのクエリが遅かったか（トレース）

§1・§2 は集計（全リクエストの合計・閾値超え）で、「この 1 リクエストのどのクエリが遅かったか」は分からない。
`telemetry.otlp_endpoint` を設定して OTel を有効にすると、shiki-server は **SQL 1 本ごとに client span** を
リクエスト span の子として出す（`crates/api/src/telemetry/db_spans.rs`）。Tempo でリクエストのトレースを開くと、
クエリが実際の所要時間の長さの棒で並ぶ。

| 属性 | 中身 |
|---|---|
| span 名・`db.query.summary` | `SELECT documents` のような「操作 主たる表」 |
| `db.system.name` | `postgresql` |
| `db.operation.name` | `SELECT`・`INSERT`・`UPDATE`・`DELETE` など（`WITH` は本体の文の操作） |
| `db.collection.name` | `FROM`・`INTO`・`UPDATE` の直後の表名（副問い合わせ等で取れなければ無し） |
| `db.response.returned_rows` / `shiki.db.rows_affected` | 返した行数・更新した行数 |

- **SQL 本文とバインド値は載せない。** 文字列リテラル・ドル引用・コメントの中の語は表名として拾わない。sqlx が 1 秒超のクエリに出す WARN（SQL 本文付き）も OTel には送らない（ログには従来どおり出る）。同じ表への別のクエリを見分けたいときは、span の時刻で
  §2 の `auto_explain`・§1 の `pg_stat_statements` と突き合わせる。
- 親の span が無い（サンプルされていない）クエリ、たとえばバックグラウンドのポーリングは span にしない。
- span の数はリクエストあたりのクエリ数だけ増える。高負荷時に送信キュー（既定 2048 件）があふれると span が捨てられるので、`OTEL_TRACES_SAMPLER`（割合でサンプル）で量を絞るか、`OTEL_BSP_MAX_QUEUE_SIZE` でキューを広げる。
- 仕組みは sqlx が各クエリの終了時に出す `sqlx::query` イベント（経過時間つき）を受けて後付けで span を作るもので、
  呼び出し側の計装は要らない。`RUST_LOG` によるログの絞り込みは従来どおりで、SQL がログに出ることは無い。
- オーバーヘッドの計測: `DATA_BENCH=1 STORAGE_TEST_DATABASE_URL=… cargo test -p shiki-api --all-features --lib db_span_overhead -- --nocapture`

## 3. 掃除（vacuum）が追いついているか

```sql
SELECT relname, n_live_tup, n_dead_tup,
       round(100.0 * n_dead_tup / NULLIF(n_live_tup, 0), 1) AS dead_pct,
       autovacuum_count, last_autovacuum
  FROM pg_stat_user_tables
 ORDER BY n_dead_tup DESC
 LIMIT 20;
```

**`n_dead_tup` が増え続けているテーブルは掃除が負けている。** そのテーブルの partial index を使うクエリが道連れで劣化する（`step_execution` の `ready` index → ワークフローの claim が典型）。

`migrations/0063` の閾値はすべて初期値なので、ここを見ながら調整する。**アラートを張るならこの指標。**

使われていない index も同じビュー系で探せる。ただし **`idx_scan = 0` だけで削除候補にしてはいけない。**

- **制約検査のための index scan は `idx_scan` に加算されない。** 主キー・UNIQUE 制約を支える index は、実際に使われていても 0 のままになり得る（`pg_constraint.conindid` で除外する）。
- **統計はリセットからの累積値**。`pg_stat_database.stats_reset` を見て、十分に長い実運用期間を含んでいることを確認してから判断する。月次バッチしか使わない index は数日の観測では 0 に見える（`stats_reset` が NULL ならクラスタ作成以降リセットされていない）。

```sql
SELECT stats_reset, now() - stats_reset AS observed_for
  FROM pg_stat_database WHERE datname = current_database();

SELECT ui.relname, ui.indexrelname, ui.idx_scan,
       pg_size_pretty(pg_relation_size(ui.indexrelid)) AS size
  FROM pg_stat_user_indexes ui
  JOIN pg_index i ON i.indexrelid = ui.indexrelid
 WHERE ui.idx_scan = 0
   AND NOT i.indisunique                                    -- UNIQUE/PK を支える index を除く
   AND NOT EXISTS (SELECT 1 FROM pg_constraint c            -- 制約が依存する index を除く
                    WHERE c.conindid = ui.indexrelid)
 ORDER BY pg_relation_size(ui.indexrelid) DESC;
```

## 4. 今この瞬間 DB を詰まらせているのは誰か

```sql
SELECT application_name, state, wait_event_type, wait_event, count(*)
  FROM pg_stat_activity
 GROUP BY 1, 2, 3, 4
 ORDER BY count(*) DESC;
```

`application_name` は接続時に必ず設定してある（`shiki-server` / `shiki-admin`）。これが空欄だと全接続が `unknown` で並び、障害時に切り分けができない。

> **既知の限界**: ワークフローワーカーは shiki-server の in-process サブシステム（engine.md §1）で API と同一プールを共有するため、`application_name` では両者を区別できない。クエリ単位の切り分けは `pg_stat_statements` 側（クエリテキストで正規化される）で行う。

## 5. index の膨張を実測する

`n_dead_tup` は「掃除待ちの行」であって「index が膨らんでいるか」ではない。実サイズを見る:

```sql
SELECT indexrelname, pg_size_pretty(pg_relation_size(indexrelid)) AS size, idx_scan
  FROM pg_stat_user_indexes
 WHERE relname = 'step_execution'
 ORDER BY pg_relation_size(indexrelid) DESC;
```

**vacuum は index のエントリを回収するが物理サイズは戻さない。** 一度膨らんだ index を縮めるには `REINDEX CONCURRENTLY` が要る。

## 負荷テストで見る指標

負荷試験時に見るべきものは、HTTP のレスポンスタイムではない（ワークフローは非同期なので意味を持たない）。

| 指標 | なぜ |
|---|---|
| **step が ready になってから running になるまでの待ち時間（p50/p99）** | 「ワークフローが動き出さない」という体感に直結する SLI。アプリ側で計測して OTel に出す |
| run 投入から全 step 完了までの時間 | エンドツーエンド |
| `n_dead_tup` の推移 | 短時間の試験では絶対に出ない劣化。数時間走らせて初めて見える |

`claim` の並行スケーラビリティは `pgbench` のカスタムスクリプトで直接測れる。並行度を 1/4/8/16/32 と上げて、スループットが比例して伸びるか・どこで頭打ちになるかを見る。

```bash
pgbench -f claim.sql -c 32 -j 8 -T 60 -P 5 --no-vacuum
```

**backlog を意図的に深くしたシナリオを必ず含めること。** 実行待ちが 0 件の状態では、claim の計算量に関する問題は原理的に再現しない（#438 がまさにそれで、テストでも空いている本番でも見えなかった）。
