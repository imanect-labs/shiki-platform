//! 検索の取りこぼし（#38 の 5/5）の結合テスト: 期間で推移と内訳が変わる・他テナント／他 org が
//! 混ざらない・事例に trace_id が出て本文や検索した人が出ない・少人数なら事例を伏せる・少人数の
//! 部署は断る。
//!
//! `STORAGE_TEST_DATABASE_URL` がある時のみ実行（未設定なら early-return skip）。検索の記録は
//! `rag_search_log` に記録済みの行として入れ、評価は実 `ChatStore` で作る。

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::print_stderr,
    clippy::pedantic
)]

use std::sync::Arc;

use api::insights::report::misses::{SearchMisses, TraceLinks};
use api::insights::report::ReportError;
use api::insights::{InsightsService, Range};
use async_trait::async_trait;
use authz::{
    AuthContext, AuthzClient, AuthzError, Consistency, FgaObject, ObjectType, Principal,
    ReadTupleKey, Relation, Subject,
};
use chat::ChatStore;
use chrono::{Duration, NaiveDate, Utc};
use sqlx::{postgres::PgPoolOptions, PgPool};
use storage::directory::DirectoryStore;
use uuid::Uuid;

struct AllowAll;

#[async_trait]
impl AuthzClient for AllowAll {
    async fn check(
        &self,
        _s: &Subject,
        _r: Relation,
        _o: &FgaObject,
        _c: Consistency,
    ) -> Result<bool, AuthzError> {
        Ok(true)
    }
    async fn write_tuple(
        &self,
        _s: &Subject,
        _r: Relation,
        _o: &FgaObject,
    ) -> Result<bool, AuthzError> {
        Ok(true)
    }
    async fn delete_tuple(
        &self,
        _s: &Subject,
        _r: Relation,
        _o: &FgaObject,
    ) -> Result<bool, AuthzError> {
        Ok(true)
    }
    async fn read_tuples(
        &self,
        _o: &FgaObject,
        _r: Option<Relation>,
    ) -> Result<Vec<ReadTupleKey>, AuthzError> {
        Ok(vec![])
    }
    async fn list_objects(
        &self,
        _s: &Subject,
        _r: Relation,
        _t: ObjectType,
    ) -> Result<Vec<String>, AuthzError> {
        Ok(vec![])
    }
    async fn delete_object_tuples(&self, _o: &FgaObject) -> Result<u32, AuthzError> {
        Ok(0)
    }
    async fn read_subject_objects(
        &self,
        _s: &Subject,
        _t: ObjectType,
    ) -> Result<Vec<String>, AuthzError> {
        Ok(vec![])
    }
}

async fn setup() -> Option<PgPool> {
    let Ok(db_url) = shiki_testenv::var("STORAGE_TEST_DATABASE_URL") else {
        eprintln!("STORAGE_TEST_DATABASE_URL 未設定のためスキップ");
        return None;
    };
    let pool = PgPoolOptions::new()
        .max_connections(5)
        .connect(&db_url)
        .await
        .expect("connect test DB");
    sqlx::migrate!("../../migrations")
        .run(&pool)
        .await
        .expect("migrate");
    Some(pool)
}

fn ctx_in(tenant: &str, org: &str, user: &str) -> AuthContext {
    AuthContext::new(
        Principal {
            kind: authz::PrincipalKind::User,
            id: user.into(),
            email: None,
            groups: vec![],
            roles: vec![],
            tenant_id: Some(tenant.into()),
        },
        org.into(),
        authz::TenantId::parse(tenant).unwrap(),
    )
}

fn ctx(tenant: &str, user: &str) -> AuthContext {
    ctx_in(tenant, "acme", user)
}

fn today_jst() -> NaiveDate {
    (Utc::now() + Duration::hours(9)).date_naive()
}

fn range(from: NaiveDate, to: NaiveDate, dept: Option<&str>) -> Range {
    Range {
        from,
        to,
        dept: dept.map(str::to_string),
    }
}

/// 検索の記録 1 行の中身。
struct Search<'a> {
    org: &'a str,
    principal: &'a str,
    days_ago: i64,
    returned: i32,
    zero_reason: Option<&'a str>,
    round: Option<i32>,
    uncited: Option<bool>,
    trace: &'a str,
}

