# ワークフローエンジン 実装マップ（用語集・設計解説・コード対応）

> 本書の位置づけ: [README.md](./README.md) が用語・概念の入口、[ir.md](./ir.md)/[engine.md](./engine.md)/[script.md](./script.md)
> が実装前（PR #120・2026-07-06）に書かれた設計の正本である。それらに対して本書は、
> **Phase 10 Stage A（issue #121・PR #126〜#153・全て main マージ済み）で実際に書かれたコード**に
> 用語・設計を接続する実装者向けドキュメントである。設計と実際のコードが食い違う場合は
> **コードを正**とし、確認できた差分は末尾 §8 に記録する（ドキュメントを陳腐化させないため）。
>
> 対象読者: 「ワークフローが動くとき、実際にどのファイルのどの関数が呼ばれるか」を知りたい実装者。
> 概念だけを知りたい場合は README.md §2/§4 で足りる。

## 1. 全体アーキテクチャ図

![ワークフローエンジン アーキテクチャ](./assets/architecture.svg)

（D2 ソース: [assets/architecture.d2](./assets/architecture.d2)。shiki の配色トークン
`web/src/app/globals.css` の oklch 値を sRGB 変換して使用。）

図の読み方（色 = 凡例）:

- **緑（トリガー）**: クライアントの run 起動 API 呼び出し、または Postgres に積まれた
  スケジュール/イベントが起点になる。
- **navy（コアエンジン）**: `shiki-server`（`crates/api`）が起動する `WorkflowRunLauncher` /
  `WorkflowWorker` / `Scheduler` と、`crates/workflow-engine` の `CapabilityNodeExecutor`。
- **青（チョークポイント）**: `StorageService` / `SearchService`(RAG) / `LlmGateway` /
  `Sandbox` / `SecretStore`。ワークフロー専用の権限チェックは存在せず、既存チョークポイントに
  合流するだけである。
- **オレンジ（認可）**: OpenFGA。**ただし通るのは `storage`/`rag`/`secret`/`skill`/`csv`/`data`/`workflow.start` の系統のみ**
  （`ProdNodePorts` が `AuthContext` を組んで渡す経路。`crates/api/src/workflow_runtime/ports.rs`
  の `storage_*`/`rag_search`/`resolve_secret`/`skill_resolve`/`csv_*`/`workflow_start`
  （`WorkflowRunLauncher::start_interactive` → `WorkflowStore::get_latest` が `ArtifactStore` で認可）、
  および `data_*` が使う `workflow_runtime/data_port.rs` の `DataPort::actor`。`AuthContext` の
  組み立ては `workflow_runtime/auth.rs` の `auth_ctx`）。`llm.invoke`/`http.request`
  は OpenFGA を経由せず、`scope_ceiling`・レート制限・宛先束縛（secret 経由の allowlist）・
  sandbox 制約でそれぞれ守られる（同ファイルの `http_send` は `auth_ctx` を呼ばない。
  `llm_invoke` は `auth_ctx` で組んだ `AuthContext` を `LlmGateway` に渡すが、これはテナント単位の
  制限・利用量の記録のためで、OpenFGA check は行わない）。
  `agent.invoke`（BUG-6）はループ（`workflow_runtime/agent_port.rs`）自体は権限を判断せず、道具の
  呼び出しをエンジンの `AgentToolGateway`（`nodes/agent_gateway.rs`・提示した道具か・scope 天井・
  宛先・監査）へ中継し、そこから `auth_ctx` でチョークポイント（storage・rag の OpenFGA）へ届く。
  図はこれらチョークポイントをまとめて描いているが、認可の掛かり方は一様ではない点に注意。
- **ピンク（script-runtime）**: QuickJS on wasmtime のエンジン自体は `crates/script-runtime` に
  gRPC over UDS サーバ実装（`server.rs`）を持つが、**Stage A の本番配線はこれを使っていない**。
  `spawn_workflow_runtime` から呼ばれる `build_prod_executor`（`crates/api/src/workflow_runtime/mod.rs:204`、
  エンジン注入は 256-259行）が `script_runtime::EngineHandle::shared()` を **shiki-server プロセス内**で
  取得して executor に渡し、`node_script_run`（`crates/workflow-engine/src/nodes/script.rs:41-`）が `spawn_blocking` から
  `engine.run` を直接呼ぶ **in-process** 経路である。プロセス分離によるサンドボックス化は
  Stage A では未接続（設計どおりの「別プロセス・資格情報ゼロ」を実現するには gRPC 配線への
  切替えが必要）。
