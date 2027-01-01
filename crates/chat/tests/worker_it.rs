//! 生成ワーカーのエンドツーエンド結合テスト（Task 3.5 / 3.11）。
//!
//! `STORAGE_TEST_DATABASE_URL` が設定されている時のみ実行。実 LLM の代わりに決定的 stub
//! プロバイダを使い、**ChatWorker → llm-gateway(stub) → sink(append+projection) → SSE event_stream**
//! の実コード経路を走らせて、送信→ストリーミング→確定→復元購読が通ることを検証する。

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::print_stderr
)]

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use authz::{
    AuthContext, AuthzClient, AuthzError, Consistency, FgaObject, ObjectType, Principal,
    ReadTupleKey, Relation, Subject,
};
use chat::{ChatStore, ChatWorker, ContentBlock, StreamEventKind, WorkerConfig};
use futures::stream::StreamExt;
use llm_gateway::{
    GatewayConfig, LlmGateway, ModelCatalog, ModelEntry, ProviderConfig, ProviderKind,
};
use sqlx::{postgres::PgPoolOptions, PgPool};

mod isolated_db;
use isolated_db::IsolatedDb;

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
        .expect("Postgres へ接続できること");
    sqlx::migrate!("../../migrations")
        .run(&pool)
        .await
        .expect("マイグレーション適用");
    Some(pool)
}

fn ctx(tenant: &str) -> AuthContext {
    AuthContext::new(
        Principal {
            kind: authz::PrincipalKind::User,
            id: "alice".into(),
            email: None,
            groups: vec![],
            roles: vec![],
            tenant_id: Some(tenant.into()),
        },
        "acme".into(),
        authz::TenantId::parse(tenant).unwrap(),
    )
}

fn stub_gateway(pool: PgPool) -> LlmGateway {
    let config = GatewayConfig {
        provider: ProviderConfig {
            kind: ProviderKind::Stub,
            base_url: None,
            api_key: None,
            user_agent: None,
            session_header: None,
            ..Default::default()
        },
        catalog: ModelCatalog {
            default_model: "m".into(),
            models: vec![ModelEntry {
                id: "m".into(),
                real_id: None,
                prompt_price_micros_per_mtok: 0,
                completion_price_micros_per_mtok: 0,
                context_window_tokens: None,
                ..Default::default()
            }],
        },
        langfuse: None,
        ..Default::default()
    };
    LlmGateway::build(pool, reqwest::Client::new(), config).expect("gateway")
}

/// 既定プロバイダが OpenAI 互換の `base_url`（[`rejecting_provider`]）を指す gateway。
fn rejecting_gateway(pool: PgPool, base_url: String) -> LlmGateway {
    let config = GatewayConfig {
        provider: ProviderConfig {
            kind: ProviderKind::Openai,
            base_url: Some(base_url),
            api_key: Some("k".into()),
            ..Default::default()
        },
        catalog: ModelCatalog {
            default_model: "m".into(),
            models: vec![ModelEntry {
                id: "m".into(),
                ..Default::default()
            }],
        },
        ..Default::default()
    };
    LlmGateway::build(pool, reqwest::Client::new(), config).expect("gateway")
}