/// 日本時間の「n 日前の正午」。
fn noon_jst(days_ago: i64) -> chrono::DateTime<Utc> {
    let d = today_jst() - Duration::days(days_ago);
    d.and_hms_opt(3, 0, 0).unwrap().and_utc()
}

async fn insert_search(pool: &PgPool, tenant: &str, s: &Search<'_>) {
    let ids: Vec<Uuid> = (0..s.returned).map(|_| Uuid::new_v4()).collect();
    let message = s.round.map(|_| Uuid::new_v4());
    let mut tx =
        storage::db_tenant::begin_tenant_tx(pool, &authz::TenantId::parse(tenant).unwrap())
            .await
            .unwrap();
    sqlx::query(
        "INSERT INTO rag_search_log (tenant_id, org, id, principal, trace_id, message_id, caller, \
           mode, scoped, top_k, returned, readable_tags, dense_hits, keyword_hits, fused, \
           authz_denied_chunks, authz_denied_files, backfill_rounds, hydrate_dropped, reranked, \
           below_min_score, readable_set_ms, embed_ms, retrieve_ms, post_filter_ms, rerank_ms, \
           hydrate_ms, result_node_ids, result_chunk_ids, zero_reason, search_round, uncited, \
           created_at) \
         VALUES ($1, $2, $3, $4, $5, $6, 'doc_search', 'hybrid', false, 8, $7, 1, 0, 0, 0, 0, 0, \
           0, 0, 0, 0, 0, 0, 0, 0, 0, 0, $8, $8, $9, $10, $11, $12)",
    )
    .bind(tenant)
    .bind(s.org)
    .bind(Uuid::new_v4())
    .bind(s.principal)
    .bind(s.trace)
    .bind(message)
    .bind(s.returned)
    .bind(&ids)
    .bind(s.zero_reason)
    .bind(s.round)
    .bind(s.uncited)
    .bind(noon_jst(s.days_ago))
    .execute(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();
}

fn trace(n: u32) -> String {
    format!("{n:032x}")
}

/// 👎「見つからなかった」を付けた回答の ID を返す。
async fn self_report(chat: &ChatStore, tenant: &str, user: &str) -> Uuid {
    let c = ctx(tenant, user);
    let t = chat
        .create_thread(&c, "会話", false, None, None)
        .await
        .unwrap();
    let p = chat
        .post_message(&c, t.id, "質問", &[], None, Some(false), false, &[], None)
        .await
        .unwrap();
    chat.set_feedback(
        &c,
        t.id,
        p.assistant_message_id,
        -1,
        Some("not_found"),
        None,
    )
    .await
    .unwrap();
    p.assistant_message_id
}

struct Fixture {
    tenant: String,
    eng: String,
    solo: String,
    /// 本人申告の会話（検索語・本文が漏れないことの確かめに使う）。
    reported_thread: Uuid,
}

/// 今日: 6 人（u0〜u5）が検索。3 日前: u0・u1 の 2 人だけ。他テナント・他 org にも記録を置く。
async fn seed(pool: &PgPool) -> Fixture {
    let tenant = format!("t-{}", Uuid::new_v4());
    let eng = format!("eng-{}", Uuid::new_v4());
    let solo = format!("solo-{}", Uuid::new_v4());
    let dir = DirectoryStore::new(pool.clone());
    dir.upsert_role(&eng, &tenant, "acme", "/acme/eng")
        .await
        .unwrap();
    dir.upsert_role(&solo, &tenant, "acme", "/acme/solo")
        .await
        .unwrap();
    for i in 0..7 {
        let u = format!("u{i}");
        dir.upsert_user(&u, &tenant, "acme", &format!("{u}@example.com"), &u)
            .await
            .unwrap();
        let role = if i < 6 { &eng } else { &solo };
        dir.replace_user_roles(&tenant, "acme", &u, &[(role.clone(), true)])
            .await
            .unwrap();
    }

    // 今日: u0 ゼロ件（候補なし）・u1 ゼロ件（権限）・u2 引用されず・u3 検索し直し（引用あり）・
    // u4 普通・u5 普通。
    let t1 = trace(1);
    let t2 = trace(2);
    let t3 = trace(3);
    let t4 = trace(4);
    let t9 = trace(9);
    let today = [
        ("u0", 0, Some("no_candidates"), None, None, t1.as_str()),
        ("u1", 0, Some("authz_denied_all"), None, None, t2.as_str()),
        ("u2", 3, None, Some(1), Some(true), t3.as_str()),
        ("u3", 2, None, Some(2), Some(false), t4.as_str()),
        ("u4", 2, None, Some(1), Some(false), t9.as_str()),
        ("u5", 1, None, None, None, t9.as_str()),
    ];
    for (p, returned, zero_reason, round, uncited, tr) in today {
        insert_search(
            pool,
            &tenant,
            &Search {
                org: "acme",
                principal: p,
                days_ago: 0,
                returned,
                zero_reason,
                round,
                uncited,
                trace: tr,
            },
        )
        .await;
    }
    // 3 日前: u0 のスコア下限のゼロ件 2 回・u1 の普通の検索。
    let t5 = trace(5);
    for (p, returned, zero_reason) in [
        ("u0", 0, Some("below_min_score_all")),
        ("u0", 0, Some("below_min_score_all")),
        ("u1", 4, None),
    ] {
        insert_search(
            pool,
            &tenant,
            &Search {
                org: "acme",
                principal: p,
                days_ago: 3,
                returned,
                zero_reason,
                round: None,
                uncited: None,
                trace: &t5,
            },
        )
        .await;
    }
    // 同じテナントの別 org・別テナントのゼロ件（混ざってはいけない）。
    let other_tenant = format!("t-{}", Uuid::new_v4());
    for (t, org) in [(tenant.as_str(), "beta"), (other_tenant.as_str(), "acme")] {
        insert_search(
            pool,
            t,
            &Search {
                org,
                principal: "u0",
                days_ago: 0,
                returned: 0,
                zero_reason: Some("narrow_empty"),
                round: None,
                uncited: None,
                trace: &trace(77),
            },
        )
        .await;
    }

    // 本人申告: 今日 u4 が 👎「見つからなかった」で期待した文書を選び、診断は「候補に入らなかった」。
    let chat = ChatStore::connect(pool.clone(), Arc::new(AllowAll), None)
        .await
        .expect("chat store");
    let c = ctx(&tenant, "u4");
    let t = chat
        .create_thread(&c, "秘密の会話の題", false, None, None)
        .await
        .unwrap();
    let posted = chat
        .post_message(
            &c,
            t.id,
            "社外秘の検索語",
            &[],
            None,
            Some(false),
            false,
            &[],
            None,
        )
        .await
        .unwrap();
    chat.set_feedback(
        &c,
        t.id,
        posted.assistant_message_id,
        -1,
        Some("not_found"),
        None,
    )
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO message_feedback_expected \
           (tenant_id, org, message_id, user_id, file_id, trace_id, stage) \
         VALUES ($1, 'acme', $2, 'u4', $3, $4, 'not_retrieved')",
    )
    .bind(&tenant)
    .bind(posted.assistant_message_id)
    .bind(Uuid::new_v4())
    .bind(trace(6))
    .execute(pool)
    .await
    .unwrap();

    // 本人申告（trace なし）: u5 の 👎「見つからなかった」。診断も回答の信号も無い → 件数にだけ入る。
    let c5 = ctx(&tenant, "u5");
    let t5 = chat
        .create_thread(&c5, "会話", false, None, None)
        .await
        .unwrap();
    let p5 = chat
        .post_message(&c5, t5.id, "質問", &[], None, Some(false), false, &[], None)
        .await
        .unwrap();
    chat.set_feedback(
        &c5,
        t5.id,
        p5.assistant_message_id,
        -1,
        Some("not_found"),
        None,
    )
    .await
    .unwrap();

    // 本人申告（u3）: 診断の trace_id が形式違い → 件数・内訳には入るが事例には出ない。
    // 本人申告（u2）: 評価は今日だが、診断（trace）は 3 日前（人 2 人の日）→ 事例には出ない。
    for (user, stage, tr, diag_days_ago) in [
        ("u3", "outside_top_k", "not-a-trace".to_string(), 0),
        ("u2", "below_min_score", trace(7), 3),
    ] {
        let mid = self_report(&chat, &tenant, user).await;
        sqlx::query(
            "INSERT INTO message_feedback_expected \
               (tenant_id, org, message_id, user_id, file_id, trace_id, stage, created_at) \
             VALUES ($1, 'acme', $2, $3, $4, $5, $6, $7)",
        )
        .bind(&tenant)
        .bind(mid)
        .bind(user)
        .bind(Uuid::new_v4())
        .bind(tr)
        .bind(stage)
        .bind(noon_jst(diag_days_ago))
        .execute(pool)
        .await
        .unwrap();
    }

    Fixture {
        tenant,
        eng,
        solo,
        reported_thread: t.id,
    }
}