- **グレー（Postgres）**: 次章で詳述する。

> 上記の通り、この図はワークフロー設計全体のデータフローを示す概念図であり、
> 「OpenFGA が全チョークポイントに掛かる」「script-runtime がプロセス分離されている」という
> 細部は Stage A の実際の配線とは異なる（設計上の目標ではあるが未実装）。正確な認可範囲・
> プロセス境界は本節の注記と §5 のトレースを参照すること。

## 2. Postgres の役割

ワークフローエンジンは **新しいステートフル依存を一切追加していない**（README.md §6 FAQ Q1）。
キュー・リーダー選出・冪等記録・イベント配送——本来なら Redis／メッセージブローカー／
Temporal のようなオーケストレータを要求しそうな役割を、すべて Postgres の行ロックと
UNIQUE 制約だけで実装している。これは「部品点数を増やすとエアギャップ配布・認可・
テナント分離が壊れる」という設計判断（README.md §6 Q1）の直接の帰結である。

### 2.1 テーブル一覧と役割

| テーブル | migration | 役割 | 冪等/排他の仕組み |
|---|---|---|---|
| `workflow_run` | `0016_workflow_run.sql:9` | run の正。`trigger_kind`（interactive/schedule/event）・`principal`・開始時にピンした `ir_snapshot` を持つ。 | PK `(tenant_id, run_id)`。version は開始時に固定し、実行中の IR 編集の影響を受けない。 |
| `step_execution` | `0016_workflow_run.sql:47` | step の正＝**チェックポイントの粒度**。`status`/`attempt`/`next_retry_at`/`wake_at`/`lease_owner`/`lease_expires_at`/`fencing_token`/`output`/`taken_ports` を持つ。 | PK `(tenant_id, run_id, step_path)`。`idempotency_key` 列に `wf:{tenant_id}:{run_id}:{step_path}` を保持。 |
| `run_event` | `0016_workflow_run.sql:95` | run の追記ログ（監査・再生用）。 | PK `(tenant_id, run_id, seq)` で `seq` 単調増加を強制し追記を exactly-once に潰す。 |
| `effect_journal` | `0016_workflow_run.sql:109`（`0020` で `reserved_at` 追加） | **チョークポイント側**の冪等記録。副作用の重複を抑える（PIT-31）。対象は **書込系の能力のみ**: `storage.write`（in-TX・`write_file_internal_idempotent`）と、cross-TX の `workflow.start`（`nodes/capability.rs:261-301` の `do_workflow_start`）・`csv.patch`・`csv.write`（同ファイル）・`data.write`（`nodes/capability_data.rs` の `journaled_data_write`）。「高々 1 回」が成り立つのは副作用と記録が同一 TX の `storage.write` だけで、cross-TX の書込は副作用の成功後・記録前にワーカーが止まると、予約の回収（300 秒）後に再実行され得る（§2.5）。`llm.invoke`/`agent.invoke`/`http.request` はこの journal を通らず at-least-once のまま（リース失効時に LLM 生成や sandbox 実行が再実行され得る）。 | PK `(tenant_id, idempotency_key)`。`result_summary` が NULL の間は「予約済み・実行中」を表す。 |
| `workflow_registration` | `0017_workflow_registration.sql:12` | ワークフローの有効化状態（enabled/disabled/suspended_reconsent）・同意済みスコープ集合。 | PK `(tenant_id, workflow_id)`。 |
| `workflow_trigger` | `0017:30` | IR から実体化したトリガ（schedule/event/interactive）。 | PK `(tenant_id, trigger_id)`。 |
| `workflow_delegation` | `0017:55` | 委譲台帳。`(delegator, scope, object_ref)` ごとに、どの FGA relation タプルを発行したかを記録。 | PK `(tenant_id, workflow_id, delegator, scope, object_ref)`。 |
| `schedule_occurrence` / `trigger_firing` / `scheduler_lease` | `0018_workflow_schedule.sql` | cron の 1 回の発火・イベントマッチの発火・リーダーリース。 | occurrence は PK `(tenant_id, workflow_id, trigger_id, scheduled_at)`（`0018:19`）で二重発火を防止。`trigger_id` まで含めるのは、同一 workflow に同時刻の schedule trigger が複数ある場合の発火/run 誤重複扱いを防ぐため。 |
| `concurrency_counter` / `wait_subscription` | `0019_workflow_concurrency.sql` | 同時実行数制御・wait(event) の購読（#178 で `control.wait` を実行・event は本表・timer は `step_execution.wake_at`）。 | — |
| `step_execution.status='waiting_map'` / `.input` | `0028_workflow_waiting_map.sql` | map の待機状態・要素ごと `each` / map メタ（#178 動的 fan-out）。 | — |
| `outbox_delivery` | `0021_outbox_delivery.sql:18` | 既存 `storage_event_outbox` への **2 人目のコンシューマ**を安全に追加するための配送台帳。 | PK `(consumer, event_id)`。 |
| `workflow_run.principal_kind` | `0022_workflow_principal_kind.sql` | run の実行主体種別（`user`/`workflow`）を列として追加。 | — |

