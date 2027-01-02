# DB 運用手順（大規模テーブルへの index 適用・fillfactor の反映）

migration に**書けない**、あるいは**書くと危険な** DB 作業をここへ集約する。個々の migration
コメントに散らすと、その migration を読んだ人にしか届かない（#448）。

対象は「既に大きく育った本番 DB」だけである。**新規 DB・CI・小規模環境では何もしなくてよい。**

§1 は migration 0062（#438）、§2 は migration 0063（#440）、§8 は migration 0175 を前提にする。どちらも未マージなら
その節はまだ効かない（対象の index / 設定が存在しない）。

関連: `docs/guides/db-observability.md`（何が遅いかを見つける側・#442。**未マージ**なので、
このファイルが無ければ先に #442 を入れる）・
[tenant-ops.md](./tenant-ops.md)（テナント運用）。

---

## 1. 大規模テーブルへの index 追加（デプロイ前に手で作る）

### なぜ手順が要るのか

通常の `CREATE INDEX` はビルド中、対象表への `INSERT` / `UPDATE` / `DELETE` をブロックする
（読みは通る）。数百万行のテーブルでは分単位になり得るので、起動時 migration
（`crates/api/src/main.rs` の `sqlx::migrate!`）の中で走ると、その間 run の遷移・claim・
heartbeat・副作用 journal の書込が止まる。ローリング更新中なら旧バージョンが動いたまま止まる。

### なぜ `CREATE INDEX CONCURRENTLY` を migration に書かないのか

**この経路では deadlock するため。** sqlx の migrator は**セッションレベルの advisory lock** を
保持したまま migration を適用する。一方 `CONCURRENTLY` は完了前に「実行中の全トランザクションの
終了」を待つ。複数インスタンスが同時起動すると循環する。4 並列での実測:

```text
40P01 deadlock detected
  Process A waits for ExclusiveLock on advisory lock; blocked by B.
  Process B waits for ShareLock on virtual transaction 6/46; blocked by C.
  Process C waits for ExclusiveLock on advisory lock; blocked by A.
```

つまり `CONCURRENTLY` を migration に置くと「短い書込ブロック」が「**起動時デッドロックで
アプリが上がらない**」に化ける。悪化なので採らない。

`-- no-transaction` を付けても解決しない。1 ファイルに複数ステートメントを書くと Postgres が
暗黙トランザクションを張るため `25001 CREATE INDEX CONCURRENTLY cannot run inside a transaction
block` になり、1 文に割っても上の advisory lock 問題は残る。

### 手順

**デプロイ前**に psql から、**単独セッションで 1 文ずつ**実行する。migration 側はすべて
`CREATE INDEX IF NOT EXISTS` なので、先に作ってあれば no-op になる。

```sql
-- #438 / migration 0062: step claim を ready 専用で O(1) にする index
CREATE INDEX CONCURRENTLY IF NOT EXISTS step_ready_global_idx
    ON step_execution (next_retry_at) WHERE status = 'ready';

-- #444 / migration 0064: 保持期間 GC の候補走査
CREATE INDEX CONCURRENTLY IF NOT EXISTS workflow_run_gc_idx
    ON workflow_run (tenant_id, finished_at)
    WHERE status IN ('succeeded', 'failed', 'cancelled');

CREATE INDEX CONCURRENTLY IF NOT EXISTS effect_journal_gc_idx
    ON effect_journal (tenant_id, created_at);

-- #829 / migration 0082 の audit_log_tenant_message_idx / audit_log_tenant_thread_idx は
-- migration 0115 が普通の列の索引に置き換えて落とす。0115 より前のバージョンへ入れるときだけ作る。
-- 0115 の事前作業は §6。

-- #879 / migration 0083: サイドバー履歴のピン留め一覧・スレッドの run を thread_id で引く
CREATE INDEX CONCURRENTLY IF NOT EXISTS thread_owner_pinned_idx
    ON thread (tenant_id, org, owner, pinned_at DESC)
    WHERE deleted_at IS NULL AND pinned_at IS NOT NULL;

CREATE INDEX CONCURRENTLY IF NOT EXISTS generation_run_thread_idx
    ON generation_run (tenant_id, thread_id, created_at);

-- #965 / migration 0108: ホームの「今日のこと」の承認待ちを actor で引く（承認待ちだけの部分索引）
CREATE INDEX CONCURRENTLY IF NOT EXISTS generation_run_waiting_actor_idx
    ON generation_run (tenant_id, actor)
    WHERE status = 'waiting_approval';
```