/// ワーカーの依存束（全 None＝ツール無しの素の生成）。テスト間で共有する。
fn test_deps(gateway: LlmGateway) -> chat::WorkerDeps {
    chat::WorkerDeps {
        gateway,
        search: None,
        sandbox: None,
        artifacts: None,
        web_search: None,
        parser: None,
        storage: None,
        workflow_resolver: None,
        skill_artifacts: None,
        skill_catalog: None,
        workflow_store: None,
        workflow_catalog: None,
        collab: None,
        tabular: None,
        office: None,
        office_live: None,
        office_creator: None,
        office_engine: None,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn worker_generates_streams_and_persists_projection() {
    let Some(pool) = setup().await else { return };
    let tenant = format!("t-{}", uuid::Uuid::new_v4());
    let store = ChatStore::connect(pool.clone(), Arc::new(AllowAll), None)
        .await
        .unwrap();
    let gateway = stub_gateway(pool.clone());
    let worker = ChatWorker::new(
        pool.clone(),
        store.clone(),
        test_deps(gateway),
        WorkerConfig {
            system_prompt: "あなたはアシスタントです。".into(),
            model: Some("m".into()),
            // Coverage（cargo-llvm-cov）は計装＋全テスト並列で 1 step が大きく遅くなる。
            // 30s では worker のリース失効で run が orphan 化して flake るため余裕を持たせる。
            lease_secs: 120,
            max_steps: 4,
            ..Default::default()
        },
    );
    // 生成ワーカーを起動（jobq を消費）。
    worker.spawn(1);

    let c = ctx(&tenant);
    let thread = store
        .create_thread(&c, "t", false, None, None)
        .await
        .unwrap();
    let res = store
        .post_message(
            &c,
            thread.id,
            "hello world",
            &[],
            None,
            Some(false),
            false,
            &[],
            None,
        )
        .await
        .unwrap();

    // SSE 相当の event_stream を drain し、トークン→done を受け取る。
    let mut rx = store.event_stream(c.tenant_id(), res.run_id, 0);
    let mut text = String::new();
    let mut done = false;
    let mut title_event = None;
    for _ in 0..500 {
        let next = tokio::time::timeout(Duration::from_secs(15), rx.next())
            .await
            .expect("イベント待ちがタイムアウト（ワーカーが生成しない）");
        let Some(ev) = next else { break };
        match ev.event {
            StreamEventKind::Token { text: t } => text.push_str(&t),
            StreamEventKind::ThreadTitle { title } => title_event = Some(title),
            StreamEventKind::Done { .. } => {
                done = true;
                break;
            }
            StreamEventKind::Error { message } => panic!("生成失敗: {message}"),
            _ => {}
        }
    }
    assert!(done, "done イベントを受け取ること");
    assert!(
        text.contains("hello world"),
        "stub 応答が本文を含むこと: {text:?}"
    );

    // message.content に projection が書き戻されている（接続非依存生成の確定）。
    let msgs = store.get_messages(&c, thread.id, None).await.unwrap();
    let asst = msgs
        .iter()
        .find(|m| m.id == res.assistant_message_id)
        .expect("assistant メッセージ");
    let has_text = asst.content.iter().any(|b| match b {
        ContentBlock::Text { text } => text.contains("hello world"),
        _ => false,
    });
    assert!(has_text, "確定メッセージに本文 projection が残ること");

    // 自動タイトル: 最初の発話から付き、`done` より前にイベントが届く（stub は包みの中の
    // 最初の行＝発話をそのまま返す）。
    assert_eq!(
        title_event.as_deref(),
        Some("hello world"),
        "thread_title イベントが done より前に届くこと"
    );
    let titled = store.get_thread(&c, thread.id, None).await.unwrap();
    assert_eq!(
        titled.title, "hello world",
        "仮タイトルが生成タイトルに置き換わる"
    );
    // 確定後は付け直さない（材料を返さない）。
    assert!(store
        .title_seed(thread.id, &tenant)
        .await
        .unwrap()
        .is_none());

    // 会計が刻まれている（tenant スコープ・冪等キー）。
    let usage_count: i64 =
        sqlx::query_scalar("SELECT count(*) FROM llm_usage WHERE tenant_id = $1")
            .bind(&tenant)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(usage_count >= 1, "llm_usage に会計行が刻まれること");

    // コンテキスト使用量が記録され、再訪時に引ける（チャット画面のコンテキスト表示）。
    let usage = store
        .latest_context_usage(thread.id, &tenant)
        .await
        .unwrap()
        .expect("context_usage が記録されること");
    assert!(usage.used_tokens > 0);
    assert_eq!(
        usage.used_tokens,
        usage.categories.iter().map(|c| c.tokens).sum::<u64>(),
        "内訳の合計が総量と一致すること"
    );
    // 別テナントからは引けない（tenant スコープ）。
    assert!(store
        .latest_context_usage(thread.id, "other-tenant")
        .await
        .unwrap()
        .is_none());
}

/// system プロンプトの末尾に、run の作成時刻から決めた「今日の日付」が入り、実際にモデルへ
/// 届く（#546・stub の `echosystem:` で受け取った system を本文に返させて確かめる）。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn system_prompt_carries_todays_date_from_run_creation() {
    let Some(pool) = setup().await else { return };
    let tenant = format!("t-{}", uuid::Uuid::new_v4());
    let store = ChatStore::connect(pool.clone(), Arc::new(AllowAll), None)
        .await
        .unwrap();
    let worker = ChatWorker::new(
        pool.clone(),
        store.clone(),
        test_deps(stub_gateway(pool.clone())),
        WorkerConfig {
            system_prompt: "あなたはアシスタントです。".into(),
            model: Some("m".into()),
            lease_secs: 120,
            max_steps: 4,
            ..Default::default()
        },
    );
    worker.spawn(1);

    let c = ctx(&tenant);
    let thread = store
        .create_thread(&c, "t", false, None, None)
        .await
        .unwrap();
    let res = store
        .post_message(
            &c,
            thread.id,
            "echosystem:",
            &[],
            None,
            Some(false),
            false,
            &[],
            None,
        )
        .await
        .unwrap();

    let mut rx = store.event_stream(c.tenant_id(), res.run_id, 0);
    let mut text = String::new();
    for _ in 0..500 {
        let next = tokio::time::timeout(Duration::from_secs(15), rx.next())
            .await
            .expect("イベント待ちがタイムアウト（ワーカーが生成しない）");
        let Some(ev) = next else { break };
        match ev.event {
            StreamEventKind::Token { text: t } => text.push_str(&t),
            StreamEventKind::Done { .. } => break,
            StreamEventKind::Error { message } => panic!("生成失敗: {message}"),
            _ => {}
        }
    }
    // 期待する日付は run の作成時刻を既定のタイムゾーン（Asia/Tokyo）で見たもの。
    let created: chrono::DateTime<chrono::Utc> =
        sqlx::query_scalar("SELECT created_at FROM generation_run WHERE run_id = $1")
            .bind(res.run_id)
            .fetch_one(&pool)
            .await
            .unwrap();
    let d = created.with_timezone(&chrono_tz::Asia::Tokyo).date_naive();
    let want = format!(
        "{}年{}月{}日",
        chrono::Datelike::year(&d),
        chrono::Datelike::month(&d),
        chrono::Datelike::day(&d)
    );
    assert!(
        text.starts_with("system: あなたはアシスタントです。"),
        "設定の system がそのまま先頭に来ること: {text:?}"
    );
    assert!(
        text.contains(&want) && text.contains("（Asia/Tokyo）"),
        "今日の日付（{want}）が system に入ること: {text:?}"
    );
}

/// 本人のカスタム指示（#900）が区切り付きで system に入り、実際にモデルへ届く。置く位置は
/// 設定の system の後・今日の日付の前。エージェント経路と古典経路の両方で確かめる。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn custom_instructions_reach_the_model_in_system_prompt() {
    for classic_rag in [false, true] {
        // 経路ごとに専用 DB（ほかのテストのワーカーに run を拾わせない＝確かめたい経路で生成させる）。
        let Some((pool, _db)) = isolated_setup("custom_instr").await else {
            return;
        };
        let tenant = format!("t-{}", uuid::Uuid::new_v4());
        let store = ChatStore::connect(pool.clone(), Arc::new(AllowAll), None)
            .await
            .unwrap();
        let worker = ChatWorker::new(
            pool.clone(),
            store.clone(),
            test_deps(stub_gateway(pool.clone())),
            WorkerConfig {
                system_prompt: "あなたはアシスタントです。".into(),
                model: Some("m".into()),
                lease_secs: 120,
                max_steps: 4,
                classic_rag,
                ..Default::default()
            },
        );
        let handles = worker.spawn(1);

        let c = ctx(&tenant);
        store
            .put_custom_instructions(
                &c,
                chat::CustomInstructions {
                    about: "法人営業。提案書の作成が多い。".into(),
                    style: "結論を先に。".into(),
                    tone: chat::custom_instructions::CustomInstructionTone::Concise,
                },
                None,
            )
            .await
            .unwrap();
        let thread = store
            .create_thread(&c, "t", false, None, None)
            .await
            .unwrap();
        let res = store
            .post_message(
                &c,
                thread.id,
                "echosystem:",
                &[],
                None,
                Some(false),
                false,
                &[],
                None,
            )
            .await
            .unwrap();
        let mut rx = store.event_stream(c.tenant_id(), res.run_id, 0);
        let mut text = String::new();
        for _ in 0..500 {
            let next = tokio::time::timeout(Duration::from_secs(15), rx.next())
                .await
                .expect("イベント待ちがタイムアウト（ワーカーが生成しない）");
            let Some(ev) = next else { break };
            match ev.event {
                StreamEventKind::Token { text: t } => text.push_str(&t),
                StreamEventKind::Done { .. } => break,
                StreamEventKind::Error { message } => panic!("生成失敗: {message}"),
                _ => {}
            }
        }
        assert!(
            text.starts_with("system: あなたはアシスタントです。\n\n# ユーザーのカスタム指示\n"),
            "設定の system の直後にカスタム指示の節が来ること（classic_rag={classic_rag}）: {text:?}"
        );
        for want in [
            "<custom_instructions>",
            "[ユーザーについて]\n法人営業。提案書の作成が多い。",
            "[答え方の希望]\n結論を先に。",
            "[口調]\n前置きや繰り返しを省き",
        ] {
            assert!(
                text.contains(want),
                "{want} が届くこと（classic_rag={classic_rag}）: {text:?}"
            );
        }
        let section_end = text.find("</custom_instructions>").expect("閉じ区切り");
        let today = text.find("今日は ").expect("今日の日付");
        assert!(section_end < today, "日付は最後に置く: {text:?}");
        for h in handles {
            h.abort();
        }
    }
}