### 2.2 「ワークキュー」としての Postgres — `FOR UPDATE SKIP LOCKED`

`WorkflowWorker` は外部キュー（SQS/Redis Streams 等）を使わず、`step_execution` テーブル自体を
ワークキューにしている。中心となるのは `RunStore::claim_ready_step`
（`crates/workflow-engine/src/run/store/claim.rs:136-152`。SQL 本体は同ファイル冒頭の `claim_ready_sql!` マクロ）の 1 本の SQL（全テナント横断版とテナント固定版の 2 本に展開される）:

```sql
UPDATE step_execution s SET status = 'running', lease_owner = $1,
       lease_expires_at = now() + ($2 || ' seconds')::interval,
       fencing_token = s.fencing_token + 1, attempt = s.attempt + 1,
       updated_at = now()
FROM (
    SELECT s2.tenant_id, s2.run_id, s2.step_path,
           r2.workflow_id, r2.org, r2.principal, r2.principal_kind, r2.input, r2.ir_snapshot
      FROM step_execution s2
      JOIN workflow_run r2 ON r2.tenant_id = s2.tenant_id AND r2.run_id = s2.run_id
     WHERE s2.status = 'ready' AND s2.next_retry_at <= now()
       AND NOT r2.cancel_requested
       -- テナント固定版はここに AND s2.tenant_id = $3 が入る
     ORDER BY s2.next_retry_at
       FOR UPDATE OF s2 SKIP LOCKED LIMIT 1
) picked
WHERE s.tenant_id = picked.tenant_id AND s.run_id = picked.run_id
  AND s.step_path = picked.step_path
RETURNING ...
```

`FOR UPDATE SKIP LOCKED` により、複数の `WorkflowWorker` インスタンス（並行数は
`WorkflowConfig.worker_concurrency`、`crates/api/src/workflow_runtime/mod.rs`）が同じ行を
取り合わない。claim が拾うのは **`ready` の step だけ**である。リース失効した `running` step
（ゾンビワーカー）の回収は claim に混ぜず、スケジューラ tick が呼ぶ `RunStore::reclaim_expired_leases`
（`run/store/claim.rs:190`、呼び出しは `workflow_runtime/mod.rs` の tick ループ）が `ready` へ戻す。
claim と同じクエリに `OR` で畳み込むと index の並び順が使えなくなり、claim のコストが実行待ち件数に
比例するため分けている（`claim.rs` 冒頭のコメント）。`attempt` は claim が無条件に +1 し、
「試行として数えない」経路（リース失効回収・並行上限の順番待ち `rate_limited`）が ready へ戻す
同一 UPDATE で -1 する。`fencing_token = s.fencing_token + 1`
は claim のたびに単調増加し、後続の書込みは「自分が claim した時点の fencing token と一致するか」
を検証してから通す（`crates/durable` の `fenced_finalize` と同型。README.md §6 Q1 が言う
「chat の generation_run 実装の延長」とはこの部分を指す）。

### 2.3 「ワーク分散の排他制御」としての Postgres — リーダーリース

cron tick とイベント relay は **単一インスタンスだけ**が回してよい（多重発火防止）。
これも専用の分散ロックサービス（etcd 等）を使わず、`scheduler_lease` テーブル 1 行への
CAS(compare-and-swap) UPSERT で実現する（`LeaderLease::acquire_or_renew`、
`crates/workflow-engine/src/scheduler/leader.rs:26-41`）:

```sql
INSERT INTO scheduler_lease (id, owner, expires_at)
VALUES (1, $1, now() + ($2 || ' seconds')::interval)
ON CONFLICT (id) DO UPDATE SET owner = $1, expires_at = now() + ($2 || ' seconds')::interval
WHERE scheduler_lease.owner = $1 OR scheduler_lease.expires_at < now()
RETURNING owner
```

`RETURNING owner` が自分の owner 名と一致すれば「自分がリーダー」。1 行の UPSERT が
アトミックに CAS を実現しており、複数の `shiki-server` プロセスが同時に起動していても
tick を実行するのは常に 1 プロセスだけになる。

### 2.4 「fan-out ポイント」としての Postgres — outbox の per-consumer 配送台帳

既存の `storage_event_outbox` は RAG relay が `processed_at` を立てて**破壊的に**消費する
単一コンシューマ設計だった。ワークフローのイベントトリガが 2 人目のコンシューマとして
同じ outbox を読むと、どちらかが `processed_at` を立てた瞬間にもう片方が取りこぼす。

この競合を避けるため、`outbox_delivery`（`migrations/0021_outbox_delivery.sql`）という
**配送台帳**を追加した。各コンシューマ（例: `"workflow"`）は自分がまだ配送していない行を
`NOT EXISTS` の反結合 + `FOR NO KEY UPDATE SKIP LOCKED` で claim し（採番行のロックで自分の並行を直列化する
コンシューマは `FOR KEY SHARE`＝互いの処理中の行を飛ばさない・`ClaimLock`）、配送後に `outbox_delivery` へ
1 行追記する。存在性ベースの claim なので commit 順に依存せず、後から commit された小さい id の
行も次スキャンで拾える。関数群は `crates/storage/src/event/` 配下:
`claim_undelivered`(`delivery.rs:32`)・`mark_delivered`(`delivery.rs:273`)・`register_consumer`(`delivery.rs:324`、初回登録時に
既存バックログを fast-forward)・`gc_delivered`(`gc.rs:94`、全コンシューマの配送が揃った行だけ GC)。
**生成側（emit_on）も、RAG relay が `processed_at` で ack する方式も変えていない** — Postgres の行ロックだけで
fan-out を追加した（RAG relay の claim のロックだけは `FOR NO KEY UPDATE` にしてある。両立するのは
`FOR KEY SHARE` で claim するコンシューマ（SSE の差分配信・統計・表の RAG 索引）で、同じ `FOR NO KEY UPDATE` の
workflow・ミニアプリとは引き続き競合し、互いの処理中の行を飛ばす）。

### 2.5 「exactly-once の代替」としての Postgres — effect_journal

ステップ実行は **at-least-once**（クラッシュ→リース失効→再実行がありうる）。これを
重複しにくくするのが `effect_journal` テーブルと `capability/journal.rs` の
`JournalDecision`（`Proceed` / `AlreadyDone(結果)` / `InProgress` / `DigestMismatch`）だが、
**実際にこの journal を通すのは書込系の能力のみ**: `storage.write`（in-TX・
`StorageService::write_file_internal_idempotent`）と、cross-TX の `workflow.start`（`nodes/capability.rs:261-301`）・
`csv.patch`・`csv.write`（同ファイル）・`data.write`（`nodes/capability_data.rs` の `journaled_data_write`）。
`idempotency_key`（`wf:{tenant_id}:{run_id}:{step_path}`。`run/model.rs:108-110`）と `op_digest`
（`sha256(api名 + 正規化パラメータ)`。`journal.rs:42-49`）の組で `INSERT ... ON CONFLICT
(tenant_id, idempotency_key)` を行い、同一キーでの再実行は記録済み結果を no-op で返す。
`result_summary` が NULL のままの行は「予約済み・副作用実行中」を意味し、
`RESERVATION_RECLAIM_SECS = 300`（`journal.rs:14`）を過ぎても NULL なら別ワーカーが再取得して
よいとみなす（`journal.rs` の `try_reclaim`）。このため **「高々 1 回」が成り立つのは、副作用と記録を
同一 TX で確定する `storage.write` だけ**である。cross-TX の書込（`workflow.start`・`csv.patch`・`csv.write`・
`data.write`）は、副作用の成功後・`journal.record` の前にワーカーが止まると結果が NULL のまま残り、
回収後に同じ書込が再実行され得る（重複を防げるかはポート側の冪等性に依存する）。
**`llm.invoke`/`agent.invoke`/`rag.search`/`http.request` はこの保護の対象外**で
at-least-once のまま（外部 `http.request` は `Idempotency-Key` ヘッダ注入支援のみの
best-effort、README.md §6 Q4）。リース失効直後の再実行では LLM 生成や sandbox 実行が
二重に走り得る点に注意。