async fn misses(pool: &PgPool, f: &Fixture, r: &Range) -> Result<SearchMisses, ReportError> {
    let links = TraceLinks {
        tempo: Some("https://tempo.example/trace/{trace_id}".into()),
        langfuse: Some("https://langfuse.example/trace/{trace_id}".into()),
    };
    InsightsService::new(pool.clone())
        .search_misses(&ctx(&f.tenant, "admin"), r, &links)
        .await
}

#[tokio::test]
async fn misses_follow_the_range_and_stay_in_the_tenant() {
    let Some(pool) = setup().await else { return };
    let f = seed(&pool).await;
    let today = today_jst();

    // 今日だけ: 検索 6・ゼロ件 2・引用されず 1・検索し直し 1・本人申告 4。他 org・他テナントは入らない。
    let m = misses(&pool, &f, &range(today, today, None)).await.unwrap();
    assert_eq!(m.days.len(), 1);
    assert_eq!(
        (
            m.totals.searches,
            m.totals.zero,
            m.totals.uncited,
            m.totals.retried,
            m.totals.self_reported
        ),
        (6, 2, 1, 1, 4)
    );
    let causes: Vec<_> = m
        .causes
        .iter()
        .map(|c| (c.group.as_str(), c.count))
        .collect();
    // 候補なし（ゼロ件）＋候補に入らず（診断）＝ retrieval 2、件数の外（診断）＝ rank 1、
    // 関連が低い（3 日前の診断だが評価は今日）＝ rerank 1、権限 1。narrow（他 org・他テナント）は無い。
    // 診断は評価した日で数える。
    assert_eq!(
        causes,
        vec![("retrieval", 2), ("rank", 1), ("rerank", 1), ("authz", 1)]
    );

    // 3 日前〜今日: 4 日分、ゼロ件は 4、内訳のスコア下限はゼロ件 2＋診断 1 の 3。
    let wide = misses(&pool, &f, &range(today - Duration::days(3), today, None))
        .await
        .unwrap();
    assert_eq!(wide.days.len(), 4);
    assert_eq!(wide.days[0].day, today - Duration::days(3));
    assert_eq!((wide.days[0].searches, wide.days[0].zero), (3, 2));
    assert_eq!((wide.days[1].searches, wide.days[2].searches), (0, 0));
    assert_eq!((wide.totals.searches, wide.totals.zero), (9, 4));
    assert!(wide
        .causes
        .iter()
        .any(|c| c.group == "rerank" && c.count == 3));
    assert_ne!(m.causes, wide.causes);

    // 他テナント・他 org から見ると、こちらの記録は 1 件も見えない（自分のゼロ件 1 件だけ）。
    let beta = InsightsService::new(pool.clone())
        .search_misses(
            &ctx_in(&f.tenant, "beta", "admin"),
            &range(today, today, None),
            &TraceLinks::default(),
        )
        .await
        .unwrap();
    assert_eq!((beta.totals.searches, beta.totals.zero), (1, 1));
    assert_eq!(beta.totals.self_reported, 0);
    assert_eq!(beta.causes.len(), 1);
    assert_eq!(beta.causes[0].group, "narrow");
}