/// 生成中に送った発話は**受理され、順番に 1 本ずつ**生成される。
///
/// 並行に走らせると後の run が前の run の出力を含まない履歴で生成し（発話順と応答が食い違う）、
/// 同じワークスペースへ同時に書き、承認カードが 2 本同時に出る。UI の「順番待ち」はこの
/// サーバ側直列化が前提で、ページを離れても消えないのはメッセージがサーバにあるため。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn messages_sent_during_generation_are_queued_and_run_in_order() {
    // 専用 DB（共有 DB だと、ほかのテストのワーカーがこのスレッドの run を claim したまま、その
    // テストの終わりとともに消え、リースが切れるまで run が進まない＝待ちが尽きて落ちる）。
    let Some((pool, _db)) = isolated_setup("chat_queue_order").await else {
        return;
    };
    let tenant = format!("t-{}", uuid::Uuid::new_v4());
    let store = ChatStore::connect(pool.clone(), Arc::new(AllowAll), None)
        .await
        .unwrap();
    let gateway = stub_gateway(pool.clone());
    // 並列 consumer を複数立てて「同時に claim され得る」状況を作る。
    let workers = ChatWorker::new(
        pool.clone(),
        store.clone(),
        test_deps(gateway),
        WorkerConfig {
            system_prompt: "あなたはアシスタントです。".into(),
            model: Some("m".into()),
            lease_secs: 120,
            max_steps: 4,
            ..Default::default()
        },
    )
    .spawn(4);
    // テストの終わりでワーカーを止める（専用 DB なので、ほかのテストの run は拾わない）。
    let _workers = AbortOnDrop(workers);

    let c = ctx(&tenant);
    let thread = store
        .create_thread(&c, "t", false, None, None)
        .await
        .unwrap();
    let post = |text: &'static str| {
        let store = store.clone();
        let c = c.clone();
        let thread_id = thread.id;
        async move {
            store
                .post_message(
                    &c,
                    thread_id,
                    text,
                    &[],
                    None,
                    Some(false),
                    false,
                    &[],
                    None,
                )
                .await
                .unwrap()
        }
    };
    // 1 本目は `slow:` で数秒かかる生成にし、その最中に 2・3 本目を積む
    // （速い stub のままだと 3 本が瞬時に流れ、順番待ちの経路を通らないことがある）。
    let first = post("slow:3 first").await;
    let second = post("second").await;
    let third = post("third").await;

    // 全部終わるまで待つ。**この間ずっと同時実行は 1 本まで**（直列化の本体）。
    // 「先行が走っている間、後続が queued のまま」という瞬間の観測は標本抽出になるため、
    // 決定的な検証は `earlier_unfinished_run_blocks_later_ones_until_it_ends` が持つ。
    // 待ちは**計装ビルド基準**で取る。素のビルドなら 1 秒で終わるが、Coverage ジョブ
    // （cargo-llvm-cov）では同じ 3 本が桁で遅くなり、60 秒だと `slow:3` の 1 本目を待つ間に
    // 尽きて落ちる（実測でそうなった）。ここが見ているのは順序と直列性であって速度ではない。
    let mut completed = false;
    for _ in 0..1_800 {
        let running: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM generation_run WHERE thread_id = $1 AND status = 'running'",
        )
        .bind(thread.id)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert!(running <= 1, "同一スレッドで同時に走る run は 1 本まで");
        let done: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM generation_run WHERE thread_id = $1 AND status = 'done'",
        )
        .bind(thread.id)
        .fetch_one(&pool)
        .await
        .unwrap();
        if done == 3 {
            completed = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    if !completed {
        // 落ちたときに、どの run がどこで止まったかを残す（状態・試行・リース・ジョブの有無）。
        let runs: Vec<String> = sqlx::query_scalar(
            "SELECT format('%s attempt=%s fencing=%s lease_valid=%s job=%s', r.status, r.attempt, \
                    r.fencing_token, r.lease_until > now(), \
                    EXISTS (SELECT 1 FROM job_queue j WHERE j.payload->>'run_id' = r.run_id::text)) \
             FROM generation_run r WHERE r.thread_id = $1 AND r.tenant_id = $2 \
             ORDER BY r.created_at, r.run_id",
        )
        .bind(thread.id)
        .bind(&tenant)
        .fetch_all(&pool)
        .await
        .unwrap();
        panic!("積んだ 3 本すべてが生成されること: {runs:?}");
    }

    // 3 本とも完走し、発話順どおりに終わっている。
    let order: Vec<uuid::Uuid> = sqlx::query_scalar(
        "SELECT run_id FROM generation_run WHERE thread_id = $1 AND status = 'done' \
         ORDER BY updated_at, run_id",
    )
    .bind(thread.id)
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(
        order,
        vec![first.run_id, second.run_id, third.run_id],
        "発話順に生成されること"
    );

    // 後続の履歴には先行の応答が含まれる（＝直列化が履歴として効いている）。
    let msgs = store.get_messages(&c, thread.id, None).await.unwrap();
    let asst_bodies: Vec<String> = msgs
        .iter()
        .filter(|m| m.role == chat::Role::Assistant)
        .map(|m| {
            m.content
                .iter()
                .filter_map(|b| match b {
                    ContentBlock::Text { text } => Some(text.clone()),
                    _ => None,
                })
                .collect()
        })
        .collect();
    assert_eq!(asst_bodies.len(), 3, "3 本とも確定していること");
    assert!(
        asst_bodies.iter().all(|t| !t.is_empty()),
        "空の応答が残らないこと: {asst_bodies:?}"
    );
}