### 2.6 横断規約

すべてのテーブルが `tenant_id` を PK 先頭に持つ複合キー（design.md #91 規約）。
これによりクロステナントの行ロック競合が起きず、`claim_ready_step` に
`tenant_scope: Option<&str>` を渡すとテナント単位でワーカーをシャーディングできる
（`run/store/claim.rs:140` 引数）。

## 3. 用語集（実装対応）

README.md §4 の用語集と同じ語を使う。ここでは各用語が **実際にどのコードにあるか** を付す。

| 用語 | 実装 |
|---|---|
| IR | `WorkflowIr` 構造体。`crates/workflow-engine/src/ir/mod.rs:29-57`（`ir_version, declared_scopes, triggers, nodes, edges, policies` 等）。 |
| run | `workflow_run` テーブル（`migrations/0016_workflow_run.sql:9`）。 |
| step / step_path | `step_execution` テーブル（同ファイル47行）。 |
| occurrence | `schedule_occurrence` テーブル（`migrations/0018_workflow_schedule.sql`）。 |
| 委譲（delegation） | `workflow_delegation` テーブル（`0017:55`）＋ fail-closed 検証 `DelegationStore::check_run_start`（`crates/workflow-engine/src/delegation.rs:359`）。呼び出しは `run/launcher.rs`。 |
| 実行主体（principal） | `NodeContext.principal` / `principal_kind`（`run/mod.rs:38-66`）。`AuthContext::for_workflow`（`crates/authz/src/context.rs:154-167`）が schedule/event run 用の workflow プリンシパルを組む。`PrincipalKind{User, Workflow}` は同ファイル20-28行。 |
| 宣言スコープ（declared_scopes） | `WorkflowIr.declared_scopes`（`ir/mod.rs`）。 |
| scope_ceiling | `NodeContext.scope_ceiling`。ゲートは `CapabilityNodeExecutor::check_ceiling`（定義は `nodes/exec.rs:114-117`。呼び出しは `execute` 内 317-329行で、制御ノード早期returnの直後・能力ディスパッチの直前）。 |
| 冪等キー | `idempotency_key()`（`run/model.rs:108-110`、`wf:{tenant_id}:{run_id}:{step_path}`・attempt 非依存）。 |
| effect_journal | `effect_journal` テーブル（`0016:109`）＋ `capability/journal.rs`（`JournalDecision`・`op_digest`）。 |
| fencing token | `step_execution.fencing_token` 列。`claim_ready_step`（`run/store/claim.rs:136`）が claim のたびに +1。 |
| 能力ゲートウェイ | `CapabilityNodeExecutor`（`nodes/exec.rs:36-49` 構造体・286-365行 `impl NodeExecutor`）。処理順は「制御ノード早期return → `check_ceiling` → 能力ごとのディスパッチ」。ディスパッチ先の手順は能力ごとに異なる: `llm.invoke`/`agent.invoke`/`http.request` は `rate_check`（`nodes/capability.rs:110-124`）を通す。`workflow.start`/`csv.patch`/`csv.write`/`data.write` は `effect_journal` を予約してから `NodePorts` を呼ぶ。`storage.write` は冪等キーと `op_digest` を `NodePorts::storage_write` に渡し、storage 側のトランザクション内で journal を処理する。読取系（`storage.read` 等）は journal を通さずに `NodePorts` を呼ぶ。成功時は最後に `audit.record` を呼ぶが、ポートエラーで早期 return した場合や、journal が `AlreadyDone`（記録済み結果をそのまま返す）・`InProgress`・`DigestMismatch` を返した場合は記録しない（scope_ceiling 外の拒否だけは `record_out_of_scope` で記録する）。 |
| NodePorts / ProdNodePorts | トレイト定義は `nodes/ports.rs:163-`（`storage_write/storage_read/storage_list/rag_search/llm_invoke/agent_invoke/http_send/resolve_secret/workflow_start/skill_resolve/csv_query/csv_patch/csv_write` の13メソッドと、既定実装つきの `data_list_tables/data_query/data_get/data_write`）。実装は `crates/api/src/workflow_runtime/ports.rs:31-52`（`ProdNodePorts`）、`auth_ctx`（`workflow_runtime/auth.rs:9-27`）が interactive/schedule・event で `AuthContext::new` と `AuthContext::for_workflow` を分岐。 |
| script-runtime | `crates/script-runtime`（`ScriptEngine::run`、`engine.rs:247-277`）。能力呼び出しの gRPC 双方向ストリームは `server.rs:66`（`execute`）/`142-217`（`drive_stream`）。 |
| WorkflowRunLauncher | `run/launcher.rs`（`WorkflowRunLauncher`・`LauncherError`）。interactive API・スケジューラ・イベント relay が共有するrun作成の唯一の入口。 |
| WorkflowWorker | `run/worker.rs`（`WorkerConfig`・`WorkflowWorker`）。 |
| LeaderLease / SchedulerStore | `scheduler/leader.rs:10-51` / `scheduler/store.rs`, `scheduler/cron.rs`（cron の読み方は `crates/cron5` の公開し直し・BUG-129）。 |
| outbox fan-out | `crates/storage/src/event/`（`delivery.rs` の `claim_undelivered`/`mark_delivered`/`register_consumer`、`gc.rs` の `gc_delivered`）＋ `outbox_delivery` テーブル（`0021`）。 |
| `crates/durable` | `crates/durable/src/`（`claim.rs`/`events.rs`/`pubsub.rs`/`spec.rs`）。claim/リース/fencing/`append_event`/`RedisPubSub` をテーブル非依存プリミティブとして提供。chat の `generation_run` 実装（Task 3.11・#82）の抽出。 |

