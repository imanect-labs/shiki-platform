//! レコード変更 outbox ＋ SSE 差分配信の結合テスト（Phase 15 Task 15.6・data-platform §9・PIT-70・PIT-73）。
//!
//! 実 Postgres（`STORAGE_TEST_DATABASE_URL`）＋実 OpenFGA（`OPENFGA_TEST_URL`）で実行する。
//! 配信は検証用に手動駆動（`StreamConfig::manual` ＋ `stream_tick`）にし、故障を注入する窓を
//! 決定的に作る。遅延の計測だけは本番と同じ常駐タスク（250 ms 窓）で回す。
//!
//! クライアントは `(record_id, rev)` で冪等に適用するモデル（[`Client`]）で表す
//! （data-platform §9.2 の契約。既知の `rev` 以下の upsert・手元に無い行の removed は捨てる）。

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::print_stderr,
    clippy::too_many_lines,
    clippy::cast_possible_truncation
)]

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use authz::client::{OpenFgaClient, OpenFgaConfig};
use authz::{AuthContext, AuthzClient, Principal, Relation};
use data::{
    BulkImportOptions, BulkImportRow, CmpOp, DataError, DataStore, FieldDef, FieldPolicy,
    FieldType, LinkCardinality, LinkDef, LookupDef, NewDataTable, PolicyExpr, PolicyOperand,
    RecordShareRole, RecordStream, RefResolver, RowPolicy, StreamConfig, StreamEvent,
    StreamMessage, StreamResetReason, TableSchema,
};
use serde_json::{json, Value};
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use sqlx::PgPool;
use uuid::Uuid;

struct AllowRefs;

#[async_trait]
impl RefResolver for AllowRefs {
    async fn user_exists(&self, _: &AuthContext, _: &str) -> Result<bool, String> {
        Ok(true)
    }
    async fn role_exists(&self, _: &AuthContext, _: &str) -> Result<bool, String> {
        Ok(true)
    }
    async fn file_readable(&self, _: &AuthContext, _: Uuid) -> Result<bool, String> {
        Ok(true)
    }
}

async fn setup() -> Option<(PgPool, Arc<dyn AuthzClient>)> {
    let Ok(db_url) = shiki_testenv::var("STORAGE_TEST_DATABASE_URL") else {
        eprintln!("STORAGE_TEST_DATABASE_URL 未設定のためスキップ");
        return None;
    };
    let authz = openfga().await?;
    let options: PgConnectOptions = db_url.parse().expect("db url");
    Some((connect_migrated(options).await, authz))
}

async fn connect_migrated(options: PgConnectOptions) -> PgPool {
    let pool = PgPoolOptions::new()
        .max_connections(10)
        .connect_with(options)
        .await
        .expect("Postgres へ接続できること");
    sqlx::migrate!("../../migrations")
        .run(&pool)
        .await
        .expect("マイグレーション適用");
    pool
}

async fn openfga() -> Option<Arc<dyn AuthzClient>> {
    let Ok(base_url) = shiki_testenv::var("OPENFGA_TEST_URL") else {
        eprintln!("OPENFGA_TEST_URL 未設定のためスキップ");
        return None;
    };
    let model: Value =
        serde_json::from_str(include_str!("../../authz/model/authorization-model.json"))
            .expect("model json");
    let config = OpenFgaConfig {
        base_url,
        store_name: format!("shiki-data-stream-test-{}", Uuid::new_v4()),
    };
    let fga = OpenFgaClient::connect(reqwest::Client::new(), &config, &model)
        .await
        .expect("OpenFGA 接続");
    Some(Arc::new(fga))
}

/// テスト専用のデータベース（マイグレーション済み）。outbox の GC を回すテストが使う。
///
/// GC（本番入口 `gc_delivered_registered`）は表全体を id 順に消すので、共有のデータベースでは他のテスト・
/// 他のテストバイナリが残した消せる行を先に消し終えるまで、このテストの行に届かない（CI の coverage
/// ジョブでは先に走ったバイナリの outbox が溜まっていて、30 秒で消し終わらず落ちた・#1360）。専用の
/// データベースなら、消す対象はこのテストの行だけになる。
struct IsolatedDb {
    admin: PgPool,
    name: String,
}

impl IsolatedDb {
    /// 専用のデータベースを作り、その pool と OpenFGA を返す（接続先が未設定ならスキップ）。
    async fn setup() -> Option<(PgPool, Arc<dyn AuthzClient>, Self)> {
        let Ok(base) = shiki_testenv::var("STORAGE_TEST_DATABASE_URL") else {
            eprintln!("STORAGE_TEST_DATABASE_URL 未設定のためスキップ");
            return None;
        };
        let authz = openfga().await?;
        let admin = PgPoolOptions::new()
            .max_connections(1)
            .connect(&base)
            .await
            .expect("Postgres へ接続できること");
        // 空のデータベースのマイグレーションは 1 回で約 4 千のロックを取り、ロック表は全データベースで共有なので、
        // 4 つ重なると既定の上限すれすれになる（溢れると `out of shared memory`）。1 つずつ流す。途中で落ちても、
        // 接続が閉じればロックは外れる。
        sqlx::query("SELECT pg_advisory_lock(hashtext('record_stream_it:migrate'))")
            .execute(&admin)
            .await
            .expect("migrate lock");
        let name = format!("shiki_record_stream_{}", Uuid::new_v4().simple());
        sqlx::query(&format!("CREATE DATABASE {name}"))
            .execute(&admin)
            .await
            .expect("create database");
        // 接続先・認証・TLS などの設定は元の URL のまま、DB 名だけを差し替える。
        let options: PgConnectOptions = base.parse().expect("db url");
        let pool = connect_migrated(options.database(&name)).await;
        sqlx::query("SELECT pg_advisory_unlock(hashtext('record_stream_it:migrate'))")
            .execute(&admin)
            .await
            .expect("migrate unlock");
        Some((pool, authz, Self { admin, name }))
    }

    /// `pool`（このデータベースへの pool）を閉じてからデータベースを消す。
    async fn drop_db(self, pool: &PgPool) {
        pool.close().await;
        sqlx::query(&format!("DROP DATABASE {} WITH (FORCE)", self.name))
            .execute(&self.admin)
            .await
            .expect("drop database");
    }
}

fn ctx(tenant: &str, user: &str) -> AuthContext {
    AuthContext::new(
        Principal {
            kind: authz::PrincipalKind::User,
            id: user.into(),
            email: None,
            groups: vec![],
            roles: vec![],
            tenant_id: Some(tenant.into()),
        },
        "acme".into(),
        authz::TenantId::parse(tenant).unwrap(),
    )
}

fn manual() -> StreamConfig {
    StreamConfig {
        manual: true,
        ..StreamConfig::default()
    }
}

/// `applicant = $user ∨ has_role(keiri)` の行述語と、keiri だけが読める `salary`。
fn expense_schema() -> TableSchema {
    let mut applicant = FieldDef::new("applicant", FieldType::UserRef);
    applicant.indexed = true;
    let mut status = FieldDef::new("status", FieldType::Select);
    status.options = vec!["draft".into(), "done".into()];
    status.indexed = true;
    TableSchema {
        fields: vec![
            applicant,
            FieldDef::new("title", FieldType::Text),
            FieldDef::new("salary", FieldType::Number),
            status,
        ],
        status_field: None,
        row_policy: Some(RowPolicy {
            read: PolicyExpr::Any(vec![
                PolicyExpr::FieldCmp {
                    field: "applicant".into(),
                    op: CmpOp::Eq,
                    value: PolicyOperand::UserId,
                },
                PolicyExpr::HasRole {
                    role: "keiri".into(),
                    subtree: true,
                },
            ]),
            write: None,
        }),
        field_policy: vec![FieldPolicy {
            field: "salary".into(),
            readable_by: PolicyExpr::HasRole {
                role: "keiri".into(),
                subtree: true,
            },
        }],
        aggregate_min_rows: None,
        fsm_ref: None,
        rag: None,
    }
}

/// alice（owner・keiri）・bob（editor・一般）・carol（viewer・keiri）。
struct Fx {
    store: DataStore,
    authz: Arc<dyn AuthzClient>,
    pool: PgPool,
    alice: AuthContext,
    bob: AuthContext,
    carol: AuthContext,
    table: Uuid,
}

async fn fixture(pool: PgPool, authz: Arc<dyn AuthzClient>, config: StreamConfig) -> Fx {
    let tenant = format!("t-{}", Uuid::new_v4());
    let alice = ctx(&tenant, "alice");
    let bob = ctx(&tenant, "bob");
    let carol = ctx(&tenant, "carol");
    let store = DataStore::new(pool.clone(), Arc::clone(&authz), Arc::new(AllowRefs))
        // テストごとに独立した台帳 consumer（＝ストリームの名前空間）を使う。同じバイナリの他テストの
        // リレー（手動・常駐の両方）がこのテストの outbox を先に採番して、故障注入の窓や位置の検証を
        // 崩さないようにする（本番は全レプリカで同じ名前・同じ consumer のリレーは採番行のロックで直列化）。
        .with_stream_config(StreamConfig {
            consumer: format!("data-stream-it-{}", Uuid::new_v4().simple()),
            ..config
        });
    // 新しい台帳 consumer の登録は既存の outbox を配送済みにする（他テストの滞留を背負わない）。
    store.register_stream_consumer().await.expect("consumer");
    let table = store
        .create_table(
            &alice,
            NewDataTable {
                name: "expense".into(),
                schema: expense_schema(),
            },
            None,
        )
        .await
        .expect("table");
    let obj = alice.ns().data_table(&table.id.to_string());
    authz
        .write_tuple(&bob.subject(), Relation::Editor, &obj)
        .await
        .unwrap();
    authz
        .write_tuple(&carol.subject(), Relation::Viewer, &obj)
        .await
        .unwrap();
    for u in [&alice, &carol] {
        authz
            .write_tuple(&u.subject(), Relation::Member, &alice.ns().role("keiri"))
            .await
            .unwrap();
    }
    Fx {
        store,
        authz,
        pool,
        alice,
        bob,
        carol,
        table: table.id,
    }
}

/// `(record_id, rev)` で冪等に適用するクライアント（data-platform §9.2）。
#[derive(Default)]
struct Client {
    rows: HashMap<Uuid, (i64, Value)>,
    /// 最後に受けた位置（サーバは昇順で送るので連続処理済みの位置＝`Last-Event-ID`）。
    last_id: Option<i64>,
    applied: usize,
    dropped: usize,
    raw: Vec<String>,
}