#[tokio::test]
async fn cases_show_trace_ids_without_text_or_people() {
    let Some(pool) = setup().await else { return };
    let f = seed(&pool).await;
    let today = today_jst();
    let m = misses(&pool, &f, &range(today, today, None)).await.unwrap();
    assert!(!m.cases_hidden);
    // ゼロ件 2・引用されず 1・検索し直し 1・本人申告 1（普通の検索は事例にならない）。
    // trace の無い本人申告（u5）・形式違いの trace（u3）・trace が少人数の日のもの（u2）は
    // 件数に入るが、事例には出ない。
    assert_eq!(m.totals.self_reported, 4);
    assert!(m.cases.iter().all(|c| c.trace_id != Some(trace(7))));
    assert_eq!(m.cases.len(), 5);
    assert!(m.cases.iter().all(|c| c.trace_id.is_some()));
    let traces: Vec<_> = m.cases.iter().filter_map(|c| c.trace_id.clone()).collect();
    for t in [1, 2, 3, 4] {
        assert!(traces.contains(&trace(t)), "trace {t}");
    }
    // 本人申告は診断の段階を原因に持ち、trace は診断（回答の信号が無いので）。
    let reported = m
        .cases
        .iter()
        .find(|c| c.kinds == vec!["self_reported"])
        .unwrap();
    assert_eq!(reported.cause_group.as_deref(), Some("retrieval"));
    assert_eq!(reported.trace_id.as_deref(), Some(trace(6).as_str()));
    // 監査ログを絞る日は trace（診断）の記録時刻。検索の事例では検索の時刻。
    assert!(reported.trace_at.is_some());
    assert!(m.cases.iter().all(|c| c.trace_at.is_some()));
    let zero = m
        .cases
        .iter()
        .find(|c| c.trace_id.as_deref() == Some(trace(1).as_str()))
        .unwrap();
    assert_eq!(zero.kinds, vec!["zero"]);
    assert_eq!(
        zero.tempo_url.as_deref(),
        Some(format!("https://tempo.example/trace/{}", trace(1)).as_str())
    );
    assert_eq!(
        zero.langfuse_url.as_deref(),
        Some(format!("https://langfuse.example/trace/{}", trace(1)).as_str())
    );
    assert!(m
        .cases
        .iter()
        .any(|c| c.kinds == vec!["retried"] && c.trace_id.as_deref() == Some(&trace(4))));
    assert!(m.cases.iter().all(|c| c.trace_id != Some(trace(77))));

    // 応答全体に、検索した人・会話の題・発話・会話 ID が入っていない。
    let json = serde_json::to_string(&m).unwrap();
    for needle in [
        "\"u0\"",
        "\"u4\"",
        "u0@example.com",
        "秘密の会話の題",
        "社外秘の検索語",
        "principal",
        &f.reported_thread.to_string(),
    ] {
        assert!(!json.contains(needle), "{needle} が応答に入っている");
    }
}