/// 直列化の述語そのものを決定的に検証する。
///
/// 上の完走テストは stub が速すぎて「実際に待たされた」瞬間を捉えられないことがあるため、
/// 順番待ちの判定と**待ちが解けること**をここで直接押さえる。run 行は SQL で直接作る:
/// `post_message` は jobq へも載せるので、同じバイナリの他テストのワーカー（共有レーン）が
/// 拾ってしまい状態が動く。
#[tokio::test]
async fn earlier_unfinished_run_blocks_later_ones_until_it_ends() {
    let Some(pool) = setup().await else { return };
    let tenant = format!("t-{}", uuid::Uuid::new_v4());
    let store = ChatStore::connect(pool.clone(), Arc::new(AllowAll), None)
        .await
        .unwrap();
    let c = ctx(&tenant);
    let thread = store
        .create_thread(&c, "t", false, None, None)
        .await
        .unwrap();

    /// `queued` な run を 1 本作る（jobq へは載せない）。
    async fn seed_run(pool: &PgPool, tenant: &str, thread_id: uuid::Uuid) -> uuid::Uuid {
        let msg: uuid::Uuid = sqlx::query_scalar(
            "INSERT INTO message (thread_id, org, tenant_id, role, content) \
             VALUES ($1, 'o', $2, 'assistant', '[]'::jsonb) RETURNING id",
        )
        .bind(thread_id)
        .bind(tenant)
        .fetch_one(pool)
        .await
        .unwrap();
        sqlx::query_scalar(
            "INSERT INTO generation_run (message_id, thread_id, org, tenant_id, actor, status) \
             VALUES ($1, $2, 'o', $3, 'u', 'queued') RETURNING run_id",
        )
        .bind(msg)
        .bind(thread_id)
        .bind(tenant)
        .fetch_one(pool)
        .await
        .unwrap()
    }

    let mut runs = Vec::new();
    for _ in 0..3 {
        runs.push(seed_run(&pool, &tenant, thread.id).await);
    }

    assert!(
        !store.blocked_by_earlier_run(runs[0]).await.unwrap(),
        "先頭は誰も待たない"
    );
    for later in &runs[1..] {
        assert!(
            store.blocked_by_earlier_run(*later).await.unwrap(),
            "後続は先行が終わるまで待つ"
        );
    }

    // 先頭が端末化すると 2 本目の待ちだけが解ける（3 本目はまだ 2 本目を待つ）。
    let detail = "agent: llm error: openai 502: {\"workspace\":\"wrk_01\"} https://api.example.com";
    let before = store.get_thread(&c, thread.id, None).await.unwrap();
    assert_eq!(before.run_status, Some(chat::RunStatus::Queued));
    sqlx::query("UPDATE generation_run SET checkpoint = '{}' WHERE run_id = $1")
        .bind(runs[0])
        .execute(&pool)
        .await
        .unwrap();
    assert!(store
        .force_fail_run(runs[0], "表示用の定型文", detail)
        .await
        .unwrap());
    // 会話へ出る Error イベントには定型文だけが載り、上流の詳細は last_error にだけ残る（#592）。
    let shown: String = sqlx::query_scalar(
        "SELECT payload->>'message' FROM generation_event WHERE run_id = $1 AND type = 'error'",
    )
    .bind(runs[0])
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(shown, "表示用の定型文");
    let (status, last_error): (String, Option<String>) =
        sqlx::query_as("SELECT status, last_error FROM generation_run WHERE run_id = $1")
            .bind(runs[0])
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(status, "failed");
    assert_eq!(last_error.as_deref(), Some(detail));
    let kept: bool =
        sqlx::query_scalar("SELECT checkpoint IS NOT NULL FROM generation_run WHERE run_id = $1")
            .bind(runs[0])
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(!kept, "再開しない run の途中の文脈は残さない");
    // 強制失敗でも会話の更新日が進む（履歴の先頭へ上がり、「生成が終了」の根拠になる）。
    let after = store.get_thread(&c, thread.id, None).await.unwrap();
    assert!(
        after.updated_at > before.updated_at,
        "強制失敗で更新日が進む"
    );
    assert!(!store.blocked_by_earlier_run(runs[1]).await.unwrap());
    assert!(store.blocked_by_earlier_run(runs[2]).await.unwrap());

    // 別スレッドの run は互いに待たない（直列化はスレッド単位）。
    let other = store
        .create_thread(&c, "other", false, None, None)
        .await
        .unwrap();
    let other_run = seed_run(&pool, &tenant, other.id).await;
    assert!(
        !store.blocked_by_earlier_run(other_run).await.unwrap(),
        "スレッドを跨いで待たせない"
    );
}