停止時間を取れる環境なら、事前作成せずにそのまま migration に任せてもよい（通常の
`CREATE INDEX` なので、構築の間だけ対象表への書込が止まる）。

**ドライブの `node` の索引（migration 0143 `node_shared_scan_idx`・0146 `node_name_scan_idx` と
`node_name_scan_desc_idx`・BUG-162・BUG-187）** も、上と同じ手順で事前に作れる（どれも `create index if not exists`）。
構築の間は `node` への書込（ドライブのアップロード・保存・移動・削除・名前の変更）が待たされるので、`node` が大きな
環境では事前に作るか、停止時間を取って当てる（読むのは止まらない）。

```sql
-- BUG-162 / migration 0143: ドライブの「共有されたもの」を更新の順に引く
CREATE INDEX CONCURRENTLY IF NOT EXISTS node_shared_scan_idx
    ON node (tenant_id, org, updated_at, id) WHERE deleted_at IS NULL;

-- BUG-187 / migration 0146: 名前の検索の候補を「フォルダー優先 → 名前の自然順 → id」に引く（昇順・降順で 1 本ずつ・#1040）
CREATE INDEX CONCURRENTLY IF NOT EXISTS node_name_scan_idx
    ON node (tenant_id, org, (kind <> 'folder'), (name COLLATE node_name_natural), id) WHERE deleted_at IS NULL;
CREATE INDEX CONCURRENTLY IF NOT EXISTS node_name_scan_desc_idx
    ON node (tenant_id, org, (kind = 'folder'), (name COLLATE node_name_natural), id) WHERE deleted_at IS NULL;
```

**会話の `thread` の索引（migration 0182 `thread_shared_scan_idx`・#649）** も同じ手順で事前に作れる。構築の間は `thread` への
書込（会話の作成・投稿・名前の変更・削除）が待たされるので、`thread` が大きな環境では事前に作るか、停止時間を取って当てる。

```sql
-- #649 / migration 0182: 自分に共有された会話を更新の順に引く
CREATE INDEX CONCURRENTLY IF NOT EXISTS thread_shared_scan_idx
    ON thread (tenant_id, org, updated_at, id) WHERE deleted_at IS NULL;
```

`node_name_scan_idx` と `node_name_scan_desc_idx` は ICU の照合（`node_name_natural`・migration 0110）で並べる。
Postgres の ICU の版が上がり、照合の版の違いを警告したら、この 2 本を作り直してから版を記録し直す（並びが比較と
ずれたままだと、名前の検索の続きで欠けることがある。見えないものが出ることはない）。

```sql
REINDEX INDEX CONCURRENTLY node_name_scan_idx;
REINDEX INDEX CONCURRENTLY node_name_scan_desc_idx;
ALTER COLLATION node_name_natural REFRESH VERSION;
```

途中で失敗すると**無効な index が残り、プランナに使われないまま書込コストだけ増える**。
必ず確認して落としてからやり直す。

```sql
SELECT indexrelid::regclass, indrelid::regclass
  FROM pg_index WHERE NOT indisvalid;

DROP INDEX CONCURRENTLY <上で出た index 名>;
```

進捗は `pg_stat_progress_create_index` で見える。

```sql
SELECT phase, blocks_done, blocks_total, tuples_done, tuples_total
  FROM pg_stat_progress_create_index;
```

---

## 2. `fillfactor` を既存データへ反映する

`ALTER TABLE ... SET (fillfactor = ...)`（migration 0063 / #440）は**既存のヒープページを
書き換えない**。新しい余白は以降の `INSERT` / `UPDATE` で作られるページにしか効かないので、
既に満杯のページに載っている行はしばらく HOT update にならず、**設定の効果が出ない**。

対象は「migration 0063 より前から存在し、かつ fillfactor を設定した」極小テーブル 2 つだけで、
いずれも数ページなので一瞬で終わる（`maintenance_schedule` にも fillfactor=50 を設定しているが、
0064 で新規作成される表なので最初から新しい fillfactor で書かれる＝対象外）。
どちらも `ACCESS EXCLUSIVE` を取り、かつトランザクション内で実行できないため migration には
置けない。**稼働中の DB で 1 度だけ**実行する。