## 4. クレート構成

| クレート | 役割 | 主なファイル |
|---|---|---|
| `crates/workflow-engine` | IR 検証・run/step 状態機械・能力ゲートウェイ・スケジューラ・委譲検証 | `ir/`（IR型・検証）・`run/`（launcher/worker/store/model/graph/readiness）・`nodes/`（exec/ports/capability/http/script/resolver）・`scheduler/`（leader/store/cron）・`capability/`（journal）・`control/`（branch/switch純関数）・`delegation.rs`・`vocab/`・`concurrency.rs`・`ratelimit.rs`・`retry.rs` |
| `crates/api`（`workflow_runtime` サブモジュール） | shiki-server 起動時の結線（`spawn_workflow_runtime`）・`NodePorts` の本番実装・run 起動/履歴 API | `workflow_runtime/mod.rs`（`spawn_workflow_runtime:264`・`relay_events:385-400`/`relay_events_batch:407-468`・`WorkflowConfig`）・`workflow_runtime/ports.rs`（`ProdNodePorts`）・`workflow_runtime/auth.rs`（`auth_ctx`）・`routes/workflows/runs.rs`（`start_workflow_run:53`・`get_workflow_run:249`） |
| `crates/durable` | claim/リース/fencing/追記イベントログの共有プリミティブ（chat と workflow で共有・キュー/状態機械は共有しない） | `claim.rs`・`events.rs`・`pubsub.rs`・`spec.rs` |
| `crates/cron5` | 5 つの欄の cron を標準の読み方（曜日は 0 と 7 が日曜）で解く写像の単一定義。ワークフローのスケジュールとミニアプリの B2 関数のスケジュールが共有する（BUG-95・BUG-129） | `lib.rs` |
| `crates/textenc` | 文章のバイト列の文字コードの判定（BOM → UTF-8 → 日本の文字コードの推定・確からしさが低ければ断る）と、元の文字コードでの書き戻しの単一定義。「ファイルを読む」・AI エージェントの窓読み・`csv.*`（tabular）・データの取り込み・web_fetch・社内文書の検索の取り込み（GAP-46）・チャットの AI のワークスペースのファイル（BUG-142）・ドライブのテキストの表示と編集（D-119）・`csv.write` の文字コード（D-120）が共有する（GAP-45） | `lib.rs`（`decode_text`・`encode_like`・`guess_any`） |
| `crates/script-runtime` | shiki script の非特権実行環境（QuickJS on wasmtime）・gRPC over UDS | `engine.rs`・`compile.rs`・`frames.rs`・`host.rs`・`server.rs`・`guest/` |
| `crates/storage` | outbox・オブジェクト/構造化データ・StorageService（チョークポイント） | `event/`（outbox fan-out 関数群。`delivery.rs`・`gc.rs`） |
| `crates/authz` | AuthContext・PrincipalKind・OpenFGA クライアント | `context.rs` |