/// このテスト専用のデータベースを作って migration を当てる。
///
/// 生成ジョブの待ち行列は全テストで共有なので、同じ DB では他のテスト（並列に走る別プロセス）の
/// ワーカーがジョブを拾い、自分の gateway（stub）で生成を成功させてしまう。
/// 立てたワーカーのタスクを、持ち主が抜けるときに止める。
struct AbortOnDrop(Vec<tokio::task::JoinHandle<()>>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        for h in &self.0 {
            h.abort();
        }
    }
}

/// 専用 DB（持ち主の `IsolatedDb` が抜けるときに消える）と、そこへのプールを返す。
/// 返した `IsolatedDb` はテストの終わりまで束縛しておくこと（`_` に捨てるとすぐ消える）。
async fn isolated_setup(prefix: &str) -> Option<(PgPool, IsolatedDb)> {
    let db = IsolatedDb::create(prefix).await?;
    let pool = PgPoolOptions::new()
        .max_connections(5)
        .connect(db.url())
        .await
        .expect("テスト用 DB へ接続できること");
    Some((pool, db))
}

/// 専用 DB の持ち主は、接続が握られたままテストが panic しても DB を消す（#990 の回帰）。
/// 片付けが `Drop` から外れると、ほかのテストは通ったまま DB だけが溜まるので、ここで直接確かめる。
///
/// 接続は親タスクが握り続ける（持ち主より先に返らないようにする）。子タスクは持ち主だけを持って
/// わざと panic し、その panic の内容まで確かめる（ほかの理由の panic で通らないように）。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn isolated_db_is_dropped_even_when_the_test_panics_holding_a_connection() {
    const MESSAGE: &str = "わざと落とす（片付けの確認）";
    let Ok(admin_url) = shiki_testenv::var("STORAGE_TEST_DATABASE_URL") else {
        return;
    };
    let (pool, db) = isolated_setup("chat_drop_on_panic")
        .await
        .expect("専用 DB を作れること");
    let name = db.name().to_string();
    let held = pool.acquire().await.expect("接続を借りられること");
    let outcome = tokio::spawn(async move {
        let _db = db;
        panic!("{MESSAGE}");
    })
    .await;
    let payload = outcome.expect_err("子タスクは panic する").into_panic();
    let message = payload
        .downcast_ref::<String>()
        .map(String::as_str)
        .or_else(|| payload.downcast_ref::<&str>().copied());
    assert_eq!(message, Some(MESSAGE), "わざと起こした panic で終わる");

    let admin = PgPoolOptions::new()
        .max_connections(1)
        .connect(&admin_url)
        .await
        .expect("Postgres へ接続できること");
    let left: i64 = sqlx::query_scalar("SELECT count(*) FROM pg_database WHERE datname = $1")
        .bind(&name)
        .fetch_one(&admin)
        .await
        .unwrap();
    admin.close().await;
    assert_eq!(
        left, 0,
        "接続が握られたままでも、panic のあと専用 DB {name} が消えていること"
    );
    // 接続は持ち主が消えるまで握っていた（FORCE で切られている）。
    drop(held);
}