#[tokio::test]
async fn small_groups_hide_cases_and_reject_small_departments() {
    let Some(pool) = setup().await else { return };
    let f = seed(&pool).await;
    let today = today_jst();
    let three = today - Duration::days(3);

    // 3 日前はワークフロー 4 本（ディレクトリにいない主体）も検索したが、人は u0・u1 の 2 人だけ。
    // 主体は 6 でも人数は 2 → 件数は出すが事例は伏せる。
    for i in 0..4 {
        insert_search(
            &pool,
            &f.tenant,
            &Search {
                org: "acme",
                principal: &format!("workflow:wf-{i}"),
                days_ago: 3,
                returned: 0,
                zero_reason: Some("no_candidates"),
                round: None,
                uncited: None,
                trace: &trace(50 + i),
            },
        )
        .await;
    }
    let m = misses(&pool, &f, &range(three, three, None)).await.unwrap();
    assert!(m.cases_hidden);
    assert!(m.cases.is_empty());
    assert_eq!(m.totals.zero, 6);

    // 1 人の部署は断る。6 人の部署は絞れる（u6 は solo なので今日の記録は全部 eng）。
    assert!(matches!(
        misses(&pool, &f, &range(today, today, Some(&f.solo))).await,
        Err(ReportError::GroupTooSmall)
    ));
    let eng = misses(&pool, &f, &range(today, today, Some(&f.eng)))
        .await
        .unwrap();
    assert_eq!((eng.totals.searches, eng.totals.self_reported), (6, 4));
    // 3 日前の内訳に、今日評価された本人申告の診断（関連が低い）は入らない（評価した日で数える）。
    let rerank = m.causes.iter().find(|c| c.group == "rerank").unwrap();
    assert!(rerank.details.iter().all(|d| d.source == "zero_reason"));

    // 3 日前〜今日: 期間全体では 6 人が検索したので事例は出すが、2 人しか検索していない
    // 3 日前の事例（trace 5）は出さない。件数には入る。
    let wide = misses(&pool, &f, &range(three, today, None)).await.unwrap();
    assert!(!wide.cases_hidden);
    assert_eq!(wide.totals.zero, 8);
    assert!(wide
        .cases
        .iter()
        .all(|c| c.trace_id != Some(trace(5)) && c.trace_id != Some(trace(50))));
    assert!(wide
        .cases
        .iter()
        .all(|c| c.at >= noon_jst(0) - Duration::hours(12)));
}