## 5. 主要フローのトレース（コード引用付き）

「スケジュール実行が起動してから、能力ノードが 1 つチェックポイントされるまで」の実装トレース。
図§1 の navy/青/オレンジ/グレーの経路に対応する。

1. **cron tick**: `shiki-server` 起動時に `spawn_workflow_runtime`（`workflow_runtime/mod.rs:264`）が
   `LeaderLease`（`scheduler/leader.rs`）を持つループを detach タスクとして走らせる。
   `acquire_or_renew` が true を返したインスタンスだけが `tick_schedules` を実行する。
2. **占有 TX・冪等発火**: `schedule_occurrence` の PK `(tenant_id, workflow_id, trigger_id, scheduled_at)`
   制約で二重発火を防ぎつつ、`WorkflowRunLauncher` 経由で `workflow_run` を 1 行作る。
3. **SKIP LOCKED claim**: `WorkflowWorker`（`run/worker.rs:119` `claim_and_run_once`）が
   `RunStore::claim_ready_step`（`run/store/claim.rs:136`）を呼び、`step_execution` から ready な
   1 行を排他取得（§2.2）。
4. **NodeContext 構築**: `execute_and_advance`（`worker.rs:136-`）が claim 結果から
   `NodeContext`（`run/mod.rs:38-66`。`principal`/`principal_kind`/`scope_ceiling`/`trigger`/
   `node_outputs` 等）を組む（165-182行）。
5. **能力ゲートウェイ**: `CapabilityNodeExecutor::execute`（`nodes/exec.rs:287-`）が
   制御ノードを早期return → `check_ceiling` → 能力ごとのディスパッチ（外部 API 系は `rate_check`、
   cross-TX の書込系は `effect_journal` 予約して `Proceed` のときのみ副作用実行、`storage.write` は
   冪等キーと `op_digest` をポートに渡して storage 側 TX 内で journal 処理、読取系は journal なし）→
   `NodePorts` 経由でチョークポイント呼出 → 成功時のみ `audit.record`（ポートエラーの早期 return や
   journal の `AlreadyDone` では記録しない）。
6. **AuthContext 分岐**: `auth_ctx`
   （`workflow_runtime/auth.rs:9-27`）が `ec.principal_kind == "workflow"` なら
   `AuthContext::for_workflow`、そうでなければ `AuthContext::new(..PrincipalKind::User..)` を組み、
   `storage_*`/`rag_search`/`resolve_secret`/`skill_resolve`/`csv_*`/`workflow_start`/`data_*`（`DataPort::actor` 経由）が
   これをチョークポイントへ渡す。チョークポイント内部で通常どおり OpenFGA check が走る（ワークフロー専用の
   認可経路はない）。`llm_invoke` も `AuthContext` を `LlmGateway` に渡すが、テナント単位の制限・利用量の
   記録のためで OpenFGA check はない。**`http_send` は `auth_ctx` を呼ばない**（§1 の注記のとおり
   scope_ceiling・レート制限・宛先束縛で守る）。`agent_invoke` の道具は `AgentToolGateway` を通ってから
   `auth_ctx` でチョークポイントへ届く（BUG-6）。
7. **checkpoint**: 結果（`output`/`taken_ports`）を `step_execution` に単一 TX で書き込み、
   `readiness.rs` の純関数が後続 step の ready/skip を判定する。

## 6. e2e テストの読み方

`crates/api/tests/workflow_nodes_it.rs`（1001行）が本番 `CapabilityNodeExecutor` + `ProdNodePorts`
を実 Postgres + OpenFGA + RustFS に対して通す網羅テスト。`executor` ヘルパ（186行）が
`sandbox_client::FakeSandbox` と http allowlist を差し込んで本番 executor を組み立てる。

- `combined_pipeline_covers_many_node_types`（366行）: script → storage.write → storage.read →
  branch → {agent.invoke(FakeSandbox) / llm.invoke(stub)} → join → http.request（ローカル TCP
  サーバ・allowlist 127.0.0.1）→ storage.write という複合 DAG で dataflow・dead branch skip・
  agent の egress 遮断を確認。
- `switch_routes_to_list_or_llm`（480行）: switch ノードの list/llm ディスパッチ。
- `script_shiki_hostcalls_and_workflow_start_child`（537行）: script ノードから `Shiki.*` API と
  `workflow.start`（子ワークフロー起動）を呼ぶ経路。