```sql
VACUUM FULL concurrency_counter;
VACUUM FULL scheduler_lease;
```

ロックを避けたい場合は `pg_repack` でも同じ効果が得られる。新規 DB では最初から新しい
fillfactor でページが作られるので**何もしなくてよい**。

反映されたかは HOT update 率で確認する（`n_tup_hot_upd / n_tup_upd` が 1 に近ければ成功）。

```sql
SELECT relname, n_tup_upd, n_tup_hot_upd,
       round(100.0 * n_tup_hot_upd / nullif(n_tup_upd, 0), 1) AS hot_pct
  FROM pg_stat_user_tables
 WHERE relname IN ('concurrency_counter', 'scheduler_lease');
```

---

## 3. 実行履歴 GC の運用

保持期間は `tenant.workflow_retention_days`（初期値 90 日・範囲 1〜3650 日）。設定は
provisioner トークンで:

```bash
curl -X PUT "$API/admin/tenants/$TENANT/workflow-retention" \
  -H "Authorization: Bearer $PROVISIONER_TOKEN" \
  -H 'content-type: application/json' \
  -d '{"retention_days": 30}'
```

**短くする方向は次回の日次 GC で即座に効く。** 監査要件で履歴が要る場合は縮める前に退避すること。

GC は `workflow.enabled` と独立して動く（保持はコンプライアンス側の義務であり、新規実行の
可否とは別）。状態は 2 つのテーブルで見る。

```sql
-- 日次投入の台帳（last_enqueued_at が 24h 以上前なら次のポーリングで積まれる）
SELECT * FROM maintenance_schedule WHERE job_name = 'workflow_history_gc';

-- 投入済み/再試行待ちのジョブ（visible_at が未来なら失敗してバックオフ中）
SELECT id, attempts, max_attempts, visible_at FROM job_queue WHERE queue = 'workflow_gc';

-- 試行上限を超えて DLQ へ落ちたジョブ（last_error に理由が入る）
SELECT id, attempts, enqueued_at, last_error FROM job_queue_dead WHERE queue = 'workflow_gc';
```

削除件数は `実行履歴 GC を実行しました` のログ（`runs_deleted` / `journal_deleted` /
`truncated`）に出る。`truncated=true` が続く場合はバッチ上限に張り付いている＝流入が削除を
上回っているので、保持日数か `MAX_BATCHES`（`crates/workflow-engine/src/run/store/gc.rs`）を
見直す。

---

## 4. DB ロール: 実行時ロールと migration の所有者を分ける（#1030）

shiki-server は**実行時**と**migration** で別の接続を使う。superuser とテーブル所有者は RLS を迂回するので、
実行時は DML だけを持つ非 superuser のロールで接続する（RLS 段階導入の第 1 段）。

| 設定 | 接続するロール | 権限 |
| --- | --- | --- |
| `database.url`（`SHIKI__DATABASE__URL`） | `shiki_runtime` のメンバ（compose では `shiki_app`） | 全テーブルの SELECT / INSERT / UPDATE / DELETE・sequence の利用・`shiki_analyze` の実行 |
| `database.migrate_url`（`SHIKI__DATABASE__MIGRATE_URL`） | テーブルの所有者（migration を流すロール） | DDL |

- `migrate_url` が未設定なら、従来どおり `url` で migration を流す（単一ロールの構成）。`url` を実行時ロールに
  替えて `migrate_url` を付け忘れると、起動時の migration が権限不足で止まる（fail-fast）。
- `shiki_runtime`（NOLOGIN のグループロール）は migration 0113 が作る。migration の実行ロールに CREATEROLE が
  無い環境（マネージド Postgres 等）では、先に運用が作っておく:
  ```sql
  CREATE ROLE shiki_runtime NOLOGIN NOSUPERUSER NOBYPASSRLS NOCREATEDB NOCREATEROLE;
  ```
- ログイン用のロールは運用が作り、`shiki_runtime` のメンバにする（パスワードを migration に書かないため）:
  ```sql
  CREATE ROLE shiki_app LOGIN PASSWORD '...' IN ROLE shiki_runtime;
  GRANT CONNECT ON DATABASE shiki TO shiki_app;
  ```
  compose では `postgres-roles` サービス（`deploy/compose/postgres/runtime-role.sh`）が起動のたびに冪等に作る。