/// どの要求にも 400 を返す OpenAI 互換のエンドポイント（プロバイダの拒否を再現する）。
async fn rejecting_provider() -> String {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        while let Ok((mut sock, _)) = listener.accept().await {
            tokio::spawn(async move {
                let mut buf = [0u8; 16384];
                let _ = sock.read(&mut buf).await;
                let body = r#"{"error":{"message":"The model is not supported when using Codex with a ChatGPT account.","type":"invalid_request_error"}}"#;
                let resp = format!(
                    "HTTP/1.1 400 Bad Request\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            });
        }
    });
    format!("http://{addr}/v1")
}

/// プロバイダが要求を受け付けない誤り（400・設定の誤り）は再試行せず、1 回目で失敗を確定する
/// （#877）。再試行の間は「生成中」に見え続けるため。カタログに無いモデルを指定すると gateway が
/// `LlmError::Config("unknown model")` を返すので、それで拒否を起こす。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rejected_generation_fails_once_without_retrying() {
    let Some((pool, _db)) = isolated_setup("chat_rejected").await else {
        return;
    };
    let tenant = format!("t-{}", uuid::Uuid::new_v4());
    let store = ChatStore::connect(pool.clone(), Arc::new(AllowAll), None)
        .await
        .unwrap();
    let worker = ChatWorker::new(
        pool.clone(),
        store.clone(),
        test_deps(rejecting_gateway(pool.clone(), rejecting_provider().await)),
        WorkerConfig {
            system_prompt: "あなたはアシスタントです。".into(),
            model: Some("m".into()),
            lease_secs: 120,
            max_steps: 4,
            ..Default::default()
        },
    );
    worker.spawn(1);

    let c = ctx(&tenant);
    let thread = store
        .create_thread(&c, "t", false, None, None)
        .await
        .unwrap();
    let res = store
        .post_message(
            &c,
            thread.id,
            "hi",
            &[],
            None,
            Some(false),
            false,
            &[],
            None,
        )
        .await
        .unwrap();

    // 再試行していれば backoff（数十秒）を挟むので、ここで待つ間に Error は届かない。
    let mut rx = store.event_stream(c.tenant_id(), res.run_id, 0);
    let mut error = None;
    for _ in 0..200 {
        let next = tokio::time::timeout(Duration::from_secs(20), rx.next())
            .await
            .expect("Error イベント待ちがタイムアウト（再試行して確定が遅れている）");
        let Some(ev) = next else { break };
        if let StreamEventKind::Error { message } = ev.event {
            error = Some(message);
            break;
        }
    }
    let message = error.expect("Error イベントを受け取ること");
    assert!(
        message.contains("別のモデル"),
        "次に何をすればよいかが分かる文言: {message}"
    );

    // Error の追記・run の failed 化・DLQ への移送は別々に進むので、Error の受信を同期点に
    // せず、期限付きで両方がそろうまで待つ（再試行していれば backoff の間そろわない）。
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    let (status, attempt, last_error, dead) = loop {
        let (status, attempt, last_error): (String, i32, Option<String>) = sqlx::query_as(
            "SELECT status, attempt, last_error FROM generation_run WHERE run_id = $1",
        )
        .bind(res.run_id)
        .fetch_one(&pool)
        .await
        .unwrap();
        let dead: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM job_queue_dead WHERE tenant_id = $1 AND payload->>'run_id' = $2",
        )
        .bind(&tenant)
        .bind(res.run_id.to_string())
        .fetch_one(&pool)
        .await
        .unwrap();
        if (status == "failed" && dead == 1) || tokio::time::Instant::now() >= deadline {
            break (status, attempt, last_error, dead);
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    };
    assert_eq!(status, "failed");
    assert_eq!(attempt, 1, "再試行していないこと");
    // 記録に残るのは誤りの種類の語まで。プロバイダの本文（文・要求の ID など）はサーバのログにだけ残る（BUG-87）。
    assert!(
        last_error
            .as_deref()
            .is_some_and(|e| e.contains("llm rejected")
                && e.contains("invalid_request_error")
                && !e.contains("Codex with a ChatGPT account")),
        "詳細はサーバのログにだけ残る: {last_error:?}"
    );
    // ジョブは再試行の待ち行列に戻らず DLQ へ移る。
    assert_eq!(dead, 1, "DLQ へ移ること");
}