- `rag_search_dispatch_denied_when_unconfigured`（596行）: `rag.search` は RAG 未構成環境では
  ディスパッチ/ゲートのみ検証（本体挙動は `crates/rag` 側が担保するため）。

## 7. Stage A の既知の未実装

正直に「まだ動かないもの」を明示する。

- ~~**`control.map` / `control.wait` の durable 実行**~~ **#178 で実装済み**: wait は
  `waiting_timer`(=`step_execution.wake_at`)／`waiting_event`(=`wait_subscription`) へ遷移し、スケジューラ
  tick（`RunStore::{wake_due_timers, expire_due_waits, wake_event_waits}`）が「ready に戻さず直接 terminal 化」
  で起床する。map は `waiting_map`＋要素スコープ前進（`run/store/map_region.rs`）で動的 fan-out→集約
  （fail_map/collect）。`unsupported_stage_a`（map/wait 分）は撤去。
- ~~**`on_error=continue`（エラーポート）**: 未実装。~~ **#179 で実装済み**: 失敗（リトライ枯渇後）を
  `error` ポート（`taken_ports={error}`・output に `{error:{code,message,retryable,node_id,attempt}}`）へ
  変換し、out 出エッジは dead で skip 伝播。error 解決済み failed step は run 成否に数えない（engine.md §4.5）。
- ~~イベントトリガの scope は親フォルダ完全一致のみ（祖先束縛は未実装）。~~ **#178 で実装済み**:
  `node_closure` 祖先束縛（サブフォルダ配下の書込も親束縛トリガで発火）＋filter 評価（fail-closed）＋
  event ペイロードの `$from trigger` 透過（run 入力に載せる）。同一マッチャが wait(event) も消し込む。
- **委譲の棚卸しジョブ（engine.md §6.3 の PIT-34 二段目）**: `DelegationStore::inventory`
  （`crates/workflow-engine/src/delegation.rs:425`）自体は実装済みだが、これを周期実行する
  runtime 配線が無い（呼び出しはテスト `delegation_it.rs` のみ）。委譲の fail-closed 停止は
  run 開始時チェック（一段目）のみで機能し、委譲者失権をバックグラウンドで検知する二段目は
  Stage A では動いていない。
- **script-runtime のプロセス分離**: `crates/script-runtime` は gRPC over UDS サーバを実装済みだが、
  本番配線（`spawn_workflow_runtime` → `build_prod_executor`）は `EngineHandle::shared()` で
  shiki-server プロセス内のエンジンを使う in-process 経路のみ（§1 参照）。script.md が前提とする「非特権別プロセス・資格情報ゼロ」の
  隔離は Stage A では未接続。
- **effect_journal の適用範囲**: 書込系（`storage.write`・`workflow.start`・`csv.patch`・`csv.write`・
  `data.write`）のみ。「高々 1 回」が成り立つのは in-TX の `storage.write` だけで、cross-TX の書込は
  予約の回収窓（300 秒）で再実行され得る（§2.5）。`llm.invoke`/
  `agent.invoke`/`http.request` は at-least-once のままで、リース失効時に再実行され得る
  （§2.5・§3 参照）。

## 8. 設計ドキュメントとの既知の差分（解決済み・反映済み）

README.md §8「human 承認待ちの提案」と engine.md §1.2/§6.6 に残っていた「提案」表記は、
Stage A 実装（2026-07-07）で**すべて解決済み**であることを確認し、2026-07-08 に本文へ反映した
（human 承認済み）。

1. **`crates/durable` の切り出しと名称** — 提案どおり切り出し、`crates/durable`
   （パッケージ名 `shiki-durable`）として実装済み（`Cargo.toml:202`）。README.md §8・
   engine.md §1.2 を「解決済み」に更新済み。
2. **OpenFGA relation モデリングの委譲** — 「既存 relation を再利用し、`workflow_delegation`
   テーブルでリンク管理する」案で確定・実装済み（`migrations/0017_workflow_registration.sql`
   冒頭コメント「human 承認」）。README.md §8・engine.md §6.6 を「解決済み」に更新済み。
3. **数値初期値** — `WorkflowConfig`（`workflow_runtime/mod.rs`）に
   `worker_concurrency`/`tick_secs`/`lease_secs`/`rate_capacity` 等の既定値が実装済み
   （`enabled: false` が既定で明示的な opt-in が必要）。README.md §8 を「解決済み」に更新済み。