- **migration の所有者ロールを替えたとき**は、新しい所有者で既定権限を付け直す（既定権限は作ったロールごとに効く。
  付け忘れると、以後の migration で増えた表に実行時ロールが触れず、初回アクセスで 42501 になる）:
  ```sql
  ALTER DEFAULT PRIVILEGES FOR ROLE <新しい所有者> IN SCHEMA public
      GRANT SELECT, INSERT, UPDATE, DELETE ON TABLES TO shiki_runtime;
  ALTER DEFAULT PRIVILEGES FOR ROLE <新しい所有者> IN SCHEMA public
      GRANT USAGE, SELECT, UPDATE ON SEQUENCES TO shiki_runtime;
  ```
- 実行時の ANALYZE（構造化データのパーティションの統計・#986）は、PG16 ではテーブル所有者にしかできないため、
  `data_*` に絞った SECURITY DEFINER 関数 `shiki_analyze(regclass, skip_locked)` を経由する。
- 実行時ロールは `_sqlx_migrations`（migration の台帳）に触れない。

## 5. テナント表の RLS（#1067・段階導入の第 2 段）

migration 0114 は、`tenant_id` を持つテナント表に RLS を付ける（`ENABLE` と `FORCE`、ポリシー
`shiki_tenant_isolation`）。対象外は次の明示リストだけ（`crates/storage/tests/rls_it.rs` の `EXCLUDED` と一致）:

| 表 | 対象外の理由 |
| --- | --- |
| `data_*` | `tenant_int`・パーティション・プール分割の上にある。別の段で扱う |
| `outbox_delivery_seq` | `tenant_id` が NULL を取り得る（consumer 単位の採番） |
| `workflow_webhook_route` | Webhook の URL のトークンの sha256 からテナントを引く経路の表（migration 0173）。テナントの分からない要求から引くので対象外（[engine.md](../workflow/engine.md) §5.7.4）。鍵も URL の平文も持たない |

`audit_log`・`storage_event_outbox` は 0114 では対象外にし、migration 0115（#1074）で対象に入れた（§6）。

- **今は移行モード。** トランザクションのテナント文脈（`app.tenant_id`）が未設定なら従来どおり通し、設定されて
  いればその `tenant_id` の行だけを読み書きさせる。文脈は `storage::db_tenant::begin_tenant_tx`（または
  `set_tenant`）がトランザクション限り（`SET LOCAL` 相当）で設定する。既存の SQL は第 3 段でクレートごとに
  この実行器へ移し、全経路を移したら未設定を拒否する厳格モードへ切り替える。
- **テナント横断の保守処理**は `storage::db_tenant::begin_cross_tenant_tx(pool, "<purpose>")` を使う。
  トランザクションの中で `shiki_maintenance`（NOLOGIN・BYPASSRLS）に切り替え、`application_name` を
  `shiki:cross-tenant:<purpose>` にする（`pg_stat_activity` で追える）。
- **適用のタイミング。** 0114 は約 66 表の ACCESS EXCLUSIVE ロックを 1 トランザクションで取る。`lock_timeout`
  （5 秒）で打ち切るので全表が止まり続けることはないが、長いクエリやバッチが走っていると起動時の migration が
  失敗して再起動を繰り返す。負荷の低い時間帯にデプロイする。