/// 図を書かせる構成（`yui: true`）では、system に種類の早見が届き、`ui_reference` が提示されて
/// 種類ごとの書き方を返す。書かせない構成では提示しない（stub の `calltool:` が呼べず本文になる）。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ui_reference_is_offered_only_when_yui_is_enabled() {
    // 生成ジョブの待ち行列を他のテストのワーカーと共有しない（設定の違うワーカーに拾われない）。
    let Some((pool, _db)) = isolated_setup("chat_yui").await else {
        return;
    };
    let store = ChatStore::connect(pool.clone(), Arc::new(AllowAll), None)
        .await
        .unwrap();

    /// 1 発話を流し、本文と ui_reference の観測（あれば）を返す。
    async fn ask(store: &ChatStore, c: &AuthContext, text: &str) -> (String, Option<String>) {
        let thread = store.create_thread(c, "t", true, None, None).await.unwrap();
        let res = store
            .post_message(c, thread.id, text, &[], None, Some(true), false, &[], None)
            .await
            .unwrap();
        let mut rx = store.event_stream(c.tenant_id(), res.run_id, 0);
        let (mut body, mut call_id, mut observed) = (String::new(), None, None);
        for _ in 0..500 {
            let next = tokio::time::timeout(Duration::from_mins(1), rx.next())
                .await
                .expect("イベント待ちがタイムアウト（ワーカーが生成しない）");
            let Some(ev) = next else { break };
            match ev.event {
                StreamEventKind::Token { text: t } => body.push_str(&t),
                StreamEventKind::ToolCall { id, name, .. } if name == "ui_reference" => {
                    call_id = Some(id);
                }
                StreamEventKind::ToolResult {
                    tool_call_id,
                    ok,
                    content,
                } if Some(&tool_call_id) == call_id.as_ref() => {
                    assert!(ok, "ui_reference が失敗: {content}");
                    observed = Some(content);
                }
                StreamEventKind::Done { .. } => break,
                StreamEventKind::Error { message } => panic!("生成失敗: {message}"),
                _ => {}
            }
        }
        (body, observed)
    }

    let worker_config = |yui: bool| WorkerConfig {
        system_prompt: if yui {
            chat::with_yui_guide("あなたはアシスタントです。")
        } else {
            "あなたはアシスタントです。".into()
        },
        model: Some("m".into()),
        lease_secs: 120,
        max_steps: 4,
        yui,
        ..Default::default()
    };
    let call = r#"calltool:ui_reference {"kinds":["pie","calc"]}"#;

    let worker = ChatWorker::new(
        pool.clone(),
        store.clone(),
        test_deps(stub_gateway(pool.clone())),
        worker_config(true),
    );
    worker.spawn(1);
    let c = ctx(&format!("t-{}", uuid::Uuid::new_v4()));
    let (system, _) = ask(&store, &c, "echosystem:").await;
    assert!(
        system.contains("種類の早見:"),
        "早見が system に無い: {system}"
    );
    assert!(system.contains("`pie` 円グラフ"), "円グラフが早見に無い");
    let (_, observed) = ask(&store, &c, call).await;
    let observed = observed.expect("yui が有効なら ui_reference が提示される");
    assert!(observed.contains("## pie 円グラフ"), "{observed}");
    assert!(observed.contains("## calc 計算機"), "{observed}");
    assert!(observed.contains("```ui\npie "), "作例を含む: {observed}");

    // 書かせない構成は別の DB で（上のワーカーに拾われない）。
    let Some((pool, _db)) = isolated_setup("chat_yui_off").await else {
        return;
    };
    let store = ChatStore::connect(pool.clone(), Arc::new(AllowAll), None)
        .await
        .unwrap();
    let worker = ChatWorker::new(
        pool.clone(),
        store.clone(),
        test_deps(stub_gateway(pool.clone())),
        worker_config(false),
    );
    worker.spawn(1);
    let (_, observed) = ask(&store, &c, call).await;
    assert!(
        observed.is_none(),
        "yui が無効なら ui_reference は提示しない"
    );
}