impl Client {
    fn apply(&mut self, m: &StreamMessage) {
        self.raw
            .push(format!("{} {}", m.event.name(), m.event.data_json()));
        match &m.event {
            StreamEvent::Upserted(u) => {
                let known = self.rows.get(&u.record.id).map(|r| r.0);
                let take = match known {
                    None => true,
                    Some(k) => u.record.rev > k || (u.derived && u.record.rev >= k),
                };
                if take {
                    self.rows
                        .insert(u.record.id, (u.record.rev, u.record.data.clone()));
                    self.applied += 1;
                } else {
                    self.dropped += 1;
                }
            }
            StreamEvent::Removed(r) => {
                if self.rows.remove(&r.record_id).is_some() {
                    self.applied += 1;
                } else {
                    self.dropped += 1;
                }
            }
            _ => {}
        }
        if let Some(id) = m.id {
            if !matches!(m.event, StreamEvent::Reset(_)) {
                self.last_id = Some(id);
            }
        }
    }
}

/// 受信済みのイベントを取り切る（短い待ちで来なければ終わり）。閉じたら `true`。
async fn drain(s: &mut RecordStream, c: &mut Client) -> (Vec<StreamMessage>, bool) {
    let mut out = Vec::new();
    loop {
        match tokio::time::timeout(Duration::from_millis(80), s.next()).await {
            Ok(Some(m)) => {
                c.apply(&m);
                out.push(m);
            }
            Ok(None) => return (out, true),
            Err(_) => return (out, false),
        }
    }
}