- **`shiki_maintenance` の用意。** migration 0114 が作り、`shiki_runtime` に INHERIT FALSE / SET TRUE で付与する。
  BYPASSRLS のロールを作れるのは superuser（PG16 では CREATEROLE かつ自身が BYPASSRLS）だけで、付与にはこの
  ロールの ADMIN が要る。migration の実行ロールにその権限が無い環境では、0114 は NOTICE を出して作成・付与を
  飛ばす（migration は止まらない）。その場合は superuser（またはマネージド Postgres の管理ロール）で次を流す:
  ```sql
  CREATE ROLE shiki_maintenance NOLOGIN NOSUPERUSER BYPASSRLS NOCREATEDB NOCREATEROLE;
  GRANT shiki_maintenance TO shiki_runtime WITH INHERIT FALSE, SET TRUE;
  -- 以下は 0114 が飛ばした権限の付与（migration の所有者のロールで流す）
  GRANT USAGE ON SCHEMA public TO shiki_maintenance;
  GRANT SELECT, INSERT, UPDATE, DELETE ON ALL TABLES IN SCHEMA public TO shiki_maintenance;
  GRANT USAGE, SELECT, UPDATE ON ALL SEQUENCES IN SCHEMA public TO shiki_maintenance;
  REVOKE ALL ON TABLE _sqlx_migrations FROM shiki_maintenance;
  GRANT EXECUTE ON FUNCTION shiki_analyze(regclass, boolean) TO shiki_maintenance;
  -- 以後の migration で増える表と sequence にも付ける（既定権限は作ったロールごとに効く）
  ALTER DEFAULT PRIVILEGES FOR ROLE CURRENT_USER IN SCHEMA public
      GRANT SELECT, INSERT, UPDATE, DELETE ON TABLES TO shiki_maintenance;
  ALTER DEFAULT PRIVILEGES FOR ROLE CURRENT_USER IN SCHEMA public
      GRANT USAGE, SELECT, UPDATE ON SEQUENCES TO shiki_maintenance;
  ```
  移行モードのうちは、ロールが無くても既存の経路は壊れない（横断処理は文脈を設定しないだけで動く）。
  `begin_cross_tenant_tx` を使う経路だけがロールの切り替えで失敗する。BYPASSRLS のロールを作れない環境では、
  第 3 段の厳格化の前に横断処理の扱いを決め直す。
- **migration の所有者ロールを替えたとき**は、§4 の既定権限に加えて `shiki_maintenance` にも同じ既定権限を付け直す。
- **バックアップ（`pg_dump`）。** `pg_dump` は既定で `row_security = off` で読む。FORCE を付けたので、superuser でも
  BYPASSRLS でもない所有者（マネージド Postgres のマスタユーザ等）でダンプすると
  `query would be affected by row-level security policy` で失敗する。`--enable-row-security` を付ける
  （移行モードでは文脈が未設定なので全行が出る）か、BYPASSRLS のロールでダンプする。
- **新しいテナント表を足す migration** は、同じ `ENABLE` / `FORCE` / `CREATE POLICY shiki_tenant_isolation` を
  付ける（式は 0114 と同じ）。付け忘れは `crates/storage/tests/rls_it.rs` が落とす。RLS の付いた表に、leakproof で
  ない関数・演算子を含む式インデックス（jsonb の `->>` など）や GIN（leakproof でない演算子でしか引けないインデックス）を
  足したときも同じテストが落ちる。leakproof なものだけの式（`kind <> 'folder'` など）なら索引の条件に使える。
- psql で調べるとき、superuser は RLS を迂回する。アプリと同じ見え方を確かめるには `SET ROLE shiki_app` してから
  `SELECT set_config('app.tenant_id', '<tenant>', false)` する。

## 6. `audit_log`・`storage_event_outbox` の RLS（migration 0115・#1074）

RLS の付いた表では、leakproof でない演算子（jsonb の `->>`・`?`・`@>`、配列の `@>` 等）を含む条件を
インデックス条件に使えない。この 2 表は jsonb の式インデックスと GIN で引いていたので、0115 は引く値を
普通の列に写し、btree で引くように置き換えてから RLS を付ける。

| 表 | 追加する列・表 | 値の出どころ（挿入時のトリガで写す） |
| --- | --- | --- |
| `audit_log` | `meta_thread_id`・`meta_message_id` | `metadata ->> 'thread_id'` / `'message_id'` |
| `audit_cited_chunk`（新表・1 行 = 1 引用） | `audit_id`・`chunk_id`・`tenant_id`・`org`・`created_at` | `action = 'rag.search'` の `metadata -> 'cited_chunk_ids'` の各要素。親の削除で消える（`ON DELETE CASCADE`） |
| `storage_event_outbox` | `payload_event_type`・`payload_table_id` | `payload ->> 'event_type'` / `'table_id'` |