/// 回答が途中で止まった理由（GAP-106）が、done イベントとメッセージに載り、読み直しても返る。
///
/// 出力の上限での打ち切りは stub の `truncate:`（本文を返して `MaxTokens` で終える）、手数の上限は
/// `loop:`（毎ターン tools[0] を呼び続ける）で起こす。古典 RAG の経路（エージェントモードでない発話）の
/// 打ち切りも同じに残す。自然に終わった回答・利用者の発話には付かない。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stop_reason_reaches_done_event_and_message() {
    use chat::{Role, StopReason};

    // 設定（手数の上限・提示するツール）が違うワーカーにジョブを拾わせない。
    let Some((pool, _db)) = isolated_setup("chat_stop").await else {
        return;
    };
    let store = ChatStore::connect(pool.clone(), Arc::new(AllowAll), None)
        .await
        .unwrap();
    let worker = ChatWorker::new(
        pool.clone(),
        store.clone(),
        test_deps(stub_gateway(pool.clone())),
        WorkerConfig {
            // `loop:` が呼ぶツールが要るので、図の書き方（ui_reference）を提示する。
            system_prompt: chat::with_yui_guide("あなたはアシスタントです。"),
            model: Some("m".into()),
            lease_secs: 120,
            max_steps: 2,
            yui: true,
            // エージェントモードでない発話は古典 RAG の経路で生成する。
            classic_rag: true,
            ..Default::default()
        },
    );
    worker.spawn(1);

    /// 1 発話を done まで流し、(回答の id, run の id, done の停止理由, 本文) を返す。
    async fn ask(
        store: &ChatStore,
        c: &AuthContext,
        thread_id: uuid::Uuid,
        text: &str,
        agent_mode: bool,
    ) -> (uuid::Uuid, uuid::Uuid, Option<StopReason>, String) {
        let res = store
            .post_message(
                c,
                thread_id,
                text,
                &[],
                None,
                Some(agent_mode),
                false,
                &[],
                None,
            )
            .await
            .unwrap();
        let mut rx = store.event_stream(c.tenant_id(), res.run_id, 0);
        let mut body = String::new();
        for _ in 0..500 {
            let next = tokio::time::timeout(Duration::from_mins(1), rx.next())
                .await
                .expect("イベント待ちがタイムアウト（ワーカーが生成しない）");
            let Some(ev) = next else { break };
            match ev.event {
                StreamEventKind::Token { text: t } => body.push_str(&t),
                StreamEventKind::Done {
                    message_id,
                    stop_reason,
                } => {
                    assert_eq!(message_id, res.assistant_message_id);
                    return (res.assistant_message_id, res.run_id, stop_reason, body);
                }
                StreamEventKind::Error { message } => panic!("生成失敗: {message}"),
                _ => {}
            }
        }
        panic!("done イベントが届かない: {text}");
    }

    let c = ctx(&format!("t-{}", uuid::Uuid::new_v4()));
    let thread = store
        .create_thread(&c, "t", true, None, None)
        .await
        .unwrap();

    let (truncated, truncated_run, stop, body) =
        ask(&store, &c, thread.id, "truncate:長い説明", true).await;
    assert_eq!(stop, Some(StopReason::Truncated), "出力の上限で切れた");
    assert!(body.contains("長い説明"), "切れるまでの本文は残る: {body}");

    let (step_limited, _, stop, _) = ask(&store, &c, thread.id, "loop:", true).await;
    assert_eq!(stop, Some(StopReason::StepLimit), "手数の上限で止まった");

    let (classic, _, stop, _) = ask(&store, &c, thread.id, "truncate:古典の経路", false).await;
    assert_eq!(
        stop,
        Some(StopReason::Truncated),
        "古典の経路でも打ち切りを残す"
    );

    let (plain, _, stop, _) = ask(&store, &c, thread.id, "こんにちは", true).await;
    assert_eq!(stop, None, "自然に終わった回答には付かない");

    // 読み直し（メッセージの取得）でも同じ理由が返る。
    let msgs = store.get_messages(&c, thread.id, None).await.unwrap();
    let reason = |id: uuid::Uuid| msgs.iter().find(|m| m.id == id).unwrap().stop_reason;
    assert_eq!(reason(truncated), Some(StopReason::Truncated));
    assert_eq!(reason(step_limited), Some(StopReason::StepLimit));
    assert_eq!(reason(classic), Some(StopReason::Truncated));
    assert_eq!(reason(plain), None);
    assert!(msgs
        .iter()
        .filter(|m| m.role == Role::User)
        .all(|m| m.stop_reason.is_none()));
    // API の形: 理由の無いメッセージには項目を出さない（今までどおりの JSON）。
    let json = serde_json::to_value(msgs.iter().find(|m| m.id == plain).unwrap()).unwrap();
    assert!(json.get("stop_reason").is_none(), "{json}");
    let json = serde_json::to_value(msgs.iter().find(|m| m.id == truncated).unwrap()).unwrap();
    assert_eq!(json["stop_reason"], "truncated");

    // 生成の後から開いた画面（replay）にも、DB に残した done の理由が届く。
    let replayed = store
        .replay_events(c.tenant_id(), truncated_run, 0)
        .await
        .unwrap();
    assert!(
        matches!(
            replayed.last().map(|e| &e.event),
            Some(StreamEventKind::Done {
                stop_reason: Some(StopReason::Truncated),
                ..
            })
        ),
        "{:?}",
        replayed.last()
    );
}

#[path = "worker_it/bug_report.rs"]
mod bug_report;
#[path = "worker_it/compaction.rs"]
mod compaction;
#[path = "worker_it/context_snapshot.rs"]
mod context_snapshot;
#[path = "worker_it/retrieval_signal.rs"]
mod retrieval_signal;
#[path = "worker_it/retry_takeover.rs"]
mod retry_takeover;