/// このテストのテナントの outbox を、このテストの台帳 consumer で全て採番し終えるまでリレーを回す。
///
/// 「1 回のリレーが 0 件を返した」は「残りが無い」を意味しない: 派生値の再配信は元の変更 1 件につき
/// 1 つのリレーだけが積むので、同じバイナリの**他テストのリレー（別の台帳 consumer）**が積んだ分は
/// その Tx のコミットまで見えず、claim は GC が掴んでいる行も飛ばす（`SKIP LOCKED`）。テナントの
/// 未採番が 0 になるまで回す。
async fn relay_all(fx: &Fx) {
    let ledger = fx.store.stream_config().consumer.clone();
    for _ in 0..2_000 {
        fx.store.relay_record_changes_once().await.expect("relay");
        let pending: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM storage_event_outbox o WHERE o.tenant_id = $1 \
               AND NOT EXISTS (SELECT 1 FROM outbox_delivery d \
                               WHERE d.event_id = o.id AND d.consumer = $2)",
        )
        .bind(fx.alice.tenant_id())
        .bind(&ledger)
        .fetch_one(&fx.pool)
        .await
        .expect("pending");
        if pending == 0 {
            return;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    panic!("outbox の採番が収束しない");
}

/// このテナントの outbox の保持期間切れ（時間の経過）を模擬し、**本番の GC 入口**で消す。消えた
/// このテナントの行数を返す。
///
/// [`IsolatedDb`] の上で呼ぶ（共有のデータベースでは GC が他のテストの行を先に消すので、このテストの行に
/// いつ届くかが他のテストの残した量で決まる）。専用のデータベースには他のリレー・GC・登録が無いので、
/// 1 回の GC で消し切れることを確かめる。登録済みの台帳 consumer（このテストのものと、マイグレーションが
/// 登録するもの）の配送と RAG の ack を済ませ、保持期間だけが GC を止める状態にしてから消す。
async fn expire_retention_and_gc(fx: &Fx) -> usize {
    let tenant = fx.alice.tenant_id();
    sqlx::query(
        "INSERT INTO outbox_delivery (consumer, event_id, tenant_id) \
         SELECT c.name, o.id, o.tenant_id FROM outbox_consumer c CROSS JOIN storage_event_outbox o \
         WHERE o.tenant_id = $1 ON CONFLICT (consumer, event_id) DO NOTHING",
    )
    .bind(tenant)
    .execute(&fx.pool)
    .await
    .unwrap();
    sqlx::query("UPDATE storage_event_outbox SET processed_at = now() WHERE tenant_id = $1")
        .bind(tenant)
        .execute(&fx.pool)
        .await
        .unwrap();
    // 時間の経過で保持期間を過ぎたものとする。
    sqlx::query(
        "UPDATE outbox_delivery SET retain_until = now() - interval '1 second' \
         WHERE tenant_id = $1 AND retain_until > now() - interval '1 second'",
    )
    .bind(tenant)
    .execute(&fx.pool)
    .await
    .unwrap();
    let ids: Vec<i64> =
        sqlx::query_scalar("SELECT id FROM storage_event_outbox WHERE tenant_id = $1")
            .bind(tenant)
            .fetch_all(&fx.pool)
            .await
            .unwrap();
    let mut tx = fx.pool.begin().await.unwrap();
    let deleted = storage::event::gc_delivered_registered(&mut tx, 10_000)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let left: i64 =
        sqlx::query_scalar("SELECT count(*) FROM storage_event_outbox WHERE id = ANY($1)")
            .bind(&ids)
            .fetch_one(&fx.pool)
            .await
            .unwrap();
    assert_eq!(
        left, 0,
        "保持期間を過ぎた行が GC される（{deleted} 件消えた）"
    );
    ids.len()
}

async fn tick(fx: &Fx) {
    relay_all(fx).await;
    fx.store.stream_tick().await.expect("tick");
}

fn upserts(ms: &[StreamMessage]) -> Vec<(Uuid, Value)> {
    ms.iter()
        .filter_map(|m| match &m.event {
            StreamEvent::Upserted(u) => Some((u.record.id, u.record.data.clone())),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn other_users_edit_reaches_the_grid_within_one_second() {
    let Some((pool, authz, db)) = IsolatedDb::setup().await else {
        return;
    };
    // 本番と同じ常駐タスク（250 ms 窓・既定設定）で計る。共有のデータベースでは、他テストの配信リレー（本番には
    // 無い、別名の台帳 consumer）と派生値の再配信の台帳（`data_stream_fanout`）で待ち合い、相手の Tx の長さまで
    // 計ってしまうので、専用のデータベースで計る。他のコンシューマの処理中でも届くことは
    // `edits_are_delivered_while_other_consumers_hold_the_same_rows` が確かめる。
    let fx = fixture(pool.clone(), authz, StreamConfig::default()).await;
    let mut s = fx
        .store
        .subscribe_records(&fx.bob, fx.table, None, None)
        .await
        .unwrap();
    let mut c = Client::default();
    let (ready, _) = drain(&mut s, &mut c).await;
    assert!(matches!(ready[0].event, StreamEvent::Ready(_)));
    let mut worst = Duration::ZERO;
    for i in 0..5 {
        let t0 = Instant::now();
        let rec = fx
            .store
            .create_record(
                &fx.alice,
                fx.table,
                json!({"applicant": "bob", "title": format!("t{i}"), "salary": 10}),
                None,
            )
            .await
            .unwrap();
        loop {
            let m = tokio::time::timeout(Duration::from_secs(2), s.next())
                .await
                .expect("1 秒以内に届く")
                .expect("open");
            c.apply(&m);
            if let StreamEvent::Upserted(u) = &m.event {
                if u.record.id == rec.id {
                    break;
                }
            }
        }
        worst = worst.max(t0.elapsed());
    }
    eprintln!("他ユーザーの編集が届くまでの最悪値: {worst:?}");
    assert!(worst < Duration::from_secs(1), "{worst:?}");
    drop(s);
    drop(fx);
    db.drop_db(&pool).await;
}

/// 配信と同じ outbox の行を処理する、別のコンシューマ。
const HOLDERS: [&str; 2] = ["台帳のコンシューマ", "RAG の relay"];

/// `holder` として claim し、`record` の変更の行を `tx` で掴む（処理中のコンシューマを模す）。
async fn hold_row(tx: &mut sqlx::PgConnection, holder: &str, record: Uuid) {
    let held = if holder == "RAG の relay" {
        storage::event::claim(tx, 1_000).await
    } else {
        storage::event::claim_undelivered(tx, "holder", 1_000).await
    }
    .unwrap();
    assert!(
        held.iter().any(|e| e.node_id == record),
        "{holder}が行を掴んでいる"
    );
}

/// 別のコンシューマが同じ変更を処理している最中（行ロックを持つ Tx が開いたまま）でも、次の 1 窓で届く。
///
/// 配信が相手の行を飛ばすと、相手の Tx が終わるまで窓ごとに 250 ms ずつ遅れ、重なると 1 秒を超える
/// （上の計測テストが時々落ちた原因・#1613）。時間ではなく「1 回の配信で届く」ことで確かめる。
#[tokio::test]
async fn edits_are_delivered_while_other_consumers_hold_the_same_rows() {
    let Some((pool, authz, db)) = IsolatedDb::setup().await else {
        return;
    };
    let fx = fixture(pool.clone(), authz, manual()).await;
    let mut s = fx
        .store
        .subscribe_records(&fx.bob, fx.table, None, None)
        .await
        .unwrap();
    let mut c = Client::default();
    drain(&mut s, &mut c).await;
    for holder in HOLDERS {
        let rec = fx
            .store
            .create_record(
                &fx.alice,
                fx.table,
                json!({"applicant": "bob", "title": holder}),
                None,
            )
            .await
            .unwrap();
        let mut tx = fx.pool.begin().await.unwrap();
        hold_row(&mut tx, holder, rec.id).await;
        fx.store.stream_tick().await.expect("tick");
        let (ms, _) = drain(&mut s, &mut c).await;
        assert!(
            upserts(&ms).iter().any(|(id, _)| *id == rec.id),
            "{holder}の処理中でも次の 1 窓で届く: {:?}",
            c.raw
        );
        tx.rollback().await.unwrap();
    }
    drop(s);
    drop(fx);
    db.drop_db(&pool).await;
}

#[tokio::test]
async fn invisible_rows_and_masked_columns_never_reach_the_stream() {
    let Some((pool, authz)) = setup().await else {
        return;
    };
    let fx = fixture(pool, authz, manual()).await;
    let mut sb = fx
        .store
        .subscribe_records(&fx.bob, fx.table, None, None)
        .await
        .unwrap();
    let mut sc = fx
        .store
        .subscribe_records(&fx.carol, fx.table, None, None)
        .await
        .unwrap();
    let (mut cb, mut cc) = (Client::default(), Client::default());
    drain(&mut sb, &mut cb).await;
    drain(&mut sc, &mut cc).await;
    let hidden = fx
        .store
        .create_record(
            &fx.alice,
            fx.table,
            json!({"applicant": "alice", "title": "秘密の件名", "salary": 987_654}),
            None,
        )
        .await
        .unwrap();
    let mine = fx
        .store
        .create_record(
            &fx.alice,
            fx.table,
            json!({"applicant": "bob", "title": "bob の件", "salary": 123_456}),
            None,
        )
        .await
        .unwrap();
    // 不可視の行の更新・削除も流れない。
    fx.store
        .update_record(
            &fx.alice,
            fx.table,
            hidden.id,
            json!({"title": "まだ秘密"}),
            1,
            None,
        )
        .await
        .unwrap();
    tick(&fx).await;
    let (mb, _) = drain(&mut sb, &mut cb).await;
    let (mc, _) = drain(&mut sc, &mut cc).await;
    // bob: 自分の行だけ・salary は無い。
    let ub = upserts(&mb);
    assert_eq!(ub.len(), 1, "{:?}", cb.raw);
    assert_eq!(ub[0].0, mine.id);
    assert!(ub[0].1.get("salary").is_none(), "マスク列は流れない");
    let all = cb.raw.join("\n");
    for leak in [
        hidden.id.to_string(),
        "秘密".into(),
        "987654".into(),
        "123456".into(),
    ] {
        assert!(
            !all.contains(&leak),
            "{leak} が bob のストリームに出た: {all}"
        );
    }
    // carol（keiri）: 両方・salary も見える。
    let uc = upserts(&mc);
    assert!(uc
        .iter()
        .any(|(id, d)| *id == hidden.id && d["salary"] == json!(987_654)));
    assert!(uc.iter().any(|(id, _)| *id == mine.id));
    assert_eq!(fx.store.stream_verify_drops(), 0);
}

#[tokio::test]
async fn visible_to_invisible_sends_removed_without_values() {
    let Some((pool, authz)) = setup().await else {
        return;
    };
    let fx = fixture(pool, authz, manual()).await;
    let r1 = fx
        .store
        .create_record(
            &fx.alice,
            fx.table,
            json!({"applicant": "bob", "title": "見える", "salary": 1}),
            None,
        )
        .await
        .unwrap();
    let r2 = fx
        .store
        .create_record(
            &fx.alice,
            fx.table,
            json!({"applicant": "bob", "title": "消える"}),
            None,
        )
        .await
        .unwrap();
    let mut s = fx
        .store
        .subscribe_records(&fx.bob, fx.table, None, None)
        .await
        .unwrap();
    let mut c = Client::default();
    drain(&mut s, &mut c).await;
    // REST で初期表示（グリッドの行）。
    for r in [&r1, &r2] {
        let got = fx
            .store
            .get_record(&fx.bob, fx.table, r.id, None)
            .await
            .unwrap();
        c.rows.insert(got.id, (got.rev, got.data));
    }
    // 可視 → 不可視（申請者を付け替える）と削除。
    fx.store
        .update_record(
            &fx.alice,
            fx.table,
            r1.id,
            json!({"applicant": "alice"}),
            1,
            None,
        )
        .await
        .unwrap();
    fx.store
        .delete_record(&fx.alice, fx.table, r2.id, 1, None)
        .await
        .unwrap();
    tick(&fx).await;
    let (ms, _) = drain(&mut s, &mut c).await;
    let removed: Vec<&StreamMessage> = ms
        .iter()
        .filter(|m| matches!(m.event, StreamEvent::Removed(_)))
        .collect();
    assert_eq!(removed.len(), 2, "{:?}", c.raw);
    for m in &removed {
        // record_id だけ（値を含まない・PIT-73）。
        let d = m.event.data_json();
        assert_eq!(d.as_object().unwrap().len(), 1, "{d}");
        assert!(d.get("record_id").is_some());
    }
    assert!(c.rows.is_empty(), "以後その行は表示されない");
    assert!(!c.raw.join("\n").contains("見える"));
    // 不可視 → 可視は新規出現として upsert。
    fx.store
        .update_record(
            &fx.alice,
            fx.table,
            r1.id,
            json!({"applicant": "bob"}),
            2,
            None,
        )
        .await
        .unwrap();
    tick(&fx).await;
    let (ms, _) = drain(&mut s, &mut c).await;
    assert_eq!(upserts(&ms).len(), 1);
    assert_eq!(c.rows.get(&r1.id).map(|r| r.0), Some(3));
}

#[tokio::test]
async fn resume_from_last_event_id_without_gaps_under_concurrent_commits() {
    let Some((pool, authz)) = setup().await else {
        return;
    };
    let fx = Arc::new(fixture(pool, authz, manual()).await);
    // carol（keiri）は全行が見える＝全ての位置にイベントが出る（欠落の検出が厳密になる）。
    let mut s = fx
        .store
        .subscribe_records(&fx.carol, fx.table, None, None)
        .await
        .unwrap();
    let mut c = Client::default();
    let mut seen: Vec<i64> = Vec::new();
    let (ready, _) = drain(&mut s, &mut c).await;
    let start = ready[0].id.unwrap();
    // 8 本の並行書込（作成と更新の混在）。
    let mut tasks = Vec::new();
    for w in 0..8 {
        let fx = Arc::clone(&fx);
        tasks.push(tokio::spawn(async move {
            for i in 0..6 {
                let r = fx
                    .store
                    .create_record(
                        &fx.alice,
                        fx.table,
                        json!({"applicant": "alice", "title": format!("w{w}-{i}")}),
                        None,
                    )
                    .await
                    .unwrap();
                fx.store
                    .update_record(&fx.alice, fx.table, r.id, json!({"title": "upd"}), 1, None)
                    .await
                    .unwrap();
            }
        }));
    }
    // 書込の途中で受けて、途中で切断する。
    for _ in 0..3 {
        tokio::time::sleep(Duration::from_millis(30)).await;
        tick(&fx).await;
        let (ms, _) = drain(&mut s, &mut c).await;
        seen.extend(ms.iter().filter_map(|m| m.id).filter(|i| *i > start));
    }
    let resume_at = c.last_id.unwrap();
    s.close();
    for t in tasks {
        t.await.unwrap();
    }
    // 再接続（Last-Event-ID）→ 最後まで。
    let mut s = fx
        .store
        .subscribe_records(&fx.carol, fx.table, Some(resume_at), None)
        .await
        .unwrap();
    for _ in 0..10 {
        tick(&fx).await;
        let (ms, _) = drain(&mut s, &mut c).await;
        seen.extend(
            ms.iter()
                .filter(|m| !matches!(m.event, StreamEvent::Ready(_)))
                .filter_map(|m| m.id),
        );
    }
    // 位置は 1 つずつ・穴なし（重複は再接続の境界で許す＝冪等に捨てられる）。
    let mut uniq = seen.clone();
    uniq.sort_unstable();
    uniq.dedup();
    assert_eq!(uniq.len(), 96, "8 本 × 6 件 × (作成 + 更新)");
    assert!(
        uniq.windows(2).all(|w| w[1] == w[0] + 1),
        "欠落なし: {uniq:?}"
    );
    assert_eq!(uniq[0], start + 1);
    // 手元の状態は REST と一致（全行 rev = 2）。
    assert_eq!(c.rows.len(), 48);
    assert!(c
        .rows
        .values()
        .all(|(rev, d)| *rev == 2 && d["title"] == "upd"));
}

#[tokio::test]
async fn beyond_retention_gets_stream_reset() {
    let Some((pool, authz, db)) = IsolatedDb::setup().await else {
        return;
    };
    let fx = fixture(
        pool,
        authz,
        StreamConfig {
            retention: Duration::from_millis(200),
            ..manual()
        },
    )
    .await;
    for i in 0..3 {
        fx.store
            .create_record(
                &fx.alice,
                fx.table,
                json!({"applicant": "alice", "title": format!("{i}")}),
                None,
            )
            .await
            .unwrap();
    }
    relay_all(&fx).await;
    tokio::time::sleep(Duration::from_millis(400)).await;
    let deleted = expire_retention_and_gc(&fx).await;
    assert!(deleted >= 3, "保持期間を過ぎた行は GC される: {deleted}");
    // 保持期間外の位置からの再開は stream.reset（黙って欠落させない）。
    let mut s = fx
        .store
        .subscribe_records(&fx.carol, fx.table, Some(1), None)
        .await
        .unwrap();
    let mut c = Client::default();
    let (ms, closed) = drain(&mut s, &mut c).await;
    assert!(
        matches!(
            ms[0].event,
            StreamEvent::Reset(data::StreamResetEvent {
                reason: StreamResetReason::Retention
            })
        ),
        "{:?}",
        c.raw
    );
    assert!(closed);
    // 保持期間内（最新）からは普通に繋がる。
    let head = ms[0].id.unwrap();
    let mut s = fx
        .store
        .subscribe_records(&fx.carol, fx.table, Some(head), None)
        .await
        .unwrap();
    let (ms, _) = drain(&mut s, &mut c).await;
    assert!(matches!(ms[0].event, StreamEvent::Ready(_)));
    db.drop_db(&fx.pool).await;
}

/// 配信のクラッシュ窓（data-platform §9.2 の表）それぞれで欠落が無く、重複は冪等に捨てられる。
#[tokio::test]
async fn crash_windows_lose_nothing_and_duplicates_are_idempotent() {
    let Some((pool, authz)) = setup().await else {
        return;
    };
    let fx = fixture(pool, authz, manual()).await;
    let mut c = Client::default();
    let mut s = fx
        .store
        .subscribe_records(&fx.carol, fx.table, None, None)
        .await
        .unwrap();
    drain(&mut s, &mut c).await;

    // ① 永続化（採番）の前にリレーが落ちる: claim した Tx がロールバックする。
    let r1 = fx
        .store
        .create_record(
            &fx.alice,
            fx.table,
            json!({"applicant": "alice", "title": "one"}),
            None,
        )
        .await
        .unwrap();
    // claim は `SKIP LOCKED` なので、他テストの台帳 consumer のリレーが同じ outbox 行を claim 中だと
    // その回は掴めない。r1 を掴んだ Tx が落ちるまで繰り返す（掴めずに巻き戻した回は何も変えない）。
    let mut crashed_with_r1 = false;
    for _ in 0..200 {
        let mut tx = fx.pool.begin().await.unwrap();
        storage::event::lock_consumer_seq(&mut tx, &fx.store.stream_config().consumer, None)
            .await
            .unwrap();
        let claimed = storage::event::claim_undelivered(
            &mut tx,
            &fx.store.stream_config().consumer,
            1_000_000,
        )
        .await
        .unwrap();
        let got = claimed.iter().any(|e| e.node_id == r1.id);
        tx.rollback().await.unwrap(); // ← クラッシュ
        if got {
            crashed_with_r1 = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(crashed_with_r1, "r1 を claim した Tx が落ちる");
    tick(&fx).await;
    let (ms, _) = drain(&mut s, &mut c).await;
    assert_eq!(upserts(&ms).len(), 1, "再 claim されて届く: {:?}", c.raw);
    assert!(c.rows.contains_key(&r1.id));

    // ② 永続化の後・SSE 送信の前に落ちる: 採番済みで、送る相手が居ない。
    let r2 = fx
        .store
        .create_record(
            &fx.alice,
            fx.table,
            json!({"applicant": "alice", "title": "two"}),
            None,
        )
        .await
        .unwrap();
    relay_all(&fx).await; // 永続化
    let resume = c.last_id.unwrap();
    s.close(); // ← 送信前に接続が落ちる
    tick(&fx).await; // 送信は失敗し、購読は片付く
    assert_eq!(fx.store.stream_subscriber_count(), 0);
    assert!(!c.rows.contains_key(&r2.id));
    let mut s = fx
        .store
        .subscribe_records(&fx.carol, fx.table, Some(resume), None)
        .await
        .unwrap();
    tick(&fx).await;
    drain(&mut s, &mut c).await;
    assert!(
        c.rows.contains_key(&r2.id),
        "Last-Event-ID 以降として再送される"
    );

    // ③ SSE 送信の後・クライアントの確認（位置の保存）の前に落ちる: 再接続で重複が来る。
    let before_save = c.last_id.unwrap();
    let r3 = fx
        .store
        .create_record(
            &fx.alice,
            fx.table,
            json!({"applicant": "alice", "title": "three"}),
            None,
        )
        .await
        .unwrap();
    tick(&fx).await;
    let (ms, _) = drain(&mut s, &mut c).await;
    assert_eq!(upserts(&ms).len(), 1);
    let applied = c.applied;
    s.close(); // ← 受けたが Last-Event-ID を保存できずに落ちた（位置は before_save のまま）
    let mut s = fx
        .store
        .subscribe_records(&fx.carol, fx.table, Some(before_save), None)
        .await
        .unwrap();
    tick(&fx).await;
    let dropped = c.dropped;
    let (ms, _) = drain(&mut s, &mut c).await;
    assert_eq!(upserts(&ms).len(), 1, "再送される（at-least-once）");
    assert_eq!(c.applied, applied, "重複は (record_id, rev) で捨てられる");
    assert_eq!(c.dropped, dropped + 1);
    assert_eq!(c.rows.get(&r3.id).map(|r| r.0), Some(1));
}

/// 番号の飛び（コミット順と採番順がずれた順序非依存のリレー）を受けても low-water mark は進めず、
/// 間の位置が埋まってから昇順に配信する。飛びの直後に切断しても再開で間が届く。
#[tokio::test]
async fn low_water_mark_never_skips_an_uncommitted_gap() {
    let Some((pool, authz)) = setup().await else {
        return;
    };
    let fx = fixture(pool, authz, manual()).await;
    let mut c = Client::default();
    let mut s = fx
        .store
        .subscribe_records(&fx.carol, fx.table, None, None)
        .await
        .unwrap();
    let (ready, _) = drain(&mut s, &mut c).await;
    let head = ready[0].id.unwrap();
    let ra = fx
        .store
        .create_record(
            &fx.alice,
            fx.table,
            json!({"applicant": "alice", "title": "a"}),
            None,
        )
        .await
        .unwrap();
    let rb = fx
        .store
        .create_record(
            &fx.alice,
            fx.table,
            json!({"applicant": "alice", "title": "b"}),
            None,
        )
        .await
        .unwrap();
    let ev = |rid: Uuid| {
        let pool = fx.pool.clone();
        async move {
            sqlx::query_scalar::<_, i64>(
                "SELECT id FROM storage_event_outbox WHERE node_id = $1 AND private_payload IS NOT NULL",
            )
            .bind(rid)
            .fetch_one(&pool)
            .await
            .unwrap()
        }
    };
    let (ea, eb) = (ev(ra.id).await, ev(rb.id).await);
    let ledger = fx.store.stream_config().consumer.clone();
    let stream = format!("{ledger}:{}", fx.table);
    // 順序非依存のリレーを模す: head+1 を採番した Tx A がコミットする前に、head+2 の Tx B がコミットする。
    // A は採番行のロックを取らない（実際のリレーは必ず取る）ので、配信の内部のリレーが A の行を claim して
    // A のコミットを待たないよう、A が行を `FOR UPDATE` で掴んで飛ばさせる。
    let mut a = fx.pool.begin().await.unwrap();
    sqlx::query("SELECT id FROM storage_event_outbox WHERE id = $1 FOR UPDATE")
        .bind(ea)
        .execute(&mut *a)
        .await
        .unwrap();
    let insert =
        "INSERT INTO outbox_delivery (consumer, event_id, tenant_id, delivery_seq, retain_until) \
                  VALUES ($1, $2, $3, $4, now() + interval '1 hour')";
    sqlx::query(insert)
        .bind(&stream)
        .bind(ea)
        .bind(fx.alice.tenant_id())
        .bind(head + 1)
        .execute(&mut *a)
        .await
        .unwrap();
    let mut b = fx.pool.begin().await.unwrap();
    sqlx::query(insert)
        .bind(&stream)
        .bind(eb)
        .bind(fx.alice.tenant_id())
        .bind(head + 2)
        .execute(&mut *b)
        .await
        .unwrap();
    for (e, tx) in [(ea, &mut a), (eb, &mut b)] {
        storage::event::mark_delivered(tx, &ledger, &[e])
            .await
            .unwrap();
    }
    sqlx::query("UPDATE outbox_delivery_seq SET next_seq = $2 WHERE consumer = $1")
        .bind(&stream)
        .bind(head + 3)
        .execute(&mut *b)
        .await
        .unwrap();
    b.commit().await.unwrap();
    // head+2 だけが見える状態: 飛び番では進めない（何も送らない）。A が未コミットの間は
    // テナントの未採番が 0 にならないので（A の台帳行が見えない）、採番し切る `tick` ではなく
    // 配信の 1 バッチだけを回す（内部のリレーは A が掴んでいる行を飛ばす）。
    fx.store.stream_tick().await.unwrap();
    let (ms, _) = drain(&mut s, &mut c).await;
    assert!(upserts(&ms).is_empty(), "飛び番の先を送らない: {:?}", c.raw);
    // 飛びを見た直後に切断し、受けた位置（head）から再開する。
    s.close();
    let mut s = fx
        .store
        .subscribe_records(&fx.carol, fx.table, Some(head), None)
        .await
        .unwrap();
    a.commit().await.unwrap();
    tick(&fx).await;
    let (ms, _) = drain(&mut s, &mut c).await;
    let ids: Vec<i64> = ms
        .iter()
        .filter(|m| matches!(m.event, StreamEvent::Upserted(_)))
        .filter_map(|m| m.id)
        .collect();
    assert_eq!(ids, vec![head + 1, head + 2], "間の位置が昇順で届く");
    assert!(c.rows.contains_key(&ra.id) && c.rows.contains_key(&rb.id));
}

/// 権限の剥奪: SSE は剥奪から TTL を過ぎて始まった最初のバッチまでに、更新を配らずに購読を閉じる（TTL を超えて
/// 配信が続かない）。REST は即時。共有解除は TTL を待たない。
#[tokio::test]
async fn revocation_stops_delivery_within_ttl_and_rest_is_immediate() {
    let Some((pool, authz)) = setup().await else {
        return;
    };
    let ttl = Duration::from_secs(1);
    let fx = fixture(
        pool,
        authz,
        StreamConfig {
            authz_ttl: ttl,
            ..manual()
        },
    )
    .await;
    let r = fx
        .store
        .create_record(
            &fx.alice,
            fx.table,
            json!({"applicant": "bob", "title": "x"}),
            None,
        )
        .await
        .unwrap();
    let mut s = fx
        .store
        .subscribe_records(&fx.bob, fx.table, None, None)
        .await
        .unwrap();
    let mut c = Client::default();
    drain(&mut s, &mut c).await;
    // テーブル権限の剥奪（OpenFGA を直接・世代は進めない＝TTL だけが頼り）。
    fx.authz
        .delete_tuple(
            &fx.bob.subject(),
            Relation::Editor,
            &fx.alice.ns().data_table(&fx.table.to_string()),
        )
        .await
        .unwrap();
    let revoked_at = Instant::now();
    // REST は TTL の影響を受けない（即時に拒否）。
    assert!(matches!(
        fx.store.get_record(&fx.bob, fx.table, r.id, None).await,
        Err(DataError::NotFound)
    ));
    // TTL が切れるまで配信を回し続け、止まったバッチを確かめる。購読の材料は剥奪より前（購読の開始時）に
    // 解決したので、材料の期限（解決時刻 + TTL）は「剥奪の時刻 + TTL」より前に来る。配信の判定はバッチの
    // 先頭で材料を確かめてから行うので、**開始時刻が剥奪から TTL 以上後のバッチは、どれも配信せずに購読を
    // 閉じなければならない**。それより前に始まったバッチでも、材料の期限を過ぎていれば閉じてよいが、
    // 閉じるバッチは開始時刻を問わず更新を配らない（材料の確認より先に配信が走る回帰を捕まえる）。
    //
    // 止まるまでの経過時間（壁時計）では判定しない: バッチの間隔は、このループの 1 周（更新・他テストの
    // リレーが掴んだ行を待つ `relay_all`・受信待ち）で決まり、負荷の高い CI では 1 周が数百 ms に延びる。
    // TTL の直前のバッチの次が TTL を大きく過ぎて始まっても、それはテストの刻みであって配信の遅れではない
    // （#1608: TTL 1 s に対し、止めたバッチの開始が 1.5〜1.6 s だった）。
    let mut seq = 1;
    let stopped = loop {
        fx.store
            .update_record(
                &fx.alice,
                fx.table,
                r.id,
                json!({"title": format!("v{seq}")}),
                seq,
                None,
            )
            .await
            .unwrap();
        seq += 1;
        relay_all(&fx).await;
        let tick_started = revoked_at.elapsed();
        fx.store.stream_tick().await.unwrap();
        let (ms, closed) = drain(&mut s, &mut c).await;
        if tick_started >= ttl {
            assert!(
                upserts(&ms).is_empty(),
                "TTL を超えて配信が続かない（{tick_started:?}）"
            );
            assert!(
                closed,
                "TTL を過ぎて始まったバッチで購読が閉じる（{tick_started:?}）"
            );
        }
        if closed {
            // 閉じたバッチで届くのは認可の変化による reset だけ（更新は届かない）。
            assert!(
                !ms.is_empty()
                    && ms.iter().all(|m| matches!(
                        m.event,
                        StreamEvent::Reset(data::StreamResetEvent {
                            reason: StreamResetReason::AuthzChanged
                        })
                    )),
                "購読を閉じたバッチは更新を配らず reset だけを送る（{tick_started:?}）: {:?}",
                c.raw
            );
            break tick_started;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    eprintln!("剥奪から配信停止（を判定したバッチの開始）まで {stopped:?}（TTL {ttl:?}）");

    // 共有解除・ロール変更は世代で即時（TTL を長くしても待たない）。
    let fx2 = fixture(
        fx.pool.clone(),
        Arc::clone(&fx.authz),
        StreamConfig {
            authz_ttl: Duration::from_hours(1),
            ..manual()
        },
    )
    .await;
    let shared = fx2
        .store
        .create_record(
            &fx2.alice,
            fx2.table,
            json!({"applicant": "alice", "title": "共有"}),
            None,
        )
        .await
        .unwrap();
    let target = storage::ShareTarget::User { id: "bob".into() };
    fx2.store
        .share_record(
            &fx2.alice,
            fx2.table,
            shared.id,
            &target,
            RecordShareRole::Viewer,
            None,
        )
        .await
        .unwrap();
    let mut s = fx2
        .store
        .subscribe_records(&fx2.bob, fx2.table, None, None)
        .await
        .unwrap();
    let mut c = Client::default();
    drain(&mut s, &mut c).await;
    let t0 = Instant::now();
    fx2.store
        .unshare_record(
            &fx2.alice,
            fx2.table,
            shared.id,
            &target,
            RecordShareRole::Viewer,
            None,
        )
        .await
        .unwrap();
    tick(&fx2).await;
    let (ms, closed) = drain(&mut s, &mut c).await;
    assert!(closed, "共有解除で購読ごと落ちる: {:?}", c.raw);
    assert!(matches!(ms.last().unwrap().event, StreamEvent::Reset(_)));
    assert!(
        t0.elapsed() < Duration::from_secs(5),
        "TTL（1 時間）を待たない"
    );
    // ロール変更（テナント全体の世代）も同じ。
    let mut s = fx2
        .store
        .subscribe_records(&fx2.carol, fx2.table, None, None)
        .await
        .unwrap();
    let mut c = Client::default();
    drain(&mut s, &mut c).await;
    tick(&fx2).await; // 世代の基準を取る
    fx2.authz
        .delete_tuple(
            &fx2.carol.subject(),
            Relation::Member,
            &fx2.alice.ns().role("keiri"),
        )
        .await
        .unwrap();
    fx2.store
        .notify_authz_changed(&fx2.carol, None)
        .await
        .unwrap();
    tick(&fx2).await;
    let (_, closed) = drain(&mut s, &mut c).await;
    assert!(closed, "ロールの剥奪で購読ごと落ちる: {:?}", c.raw);
}

/// 一括取込の行は行ごとの可視性を判定せず、1 バッチの上限（`max_batch`）を超えても続けて読み、件数なしの
/// 要約 1 件にまとめる（3 回目の検証 3-D-2: 500 件ずつ窓ごとに判定して 10 万行で 2 分かかっていた）。
/// 要約は見える行が 1 件も無い購読者にも同じ形で届き、見えない行について件数を含めて何も漏らさない。
#[tokio::test]
async fn bulk_import_summary_skips_per_row_checks_and_reveals_no_count() {
    let Some((pool, authz)) = setup().await else {
        return;
    };
    let fx = fixture(
        pool,
        authz,
        StreamConfig {
            max_batch: 4,
            ..manual()
        },
    )
    .await;
    let mut sb = fx
        .store
        .subscribe_records(&fx.bob, fx.table, None, None)
        .await
        .unwrap();
    let mut sc = fx
        .store
        .subscribe_records(&fx.carol, fx.table, None, None)
        .await
        .unwrap();
    let (mut cb, mut cc) = (Client::default(), Client::default());
    drain(&mut sb, &mut cb).await;
    drain(&mut sc, &mut cc).await;
    // bob には 1 件も見えない行（applicant = alice）。
    let rows = (0..30)
        .map(|i| BulkImportRow {
            key: Some(format!("k{i}")),
            data: json!({"applicant": "alice", "title": format!("hidden{i}")}),
        })
        .collect();
    let import = fx
        .store
        .start_bulk_import(
            &fx.alice,
            fx.table,
            rows,
            BulkImportOptions::default(),
            None,
        )
        .await
        .unwrap();
    fx.store
        .run_bulk_import(fx.alice.tenant_id(), fx.table, import)
        .await
        .unwrap();
    let evals = fx.store.stream_predicate_evaluations();
    tick(&fx).await;
    let (mb, _) = drain(&mut sb, &mut cb).await;
    let (mc, _) = drain(&mut sc, &mut cc).await;
    for (who, ms) in [("bob", &mb), ("carol", &mc)] {
        let bulks: Vec<&StreamMessage> = ms
            .iter()
            .filter(|m| matches!(m.event, StreamEvent::BulkApplied(_)))
            .collect();
        assert_eq!(bulks.len(), 1, "{who}: 上限を超えても要約 1 件: {ms:?}");
        assert_eq!(
            bulks[0].event.data_json(),
            json!({ "table_id": fx.table }),
            "{who}: 件数・行・値を含まない"
        );
        assert!(upserts(ms).is_empty(), "{who}");
    }
    // 見える行が無い bob と、全部見える carol で同じ位置・同じ本文（区別がつかない）。
    let last = |ms: &[StreamMessage]| ms.iter().filter_map(|m| m.id).max();
    assert_eq!(last(&mb), last(&mc));
    assert!(
        fx.store.stream_predicate_evaluations() - evals <= 2,
        "取込の行は行ごとに判定しない（ロール共通部のグループごとに 1 回まで）"
    );
}

/// 一括 upsert の更新行は、一括の目印（ワークフローのトリガを発火させない・GAP-07）が付いても、1 件の更新と
/// 同じく行ごとに判定して配る（要約 `records.bulk_applied` にまとめるのは取込の作成行だけ）。
#[tokio::test]
async fn bulk_upsert_update_rows_are_still_delivered_per_row() {
    let Some((pool, authz)) = setup().await else {
        return;
    };
    let fx = fixture(pool, authz, manual()).await;
    let rec = fx
        .store
        .create_record(
            &fx.alice,
            fx.table,
            json!({"applicant": "bob", "title": "before"}),
            None,
        )
        .await
        .unwrap();
    let mut sb = fx
        .store
        .subscribe_records(&fx.bob, fx.table, None, None)
        .await
        .unwrap();
    let mut cb = Client::default();
    tick(&fx).await;
    drain(&mut sb, &mut cb).await;
    let import = fx
        .store
        .start_bulk_upsert(
            &fx.alice,
            fx.table,
            vec![data::BulkUpsertRow {
                key: None,
                record_id: Some(rec.id),
                expected_rev: None,
                data: json!({"title": "after"}),
            }],
            BulkImportOptions::default(),
            None,
        )
        .await
        .unwrap();
    fx.store
        .run_bulk_import(fx.alice.tenant_id(), fx.table, import)
        .await
        .unwrap();
    tick(&fx).await;
    let (mb, _) = drain(&mut sb, &mut cb).await;
    assert!(
        !mb.iter()
            .any(|m| matches!(m.event, StreamEvent::BulkApplied(_))),
        "更新行は要約にしない: {mb:?}"
    );
    let ups = upserts(&mb);
    assert!(
        ups.iter()
            .any(|(id, data)| *id == rec.id && data["title"] == "after"),
        "{ups:?}"
    );
}

#[tokio::test]
async fn bulk_import_transition_derived_schema_and_awareness_reach_subscribers() {
    let Some((pool, authz)) = setup().await else {
        return;
    };
    let fx = fixture(pool, authz, manual()).await;
    let mut s = fx
        .store
        .subscribe_records(&fx.bob, fx.table, None, None)
        .await
        .unwrap();
    let mut c = Client::default();
    drain(&mut s, &mut c).await;
    // 一括取込も同じ入口で outbox を出す（見える行だけが届く）。
    let rows = (0..20)
        .map(|i| BulkImportRow {
            key: Some(format!("k{i}")),
            data: json!({"applicant": if i % 2 == 0 { "bob" } else { "alice" }, "title": format!("bulk{i}")}),
        })
        .collect();
    let import = fx
        .store
        .start_bulk_import(
            &fx.alice,
            fx.table,
            rows,
            BulkImportOptions::default(),
            None,
        )
        .await
        .unwrap();
    fx.store
        .run_bulk_import(fx.alice.tenant_id(), fx.table, import)
        .await
        .unwrap();
    tick(&fx).await;
    let (ms, _) = drain(&mut s, &mut c).await;
    // 取込の行は 1 件ずつ配らず、records.bulk_applied にまとめる（検証 D-11）。行ごとの可視性は判定しない
    // ので、件数・行 id・値を含めない（見えない行が何件取り込まれたかも漏らさない・3 回目の検証 3-D-2）。
    assert!(
        upserts(&ms).is_empty(),
        "取込の行は 1 件ずつ配らない: {:?}",
        c.raw.len()
    );
    let bulks: Vec<&StreamMessage> = ms
        .iter()
        .filter(|m| matches!(m.event, StreamEvent::BulkApplied(_)))
        .collect();
    assert_eq!(bulks.len(), 1, "続く取込の行は要約 1 件: {:?}", c.raw);
    for m in &bulks {
        assert!(m.id.is_some());
        assert_eq!(
            m.event.data_json(),
            json!({ "table_id": fx.table }),
            "件数・行・値を含まない"
        );
    }
    // まとめた最後の位置まで進んでいる（Last-Event-ID で取込の行を取りこぼさない）。
    let last = ms.iter().filter_map(|m| m.id).max().unwrap();
    // 手元へは REST で取り直す（以降の awareness の確認に見える行を 1 件使う）。
    let page = fx
        .store
        .run_query(&fx.bob, fx.table, &data::DataQuery::default(), None)
        .await
        .unwrap();
    for r in page.items.unwrap() {
        c.rows.insert(r.id, (r.rev, r.data));
    }
    assert!(last > 0);

    // awareness: 見えない行を指すカーソルは届かず、見える行のものはデータなしで届く。
    let hidden = fx
        .store
        .create_record(
            &fx.alice,
            fx.table,
            json!({"applicant": "alice", "title": "秘"}),
            None,
        )
        .await
        .unwrap();
    let visible_id = *c.rows.keys().next().unwrap();
    tick(&fx).await;
    drain(&mut s, &mut c).await;
    fx.store
        .post_awareness(
            &fx.alice,
            fx.table,
            Some(hidden.id),
            Some("title".into()),
            None,
        )
        .await
        .unwrap();
    tick(&fx).await;
    let (ms, _) = drain(&mut s, &mut c).await;
    assert!(
        !ms.iter()
            .any(|m| matches!(m.event, StreamEvent::Awareness(_))),
        "見えない行のカーソルは届かない"
    );
    fx.store
        .post_awareness(
            &fx.alice,
            fx.table,
            Some(visible_id),
            Some("title".into()),
            None,
        )
        .await
        .unwrap();
    tick(&fx).await;
    let (ms, _) = drain(&mut s, &mut c).await;
    let aw: Vec<Value> = ms
        .iter()
        .filter(|m| matches!(m.event, StreamEvent::Awareness(_)))
        .map(|m| m.event.data_json())
        .collect();
    assert_eq!(aw.len(), 1);
    assert_eq!(aw[0]["record_id"], json!(visible_id));
    assert!(aw[0].get("data").is_none() && !aw[0].to_string().contains("bulk"));
    // マスク列のカーソルは送る側で拒否（bob は salary を読めない）。
    assert!(matches!(
        fx.store
            .post_awareness(
                &fx.bob,
                fx.table,
                Some(visible_id),
                Some("salary".into()),
                None
            )
            .await,
        Err(DataError::FieldUnavailable)
    ));

    // スキーマの改訂は schema.changed を送って閉じる。
    let table = fx.store.get_table(&fx.alice, fx.table, None).await.unwrap();
    let mut next = table.schema.clone();
    next.fields.push(FieldDef::new("memo", FieldType::Text));
    fx.store
        .update_table_schema(&fx.alice, fx.table, next, None, None)
        .await
        .unwrap();
    tick(&fx).await;
    let (ms, closed) = drain(&mut s, &mut c).await;
    assert!(matches!(
        ms.last().unwrap().event,
        StreamEvent::SchemaChanged(_)
    ));
    assert!(closed);
}

#[tokio::test]
async fn referenced_record_change_refreshes_referrer_derived_values() {
    let Some((pool, authz)) = setup().await else {
        return;
    };
    let fx = fixture(pool, authz, manual()).await;
    let customers = fx
        .store
        .create_table(
            &fx.alice,
            NewDataTable {
                name: "customers".into(),
                schema: TableSchema {
                    fields: vec![FieldDef::new("name", FieldType::Text)],
                    status_field: None,
                    row_policy: None,
                    field_policy: vec![],
                    aggregate_min_rows: None,
                    fsm_ref: None,
                    rag: None,
                },
            },
            None,
        )
        .await
        .unwrap();
    let mut cust = FieldDef::new("customer", FieldType::RecordRef);
    cust.ref_table = Some(customers.id);
    cust.link = Some(LinkDef {
        cardinality: LinkCardinality::ManyToOne,
        symmetric_field: None,
        symmetric_key: None,
        symmetric_display_name: None,
        reverse: false,
    });
    let mut cname = FieldDef::new("customer_name", FieldType::Lookup);
    cname.lookup = Some(LookupDef {
        via_field: "customer".into(),
        target_field: "name".into(),
    });
    let orders = fx
        .store
        .create_table(
            &fx.alice,
            NewDataTable {
                name: "orders".into(),
                schema: TableSchema {
                    fields: vec![cust, cname, FieldDef::new("note", FieldType::Text)],
                    status_field: None,
                    row_policy: None,
                    field_policy: vec![],
                    aggregate_min_rows: None,
                    fsm_ref: None,
                    rag: None,
                },
            },
            None,
        )
        .await
        .unwrap();
    let acme = fx
        .store
        .create_record(&fx.alice, customers.id, json!({"name": "ACME"}), None)
        .await
        .unwrap();
    let order = fx
        .store
        .create_record(
            &fx.alice,
            orders.id,
            json!({"customer": [acme.id], "note": "n"}),
            None,
        )
        .await
        .unwrap();
    // 作成分の採番と、その派生イベントの採番を済ませてから繋ぐ（以降の変更だけを見る）。
    relay_all(&fx).await;
    relay_all(&fx).await;
    let mut s = fx
        .store
        .subscribe_records(&fx.alice, orders.id, None, None)
        .await
        .unwrap();
    let mut c = Client::default();
    drain(&mut s, &mut c).await;
    c.rows.insert(order.id, (order.rev, order.data.clone()));
    fx.store
        .update_record(
            &fx.alice,
            customers.id,
            acme.id,
            json!({"name": "ACME 株式会社"}),
            1,
            None,
        )
        .await
        .unwrap();
    // 1 回目でストリームへ採番し、参照元への派生イベントを積む。2 回目でそれが配られる。
    tick(&fx).await;
    tick(&fx).await;
    let (ms, _) = drain(&mut s, &mut c).await;
    let got: Vec<&data::RecordUpsertedEvent> = ms
        .iter()
        .filter_map(|m| match &m.event {
            StreamEvent::Upserted(u) => Some(u),
            _ => None,
        })
        .collect();
    assert_eq!(got.len(), 1, "{:?}", c.raw);
    assert!(got[0].derived, "派生値だけの再配信");
    assert_eq!(got[0].record.id, order.id);
    assert_eq!(got[0].record.rev, order.rev, "rev は進まない");
    assert_eq!(got[0].record.data["customer_name"], json!("ACME 株式会社"));
    assert_eq!(c.rows[&order.id].1["customer_name"], json!("ACME 株式会社"));
}

/// スナップショット読取（data-platform §3.3）: 途中の更新・削除・作成があっても、基準位置の集合を
/// 作成順に重複・欠落なく、基準位置の値で返す。保持期間を過ぎたカーソルは 410。
#[tokio::test]
async fn snapshot_read_is_stable_across_concurrent_changes() {
    let Some((pool, authz)) = setup().await else {
        return;
    };
    let fx = fixture(
        pool,
        authz,
        StreamConfig {
            retention: Duration::from_mins(10),
            ..manual()
        },
    )
    .await;
    let mut ids = Vec::new();
    for i in 0..30 {
        // bob に見えるのは偶数番だけ（行述語は S 時点の値で評価される）。
        let applicant = if i % 2 == 0 { "bob" } else { "alice" };
        let r = fx
            .store
            .create_record(
                &fx.alice,
                fx.table,
                json!({"applicant": applicant, "title": format!("orig-{i:02}")}),
                None,
            )
            .await
            .unwrap();
        ids.push(r.id);
    }
    relay_all(&fx).await;
    let page = |cursor: Option<String>| data::DataQuery {
        limit: Some(4),
        cursor,
        snapshot: true,
        ..data::DataQuery::default()
    };
    let first = fx
        .store
        .run_query(&fx.bob, fx.table, &page(None), None)
        .await
        .unwrap();
    let s = first.snapshot_seq.expect("snapshot_seq");
    let mut seen: Vec<(Uuid, String, i64)> = first
        .items
        .unwrap()
        .into_iter()
        .map(|r| (r.id, r.data["title"].as_str().unwrap().to_string(), r.rev))
        .collect();
    // 返した行の更新（再び出てはならない）・先の行の更新・可視→不可視・削除・新規作成。
    fx.store
        .update_record(
            &fx.alice,
            fx.table,
            ids[0],
            json!({"title": "changed-0"}),
            1,
            None,
        )
        .await
        .unwrap();
    fx.store
        .update_record(
            &fx.alice,
            fx.table,
            ids[20],
            json!({"title": "changed-20"}),
            1,
            None,
        )
        .await
        .unwrap();
    fx.store
        .update_record(
            &fx.alice,
            fx.table,
            ids[22],
            json!({"applicant": "alice"}),
            1,
            None,
        )
        .await
        .unwrap();
    fx.store
        .delete_record(&fx.alice, fx.table, ids[24], 1, None)
        .await
        .unwrap();
    fx.store
        .update_record(
            &fx.alice,
            fx.table,
            ids[3],
            json!({"applicant": "bob"}),
            1,
            None,
        )
        .await
        .unwrap();
    relay_all(&fx).await; // 一部は採番済み
    fx.store
        .create_record(
            &fx.alice,
            fx.table,
            json!({"applicant": "bob", "title": "new"}),
            None,
        )
        .await
        .unwrap();
    fx.store
        .update_record(
            &fx.alice,
            fx.table,
            ids[26],
            json!({"title": "changed-26"}),
            1,
            None,
        )
        .await
        .unwrap(); // 未採番のまま
    let mut cursor = first.next_cursor;
    while let Some(c) = cursor {
        let r = fx
            .store
            .run_query(&fx.bob, fx.table, &page(Some(c)), None)
            .await
            .unwrap();
        assert_eq!(r.snapshot_seq, Some(s), "各ページに基準位置");
        seen.extend(
            r.items
                .unwrap()
                .into_iter()
                .map(|r| (r.id, r.data["title"].as_str().unwrap().to_string(), r.rev)),
        );
        cursor = r.next_cursor;
    }
    let want: Vec<(Uuid, String, i64)> = (0..30)
        .filter(|i| i % 2 == 0)
        .map(|i| (ids[i], format!("orig-{i:02}"), 1))
        .collect();
    // 集合と値: 基準位置の行がちょうど 1 回ずつ、基準位置の値で返る（重複・欠落なし）。
    let mut got_sorted = seen.clone();
    got_sorted.sort();
    let mut want_sorted = want.clone();
    want_sorted.sort();
    assert_eq!(
        got_sorted, want_sorted,
        "基準位置の集合・値（重複・欠落なし）"
    );
    assert_eq!(seen.len(), want.len());
    // 順序: 不変の内部位置（record_int）の昇順。record_int の採番はセッションごとにキャッシュされる
    // （cache 100）ので作成順とは限らないが、位置が動かないことが重複・欠落なしの根拠になる。
    // 削除済みの行は本体に位置が残らないので、残っている行だけで並びを確かめる。
    let ints: HashMap<Uuid, i64> = sqlx::query_as::<_, (Uuid, i64)>(
        "SELECT id, record_int FROM data_record WHERE tenant_id = $1 AND table_id = $2",
    )
    .bind(fx.alice.tenant_id())
    .bind(fx.table)
    .fetch_all(&fx.pool)
    .await
    .unwrap()
    .into_iter()
    .collect();
    let order: Vec<i64> = seen
        .iter()
        .filter_map(|(id, _, _)| ints.get(id).copied())
        .collect();
    assert!(
        order.windows(2).all(|w| w[0] < w[1]),
        "内部位置の昇順: {order:?}"
    );

    // ライブページングにも配信位置が付く。スナップショットのカーソルはライブへ持ち込めない。
    let live = fx
        .store
        .run_query(&fx.bob, fx.table, &data::DataQuery::default(), None)
        .await
        .unwrap();
    assert!(live.snapshot_seq.unwrap() >= s);
    let snap1 = fx
        .store
        .run_query(&fx.bob, fx.table, &page(None), None)
        .await
        .unwrap();
    let misuse = data::DataQuery {
        cursor: snap1.next_cursor.clone(),
        limit: Some(4),
        ..data::DataQuery::default()
    };
    assert!(
        matches!(&fx.store.run_query(&fx.bob, fx.table, &misuse, None).await, Err(e) if e.is_invalid())
    );
    // sort は受けない。
    let sorted = data::DataQuery {
        sort: vec![data::SortKey {
            field: "applicant".into(),
            descending: false,
        }],
        snapshot: true,
        ..data::DataQuery::default()
    };
    assert_eq!(
        fx.store
            .run_query(&fx.bob, fx.table, &sorted, None)
            .await
            .err()
            .and_then(|e| e.invalid_code()),
        Some(data::InvalidCode::SnapshotUnsupported)
    );
}

/// スナップショット読取の 1 ページ目は、読取を始めた時点でコミット済みの変更を基準位置に含める
/// （data-platform §3.3）。リレーが周期で回る前に書き出しても、直前に作った行が抜けず、直前に直した行が
/// 前の値に戻らない（CSV の取込の直後の書き出しが見出しだけになった不具合）。
#[tokio::test]
async fn snapshot_read_includes_committed_but_unrelayed_changes() {
    let Some((pool, authz)) = setup().await else {
        return;
    };
    let fx = fixture(pool, authz, manual()).await;
    let mut ids = Vec::new();
    for i in 0..3 {
        let r = fx
            .store
            .create_record(
                &fx.alice,
                fx.table,
                json!({"applicant": "bob", "title": format!("orig-{i}")}),
                None,
            )
            .await
            .unwrap();
        ids.push(r.id);
    }
    relay_all(&fx).await;
    // ここから先は未採番のまま読む（常駐リレーは無い）。
    fx.store
        .update_record(
            &fx.alice,
            fx.table,
            ids[0],
            json!({"title": "changed-0"}),
            1,
            None,
        )
        .await
        .unwrap();
    let created = fx
        .store
        .create_record(
            &fx.alice,
            fx.table,
            json!({"applicant": "bob", "title": "new"}),
            None,
        )
        .await
        .unwrap();
    let before = storage::event::stream_bounds(
        &mut fx.pool.acquire().await.unwrap(),
        &format!("{}:{}", fx.store.stream_config().consumer, fx.table),
    )
    .await
    .unwrap()
    .head;

    let page = |limit: u32, cursor: Option<String>| data::DataQuery {
        limit: Some(limit),
        cursor,
        snapshot: true,
        ..data::DataQuery::default()
    };
    let titles = |items: Vec<data::DataRecord>| -> Vec<(Uuid, String)> {
        let mut v: Vec<(Uuid, String)> = items
            .into_iter()
            .map(|r| (r.id, r.data["title"].as_str().unwrap().to_string()))
            .collect();
        v.sort();
        v
    };
    let mut want = vec![
        (ids[0], "changed-0".to_string()),
        (ids[1], "orig-1".to_string()),
        (ids[2], "orig-2".to_string()),
        (created.id, "new".to_string()),
    ];
    want.sort();
    // 1 ページ目そのものに、直前の作成・更新が現在の値で入る。
    let first = fx
        .store
        .run_query(&fx.bob, fx.table, &page(10, None), None)
        .await
        .unwrap();
    let s = first.snapshot_seq.expect("snapshot_seq");
    assert!(
        s > before,
        "基準位置が未採番だった変更の後まで進む: {before} → {s}"
    );
    assert!(first.next_cursor.is_none());
    assert_eq!(
        titles(first.items.unwrap()),
        want,
        "1 ページ目に直前の作成・更新が現在の値で入る"
    );
    // ページを分けても、同じ基準位置で同じ集合（採番済みなので基準位置は進まない）。
    let mut seen = Vec::new();
    let mut cursor = None;
    loop {
        let r = fx
            .store
            .run_query(&fx.bob, fx.table, &page(2, cursor), None)
            .await
            .unwrap();
        assert_eq!(r.snapshot_seq, Some(s), "未採番が無ければ基準位置は同じ");
        seen.extend(r.items.unwrap());
        cursor = r.next_cursor;
        if cursor.is_none() {
            break;
        }
    }
    assert_eq!(titles(seen), want);

    // 未採番が無いテーブルの読取は台帳 consumer の採番行をロックしない（常駐リレーが掴んでいても待たない）。
    let ledger = fx.store.stream_config().consumer.clone();
    let mut holder = fx.pool.begin().await.unwrap();
    storage::event::lock_consumer_seq(&mut holder, &ledger, None)
        .await
        .unwrap();
    let t0 = Instant::now();
    let r = fx
        .store
        .run_query(&fx.bob, fx.table, &page(10, None), None)
        .await
        .unwrap();
    assert!(
        t0.elapsed() < Duration::from_millis(1_500),
        "未採番が無ければ待たない: {:?}",
        t0.elapsed()
    );
    assert_eq!(r.snapshot_seq, Some(s));
    // 未採番があっても採番行を掴まれたままなら、上限の時間で諦めて従来どおりの基準位置で読む（読取は失敗しない）。
    fx.store
        .update_record(
            &fx.alice,
            fx.table,
            ids[1],
            json!({"title": "changed-1"}),
            1,
            None,
        )
        .await
        .unwrap();
    let t0 = Instant::now();
    let r = fx
        .store
        .run_query(&fx.bob, fx.table, &page(10, None), None)
        .await
        .unwrap();
    assert!(t0.elapsed() < Duration::from_secs(10), "{:?}", t0.elapsed());
    assert_eq!(
        r.snapshot_seq,
        Some(s),
        "採番できなければ基準位置は進まない"
    );
    assert!(
        titles(r.items.unwrap()).contains(&(ids[1], "orig-1".to_string())),
        "採番できなかった更新は基準位置の値（従来どおり）"
    );
    holder.rollback().await.unwrap();
    // 掴まれていなければ、次の 1 ページ目で入る。
    let r = fx
        .store
        .run_query(&fx.bob, fx.table, &page(10, None), None)
        .await
        .unwrap();
    assert!(r.snapshot_seq.unwrap() > s);
    assert!(titles(r.items.unwrap()).contains(&(ids[1], "changed-1".to_string())));

    // 台帳 consumer が未登録のプロセスは採番を回さない（未登録の claim はバックログ全件を拾う）。
    // 基準位置は進まないので、未採番の変更は従来どおり「基準位置より後」として扱われる。
    let unregistered = format!("data-stream-it-unreg-{}", Uuid::new_v4().simple());
    let other = DataStore::new(fx.pool.clone(), Arc::clone(&fx.authz), Arc::new(AllowRefs))
        .with_stream_config(StreamConfig {
            consumer: unregistered.clone(),
            ..manual()
        });
    let r = other
        .run_query(&fx.bob, fx.table, &page(10, None), None)
        .await
        .unwrap();
    assert_eq!(r.snapshot_seq, Some(0));
    assert!(r.items.unwrap().is_empty());
    let claimed: i64 =
        sqlx::query_scalar("SELECT count(*) FROM outbox_delivery WHERE consumer = $1")
            .bind(&unregistered)
            .fetch_one(&fx.pool)
            .await
            .unwrap();
    assert_eq!(claimed, 0, "未登録の consumer では claim しない");
}

/// 別のコンシューマが直前の変更を処理している最中でも、スナップショット読取の 1 ページ目はその変更を含む。
///
/// 読取の前の採番は他の Tx の行ロックを待つので、相手のロックと衝突すると待ちの上限（2 秒）で諦め、
/// 直前の変更を含まない基準位置で応答する。
#[tokio::test]
async fn snapshot_read_includes_changes_other_consumers_are_processing() {
    let Some((pool, authz, db)) = IsolatedDb::setup().await else {
        return;
    };
    let fx = fixture(pool.clone(), authz, manual()).await;
    let query = data::DataQuery {
        limit: Some(10),
        snapshot: true,
        ..data::DataQuery::default()
    };
    for holder in HOLDERS {
        let rec = fx
            .store
            .create_record(
                &fx.alice,
                fx.table,
                json!({"applicant": "bob", "title": holder}),
                None,
            )
            .await
            .unwrap();
        let mut tx = fx.pool.begin().await.unwrap();
        hold_row(&mut tx, holder, rec.id).await;
        let page = fx
            .store
            .run_query(&fx.bob, fx.table, &query, None)
            .await
            .unwrap();
        assert!(
            page.items.unwrap().iter().any(|r| r.id == rec.id),
            "{holder}の処理中でも 1 ページ目に直前の作成が入る"
        );
        tx.rollback().await.unwrap();
    }
    drop(fx);
    db.drop_db(&pool).await;
}

#[tokio::test]
async fn snapshot_cursor_beyond_retention_is_gone() {
    let Some((pool, authz, db)) = IsolatedDb::setup().await else {
        return;
    };
    let fx = fixture(
        pool,
        authz,
        StreamConfig {
            retention: Duration::from_millis(200),
            ..manual()
        },
    )
    .await;
    for i in 0..5 {
        fx.store
            .create_record(
                &fx.alice,
                fx.table,
                json!({"applicant": "alice", "title": format!("{i}")}),
                None,
            )
            .await
            .unwrap();
    }
    relay_all(&fx).await;
    let q = data::DataQuery {
        limit: Some(2),
        snapshot: true,
        ..data::DataQuery::default()
    };
    let first = fx
        .store
        .run_query(&fx.carol, fx.table, &q, None)
        .await
        .unwrap();
    // 基準位置の後に変更が入り、その台帳行が保持期間を過ぎて GC される。
    fx.store
        .create_record(
            &fx.alice,
            fx.table,
            json!({"applicant": "alice", "title": "late"}),
            None,
        )
        .await
        .unwrap();
    relay_all(&fx).await;
    tokio::time::sleep(Duration::from_millis(400)).await;
    expire_retention_and_gc(&fx).await;
    let next = data::DataQuery {
        cursor: first.next_cursor,
        ..q
    };
    assert!(matches!(
        fx.store.run_query(&fx.carol, fx.table, &next, None).await,
        Err(DataError::Gone(_))
    ));
    db.drop_db(&fx.pool).await;
}

/// FSM 遷移も同じ outbox を通る（status の変化が購読者へ届く）。
#[tokio::test]
async fn fsm_transition_reaches_subscribers() {
    let Some((pool, authz)) = setup().await else {
        return;
    };
    let fx = fixture(pool, authz, manual()).await;
    let r = fx
        .store
        .create_record(
            &fx.alice,
            fx.table,
            json!({"applicant": "bob", "title": "fsm", "status": "draft"}),
            None,
        )
        .await
        .unwrap();
    relay_all(&fx).await;
    let mut s = fx
        .store
        .subscribe_records(&fx.bob, fx.table, None, None)
        .await
        .unwrap();
    let mut c = Client::default();
    drain(&mut s, &mut c).await;
    let fsm = data::FsmBody {
        states: vec!["draft".into(), "done".into()],
        transitions: vec![data::FsmTransition {
            from: "draft".into(),
            to: "done".into(),
            actor: PolicyExpr::Public,
        }],
    };
    fx.store
        .transition_record(&fx.alice, fx.table, r.id, "done", 1, &fsm, "status", None)
        .await
        .unwrap();
    tick(&fx).await;
    let (ms, _) = drain(&mut s, &mut c).await;
    let ups = upserts(&ms);
    assert_eq!(ups.len(), 1, "{:?}", c.raw);
    assert_eq!(ups[0].1["status"], json!("done"));
    assert_eq!(c.rows[&r.id].0, 2);
}

fn awareness_of(ms: &[StreamMessage]) -> Vec<Value> {
    ms.iter()
        .filter(|m| matches!(m.event, StreamEvent::Awareness(_)))
        .map(|m| m.event.data_json())
        .collect()
}

/// 接続前に置かれた他ユーザーのカーソルが、新しい購読者に `stream.ready` の直後（最初のバッチ）で
/// 届く。見えない行を指すもの・マスク列のもの・本人の分・離脱済みは届かず、既存の購読者に重複しない。
#[tokio::test]
async fn new_subscriber_receives_current_awareness_without_leaking_invisible_rows() {
    let Some((pool, authz)) = setup().await else {
        return;
    };
    let fx = fixture(pool, authz, manual()).await;
    let shared = fx
        .store
        .create_record(
            &fx.alice,
            fx.table,
            json!({"applicant": "bob", "title": "共有"}),
            None,
        )
        .await
        .unwrap();
    // applicant = alice: alice・carol（keiri）には見え、bob には見えない。
    let secret = fx
        .store
        .create_record(
            &fx.alice,
            fx.table,
            json!({"applicant": "alice", "title": "秘"}),
            None,
        )
        .await
        .unwrap();
    // 既存の購読者（carol）。
    let mut sc = fx
        .store
        .subscribe_records(&fx.carol, fx.table, None, None)
        .await
        .unwrap();
    let mut cc = Client::default();
    tick(&fx).await;
    drain(&mut sc, &mut cc).await;

    fx.store
        .post_awareness(
            &fx.alice,
            fx.table,
            Some(shared.id),
            Some("title".into()),
            None,
        )
        .await
        .unwrap();
    fx.store
        .post_awareness(
            &fx.carol,
            fx.table,
            Some(secret.id),
            Some("title".into()),
            None,
        )
        .await
        .unwrap();
    tick(&fx).await;
    let (ms, _) = drain(&mut sc, &mut cc).await;
    let aw = awareness_of(&ms);
    assert_eq!(
        aw.len(),
        1,
        "carol には alice のカーソルだけ（本人の分は除く）: {aw:?}"
    );
    assert_eq!(aw[0]["principal"], json!("alice"));

    // bob は 2 つのカーソルが置かれた後に接続する。
    let mut sb = fx
        .store
        .subscribe_records(&fx.bob, fx.table, None, None)
        .await
        .unwrap();
    let mut cb = Client::default();
    tick(&fx).await;
    let (ms, _) = drain(&mut sb, &mut cb).await;
    assert!(
        matches!(ms.first().map(|m| &m.event), Some(StreamEvent::Ready(_))),
        "stream.ready が先: {:?}",
        cb.raw
    );
    let aw = awareness_of(&ms);
    assert_eq!(aw.len(), 1, "見える行の alice のカーソルだけ: {:?}", cb.raw);
    assert_eq!(aw[0]["principal"], json!("alice"));
    assert_eq!(aw[0]["record_id"], json!(shared.id));
    assert_eq!(aw[0]["field"], json!("title"));
    assert!(aw[0].get("data").is_none() && !aw[0].to_string().contains("共有"));
    let secret_id = secret.id.to_string();
    assert!(
        !cb.raw.iter().any(|r| r.contains(&secret_id)),
        "見えない行の id は漏れない: {:?}",
        cb.raw
    );
    // 既存の購読者には同じカーソルを重複して送らない。
    let (ms, _) = drain(&mut sc, &mut cc).await;
    assert!(
        awareness_of(&ms).is_empty(),
        "既存の購読者に再送しない: {:?}",
        cc.raw
    );
    // スナップショットは 1 回だけ。
    tick(&fx).await;
    let (ms, _) = drain(&mut sb, &mut cb).await;
    assert!(awareness_of(&ms).is_empty(), "2 回目のバッチでは送らない");

    // 見える人には見えない行のカーソルも届く（alice は keiri）・本人の分は除く。
    let mut sa = fx
        .store
        .subscribe_records(&fx.alice, fx.table, None, None)
        .await
        .unwrap();
    let mut ca = Client::default();
    tick(&fx).await;
    let (ms, _) = drain(&mut sa, &mut ca).await;
    let aw = awareness_of(&ms);
    assert_eq!(aw.len(), 1, "carol のカーソルだけ: {:?}", ca.raw);
    assert_eq!(aw[0]["principal"], json!("carol"));
    assert_eq!(aw[0]["record_id"], json!(secret.id));

    // 離脱（record_id = null）は既存の購読者にだけ届き、新しい購読者のスナップショットには載らない。
    // マスク列（salary は bob に読めない）のカーソルも新しい購読者に届かない。
    fx.store
        .post_awareness(&fx.alice, fx.table, None, None, None)
        .await
        .unwrap();
    fx.store
        .post_awareness(
            &fx.carol,
            fx.table,
            Some(shared.id),
            Some("salary".into()),
            None,
        )
        .await
        .unwrap();
    tick(&fx).await;
    let (ms, _) = drain(&mut sb, &mut cb).await;
    let aw = awareness_of(&ms);
    assert_eq!(aw.len(), 1, "既存の bob には alice の離脱だけ: {aw:?}");
    assert_eq!(aw[0]["principal"], json!("alice"));
    assert!(aw[0]["record_id"].is_null());
    let mut sb2 = fx
        .store
        .subscribe_records(&fx.bob, fx.table, None, None)
        .await
        .unwrap();
    let mut cb2 = Client::default();
    tick(&fx).await;
    let (ms, _) = drain(&mut sb2, &mut cb2).await;
    assert!(
        awareness_of(&ms).is_empty(),
        "離脱済み・マスク列のカーソルは送らない: {:?}",
        cb2.raw
    );
}

/// 「追加だけ」（submitter・D-113）の購読者には、ほかの人のカーソルの離脱（record_id = null）を送らない（離脱は
/// どの行から離れたかを持たないので、見えない行で作業していたことを明かす）。自分の行を指すカーソルは届く。
#[tokio::test]
async fn add_only_subscribers_get_no_departures_of_others() {
    let Some((pool, authz)) = setup().await else {
        return;
    };
    let fx = fixture(pool, authz, manual()).await;
    let dave = ctx(fx.alice.tenant_id(), "dave");
    fx.authz
        .write_tuple(
            &dave.subject(),
            Relation::Submitter,
            &dave.ns().data_table(&fx.table.to_string()),
        )
        .await
        .unwrap();
    let own = fx
        .store
        .create_record(
            &dave,
            fx.table,
            json!({"applicant": "dave", "title": "自分の申請"}),
            None,
        )
        .await
        .unwrap();
    let mut sd = fx
        .store
        .subscribe_records(&dave, fx.table, None, None)
        .await
        .unwrap();
    let mut cd = Client::default();
    tick(&fx).await;
    drain(&mut sd, &mut cd).await;
    // 経理（alice）が dave の申請を指す → dave に届く。
    fx.store
        .post_awareness(
            &fx.alice,
            fx.table,
            Some(own.id),
            Some("title".into()),
            None,
        )
        .await
        .unwrap();
    tick(&fx).await;
    let (ms, _) = drain(&mut sd, &mut cd).await;
    let pointed = awareness_of(&ms);
    // alice が離れる → dave には届かない（既存の閲覧者の carol には届く）。
    let mut sc = fx
        .store
        .subscribe_records(&fx.carol, fx.table, None, None)
        .await
        .unwrap();
    let mut cc = Client::default();
    tick(&fx).await;
    drain(&mut sc, &mut cc).await;
    fx.store
        .post_awareness(&fx.alice, fx.table, None, None, None)
        .await
        .unwrap();
    tick(&fx).await;
    let (ms, _) = drain(&mut sd, &mut cd).await;
    let left_to_dave = awareness_of(&ms);
    let (ms, _) = drain(&mut sc, &mut cc).await;
    let left_to_carol = awareness_of(&ms);

    assert_eq!(
        pointed.len(),
        1,
        "自分の行を指すカーソルは届く: {:?}",
        cd.raw
    );
    assert_eq!(pointed[0]["record_id"], json!(own.id));
    assert!(
        left_to_dave.is_empty(),
        "追加だけの人には、ほかの人の離脱を送らない: {:?}",
        cd.raw
    );
    assert_eq!(left_to_carol.len(), 1, "閲覧者には離脱が届く: {:?}", cc.raw);
    assert!(left_to_carol[0]["record_id"].is_null());
}