- **行数の多い環境ではデプロイ前に手で済ませておく。** 0115 は既存行を `UPDATE` / `INSERT` で埋め、索引を通常の
  `CREATE INDEX` で作る。列の追加で取る ACCESS EXCLUSIVE をコミットまで持つので、その間は 2 表の読み書きが
  止まる（目安: 各 20 万行で合計 15 秒ほど。監査画面の閲覧も待つ）。ロックは `audit_log` → `storage_event_outbox`
  の順に取り、`lock_timeout`（5 秒）を超えると migration が失敗して起動をやり直す。先に済ませておけば、
  0115 の該当部分は条件付きの `UPDATE`・`IF NOT EXISTS` なのでほぼ何もしない。手順は次のとおり
  （**単独セッションで 1 文ずつ**。列とトリガは 0115 と同じ定義を先に入れる）:
  ```sql
  -- 1) 列とトリガ（一瞬で終わる）。0115 の §1〜§3 の ALTER TABLE ... ADD COLUMN・CREATE FUNCTION・
  --    CREATE TRIGGER・CREATE TABLE audit_cited_chunk をそのまま流す。以後の挿入はトリガが埋める。
  -- 2) 既存行の埋め戻し。長いトランザクションを避けるため id の範囲で区切って繰り返す。
  UPDATE audit_log
     SET meta_thread_id = metadata ->> 'thread_id', meta_message_id = metadata ->> 'message_id'
   WHERE id BETWEEN :lo AND :hi
     AND ((metadata ? 'thread_id' AND meta_thread_id IS NULL)
       OR (metadata ? 'message_id' AND meta_message_id IS NULL));
  INSERT INTO audit_cited_chunk (audit_id, chunk_id, tenant_id, org, created_at)
  SELECT a.id, c, a.tenant_id, a.org, a.created_at
    FROM audit_log a, jsonb_array_elements_text(a.metadata -> 'cited_chunk_ids') AS c
   WHERE a.id BETWEEN :lo AND :hi
     AND a.action = 'rag.search' AND jsonb_typeof(a.metadata -> 'cited_chunk_ids') = 'array'
     AND c IS NOT NULL
  ON CONFLICT DO NOTHING;
  UPDATE storage_event_outbox
     SET payload_event_type = payload ->> 'event_type', payload_table_id = payload ->> 'table_id'
   WHERE id BETWEEN :lo AND :hi
     AND ((payload ? 'event_type' AND payload_event_type IS NULL)
       OR (payload ? 'table_id' AND payload_table_id IS NULL));
  -- 3) 索引（§1 と同じく CONCURRENTLY。失敗したら無効な索引を落としてやり直す）
  CREATE INDEX CONCURRENTLY IF NOT EXISTS audit_log_meta_thread_idx
      ON audit_log (tenant_id, org, meta_thread_id, created_at DESC, id DESC)
      WHERE meta_thread_id IS NOT NULL;
  CREATE INDEX CONCURRENTLY IF NOT EXISTS audit_log_meta_message_idx
      ON audit_log (tenant_id, org, meta_message_id, created_at DESC, id DESC)
      WHERE meta_message_id IS NOT NULL;
  CREATE INDEX CONCURRENTLY IF NOT EXISTS audit_cited_chunk_lookup_idx
      ON audit_cited_chunk (tenant_id, org, chunk_id, created_at DESC, audit_id DESC);
  CREATE INDEX CONCURRENTLY IF NOT EXISTS storage_event_outbox_table_change_idx
      ON storage_event_outbox (tenant_id, payload_table_id, payload_event_type, id)
      WHERE payload_table_id IS NOT NULL;
  ```
  旧索引（`audit_log_tenant_thread_idx`・`audit_log_tenant_message_idx`・`audit_log_cited_chunks_idx`・
  `storage_event_outbox_data_change_idx`）は 0115 が落とす。落とす前に新しいコードが動いている必要があるので、
  手で先に落とさない。
- **書込のコスト。** `audit_log` の挿入はトリガの分だけ重くなる（引用 3 件の `rag.search` で 1 行あたり約 0.1 ms）。
  `storage_event_outbox` は 1 行あたり数 µs。
- **jsonb を直接書き換えるとき**（手作業の修正など）も、`UPDATE OF metadata` / `UPDATE OF payload` でトリガが列を
  写し直す。`audit_cited_chunk` は挿入時にだけ作るので、`cited_chunk_ids` を書き換えたら手で直す
  （監査ログは追記専用なので、通常は起きない）。

## 7. PDF ブロックのページ索引（migration 0117）

`doc_block` は `page` に加え、provenance の最小・最大ページを `prov_page_min` / `prov_page_max` の
保存生成列へ写す。`prov` の挿入・更新に自動で追従する。通常のページ索引と、跨ページ・`page` 未設定の
行だけを持つ補助 btree 索引で候補を絞る。JSON のページ一致は RLS 後の残余条件で確認するので、
非連続の provenance の中間ページを返さない。RLS を無効化したり、JSON 関数を leakproof として宣言したりしない。

保存生成列の追加は既存行の計算と表の書き直しを伴う。索引作成も通常の `CREATE INDEX` で、
`doc_block` のロックを migration のコミットまで保持する。大量のブロックがある環境では、保守時間帯に
適用する。ロックの取得待ちは5秒で打ち切るが、取得後の実行時間はデータ量と環境に依存する。

---

## 8. ワークフローの表示名の照合の列と索引（migration 0175・shiki-test#110）

`artifact_version` に `display_key` 列・それを埋めるトリガー・現行版の埋め戻し・部分索引を足す。新規 DB・小さい DB
では起動時の migration がそのまま作る。大きな DB では**デプロイ前に下を順に流す**。migration は表に触る前にカタログを
見て、列とトリガーがあれば作らず、索引 `artifact_version_display_key_idx` があれば埋め戻しも索引作りもしない
（表のロックを取らず、表も読まない）。**索引は最後に作る**（索引があることを「埋め戻しが済んだ」印として使うため）。
どの段も何度流してもよい。

```sql
-- 1. 列・関数・トリガー（短い。列の追加は表を書き換えないが、一瞬だけ表のロックを取る）
ALTER TABLE artifact_version ADD COLUMN IF NOT EXISTS display_key text;
CREATE OR REPLACE FUNCTION artifact_version_display_key() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    NEW.display_key := btrim(NEW.body ->> 'display_name', E'\u0009\u000a\u000b\u000c\u000d\u0020\u0085\u00a0\u1680\u2000\u2001\u2002\u2003\u2004\u2005\u2006\u2007\u2008\u2009\u200a\u2028\u2029\u202f\u205f\u3000');
    RETURN NEW;
END
$$;
CREATE TRIGGER artifact_version_display_key
    BEFORE INSERT OR UPDATE OF body ON artifact_version
    FOR EACH ROW EXECUTE FUNCTION artifact_version_display_key();
-- （トリガーが既にあると CREATE TRIGGER は失敗する。そのときは飛ばしてよい）

-- 2. 既存の現行版を分割して埋める（0 行になるまで繰り返す。1 回 5,000 行）
UPDATE artifact_version v
   SET display_key = btrim(v.body ->> 'display_name', E'\u0009\u000a\u000b\u000c\u000d\u0020\u0085\u00a0\u1680\u2000\u2001\u2002\u2003\u2004\u2005\u2006\u2007\u2008\u2009\u200a\u2028\u2029\u202f\u205f\u3000')
  FROM (SELECT a.tenant_id, a.id, a.current_version
          FROM artifact a
          JOIN artifact_version v2
            ON v2.tenant_id = a.tenant_id AND v2.artifact_id = a.id AND v2.version = a.current_version
         WHERE v2.display_key IS NULL AND v2.body ? 'display_name'
         LIMIT 5000) t
 WHERE v.tenant_id = t.tenant_id AND v.artifact_id = t.id AND v.version = t.current_version;

-- 3. 埋め残しが 0 なのを確かめてから、索引をアプリを止めずに作る（psql から・単独セッションで）
SELECT count(*) FROM artifact a
  JOIN artifact_version v ON v.tenant_id = a.tenant_id AND v.artifact_id = a.id AND v.version = a.current_version
 WHERE v.display_key IS NULL AND v.body ? 'display_name';
CREATE INDEX CONCURRENTLY IF NOT EXISTS artifact_version_display_key_idx
    ON artifact_version (tenant_id, display_key)
    WHERE display_key IS NOT NULL;
-- 途中で失敗すると無効な索引が残る（無効でも migration は「済み」とみなすので、必ず作り直す）:
SELECT indexrelid::regclass FROM pg_index WHERE NOT indisvalid;
DROP INDEX CONCURRENTLY artifact_version_display_key_idx;
```

確かめ方: 上の埋め残しの数が 0、索引が有効（`pg_index.indisvalid`）。そのうえでデプロイすると、migration 0175 は
カタログを読むだけで終わる。埋め残しがあっても照合で見つからないだけで、壊れはしない（内部名での解決は従来どおり）。
戻すときは `DROP TRIGGER artifact_version_display_key ON artifact_version; DROP INDEX CONCURRENTLY
artifact_version_display_key_idx; ALTER TABLE artifact_version DROP COLUMN display_key;`。

### 開発用の DB で旧 0174 を当てていたとき（PR #1497 のブランチを動かした DB だけ）

この migration は PR #1497 のブランチでは一時 `0174_artifact_display_name_idx.sql` の名前で、main の
`0174_tenant_workflow_webhook.sql` と番号が重なったため 0175 に付け直した。preview・本番（main だけが載る）には
当たっていないが、そのブランチを手元で動かした DB には `_sqlx_migrations` の version 174 に旧ファイルの行が残り、
起動時に `VersionMismatch(174)`（main の 0174 と checksum が違う）で止まる。旧の行を消せば直る（列・トリガー・索引は
残り、0175 はカタログを見て何もしない。main の 0174 は次の起動で当たる）。何度流してもよい:

```sql
DELETE FROM _sqlx_migrations WHERE version = 174 AND description = 'artifact display name idx';
```

確かめ方: `SELECT version, description FROM _sqlx_migrations WHERE version IN (174, 175);` が
`174 | tenant workflow webhook`・`175 | artifact display name idx` になる。開発用の DB は作り直してもよい
（`.claude/skills/pr/scripts/dev-up.sh --reset-db`）。

---

## 9. チャットの承認の台帳の入れ替え（migration 0182）

0182 は新しい台帳 `run_approval_decision` を作るだけで、以前の台帳 `run_approval` は変えない（書き換え・索引の
作り直しは無い）。`generation_run` には外部キーを足す一瞬だけロックを取り、5 秒待っても取れなければ失敗して、次の起動で
やり直す。

### 入れ替え

1. 新しい版を起動する（起動時に 0182 が入る）。旧版の API とワーカーは以前の台帳を使い続けるので、順に入れ替えてよい。
2. 旧版をすべて止める。旧版のワーカーが承認待ちにしていた run は、リースが切れると新しい版が引き継ぎ、承認を求め直す。

入れ替えの間は、画面・API・ワーカーの版がそろわない組み合わせで承認の送信がエラーになるか、送っても進まないことがある
（新しい版のワーカーが、旧版の決定で操作を進めることはない）。入れ替えが終わってから画面を読み直し、承認し直す。
この間を無くしたいときは、旧版の API とワーカーを止めてから新しい版を起動する。

### 旧版への切り戻し

旧版は、自分の知らない migration が適用済みだと起動しない（sqlx の検査）。0182 の適用の記録だけを退避してから
旧版を起動する。**`run_approval_decision` は消さない**（承認の記録は監査に使う）。

2 つの版の台帳は引き継げないので、途中の run を旧版に続けさせない。旧版を起動する前に、終わっていない run をすべて
失敗で終わらせる（利用者は、切り戻しの後に発話し直す）。

```sql
-- 新しい版をすべて止めてから、migration の所有者で流す。退避先は専用のスキーマに置く（public に作ると、0113 の
-- 既定の権限で実行時ロールが読み書きできてしまう）。
BEGIN;
CREATE SCHEMA shiki_rollback_hold;
REVOKE ALL ON SCHEMA shiki_rollback_hold FROM PUBLIC;
CREATE TABLE shiki_rollback_hold.migration_0182 AS
    SELECT * FROM public._sqlx_migrations WHERE version = 182;
DELETE FROM public._sqlx_migrations WHERE version = 182;
-- 途中の run を旧版に引き継がせない
UPDATE public.generation_run
   SET status = 'failed', last_error = '旧版への切り戻し', lease_until = NULL,
       pending_approval = NULL, updated_at = now()
 WHERE status IN ('queued', 'running', 'waiting_approval');
COMMIT;
```

もう一度新しい版を入れる前に、記録を戻す（戻さないと、表が既にあるので 0182 が失敗する）。

```sql
BEGIN;
INSERT INTO public._sqlx_migrations SELECT * FROM shiki_rollback_hold.migration_0182;
DROP TABLE shiki_rollback_hold.migration_0182;
DROP SCHEMA shiki_rollback_hold;
COMMIT;
```

切り戻した旧版の承認は、以前の仕組みで動く（この入れ替えで直した点も元に戻る）。長く使い続けず、直した版を早く入れ直す。

0182 より後の migration も適用済みなら、それらの切り戻しの可否を先に確かめる。
