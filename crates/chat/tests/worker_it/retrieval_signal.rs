//! 回答ごとの取りこぼし信号（`answer_retrieval_signal`・#40 の 2/3）の結合テスト。
//!
//! - エージェントモード（doc_search ツール: 開始順の枠 `begin`/`finish`）と古典 RAG（事前検索の
//!   `push`）の記録の形それぞれで、4 つの理由が行に残る。
//! - 1 回で引用まで行った回答は suspected_miss = false の行になる。
//! - 検索しなかった回答は行が無い（ワーカーを通して確かめる: 通常チャット・古典の両方）。
//! - 書き込みは別タスク: DB が詰まっていても呼び出しはすぐ返る。書き込みが失敗しても
//!   パニックせず、行が無いだけ。
//! - 行に本文（質問・チャンク本文）が出ない。

use super::*;
use agent_core::{RetrievalRecorder, SearchRecord};
use chat::model::Citation;
use rag::Relevance;

const SECRET: &str = "社外秘の質問文ZQX";

fn rec(hits: u32, top: Option<Relevance>, chunks: &[&str]) -> SearchRecord {
    SearchRecord {
        hits,
        top_relevance: top,
        chunk_ids: chunks.iter().map(|c| (*c).to_string()).collect(),
        reason: None,
        outcome: None,
    }
}

fn cite(n: u32, chunk: &str) -> ContentBlock {
    ContentBlock::Citation(Citation {
        cite_id: n,
        node_id: format!("node-{chunk}"),
        chunk_id: chunk.into(),
        snippet: format!("{SECRET} のチャンク本文"),
        page: None,
        heading_path: vec![],
        score: 1.0,
        version: Some(1),
        anchor: None,
        quote: None,
        boxes: Vec::new(),
        withheld: false,
        web: None,
    })
}

fn text(s: &str) -> ContentBlock {
    ContentBlock::Text {
        text: format!("{SECRET}について。{s}"),
    }
}

/// 記録の経路（エージェントモードのツール／古典の事前検索）。
#[derive(Clone, Copy, Debug)]
enum Mode {
    Agent,
    Classic,
}

/// 経路と同じやり方で記録器に検索を足す。
fn record(mode: Mode, searches: &[SearchRecord]) -> Vec<SearchRecord> {
    let recorder = RetrievalRecorder::shared();
    match mode {
        Mode::Agent => {
            // 並列の doc_search: 開始順に枠を取り、完了は逆順。
            let slots: Vec<_> = searches.iter().map(|_| recorder.begin()).collect();
            for (slot, s) in slots.into_iter().zip(searches).rev() {
                slot.finish(s.clone());
            }
        }
        Mode::Classic => {
            for s in searches {
                recorder.push(s.clone());
            }
        }
    }
    recorder.searches()
}

/// 回答 1 件（スレッド・発話・回答のメッセージ）を作る。
async fn answer(store: &ChatStore, c: &AuthContext) -> (uuid::Uuid, uuid::Uuid) {
    let thread = store
        .create_thread(c, "t", false, None, None)
        .await
        .unwrap();
    let res = store
        .post_message(
            c,
            thread.id,
            SECRET,
            &[],
            None,
            Some(false),
            false,
            &[],
            None,
        )
        .await
        .unwrap();
    (thread.id, res.assistant_message_id)
}

/// (suspected_miss, reasons, search_count, cited_count, cited_search_index, trace_id) と行全体の JSON。
type Row = (bool, Vec<String>, i32, i32, Vec<i32>, Option<String>);

async fn row(pool: &PgPool, tenant: &str, message: uuid::Uuid) -> Option<(Row, serde_json::Value)> {
    sqlx::query_as::<
        _,
        (
            bool,
            Vec<String>,
            i32,
            i32,
            Vec<i32>,
            Option<String>,
            serde_json::Value,
        ),
    >(
        "SELECT suspected_miss, reasons, search_count, cited_count, cited_search_index, trace_id, \
                to_jsonb(s) \
         FROM answer_retrieval_signal s WHERE tenant_id = $1 AND message_id = $2",
    )
    .bind(tenant)
    .bind(message)
    .fetch_optional(pool)
    .await
    .unwrap()
    .map(|(a, b, c, d, e, f, j)| ((a, b, c, d, e, f), j))
}

/// (理由, 検索, 本文, 古典でも起こるか)。
type Case = (&'static str, Vec<SearchRecord>, Vec<ContentBlock>, bool);

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn each_reason_is_recorded_for_agent_and_classic_searches() {
    let Some(pool) = setup().await else { return };
    let tenant = format!("t-{}", uuid::Uuid::new_v4());
    let store = ChatStore::connect(pool.clone(), Arc::new(AllowAll), None)
        .await
        .unwrap();
    let c = ctx(&tenant);
    let trace = "0123456789abcdef0123456789abcdef".to_string();

    // (理由, 検索, 本文)。古典は 1 回しか検索しないので re_searched は agent だけ。
    let cases: Vec<Case> = vec![
        (
            "zero_hits",
            vec![rec(0, None, &[])],
            vec![text("見つかりません")],
            true,
        ),
        (
            "unused_hits",
            vec![rec(2, Some(Relevance::High), &["a", "b"])],
            vec![cite(1, "a"), cite(2, "b"), text("一般論です")],
            true,
        ),
        (
            "re_searched",
            vec![
                rec(1, Some(Relevance::Medium), &["a"]),
                rec(1, Some(Relevance::High), &["b"]),
            ],
            vec![cite(1, "a"), cite(2, "b"), text("30 日です[2]")],
            false,
        ),
        (
            "low_relevance",
            vec![rec(1, Some(Relevance::Low), &["a"])],
            vec![cite(1, "a"), text("たぶん[1]")],
            true,
        ),
    ];
    for mode in [Mode::Agent, Mode::Classic] {
        for (reason, searches, content, classic_ok) in &cases {
            if matches!(mode, Mode::Classic) && !classic_ok {
                continue;
            }
            let (thread_id, message_id) = answer(&store, &c).await;
            let handle = chat::worker::record_answer_signal(
                &store,
                &c,
                thread_id,
                message_id,
                Some(trace.clone()),
                record(mode, searches),
                content,
            )
            .expect("検索した回答は判定される");
            handle.await.unwrap();
            let ((miss, reasons, count, _, _, tid), json) = row(&pool, &tenant, message_id)
                .await
                .unwrap_or_else(|| panic!("{mode:?}/{reason}: 行が残ること"));
            assert!(miss, "{mode:?}/{reason}");
            assert_eq!(reasons, vec![(*reason).to_string()], "{mode:?}");
            assert_eq!(count, i32::try_from(searches.len()).unwrap());
            assert_eq!(tid.as_deref(), Some(trace.as_str()));
            let dump = json.to_string();
            assert!(!dump.contains(SECRET), "本文が行に出ない: {dump}");
            assert!(!dump.contains("\"a\""), "チャンク ID も保存しない: {dump}");
        }
    }
    // re_searched は agent の 2 回検索（古典の push を 2 回でも同じ判定になる）。
    let (thread_id, message_id) = answer(&store, &c).await;
    chat::worker::record_answer_signal(
        &store,
        &c,
        thread_id,
        message_id,
        None,
        record(Mode::Classic, &cases[2].1),
        &cases[2].2,
    )
    .unwrap()
    .await
    .unwrap();
    let ((_, reasons, _, cited, idx, _), json) = row(&pool, &tenant, message_id).await.unwrap();
    assert_eq!(reasons, vec!["re_searched".to_string()]);
    assert_eq!((cited, idx), (1, vec![2]));
    assert_eq!(
        json["searches"],
        serde_json::json!([
            {"hits": 1, "top_relevance": "medium", "reason": null},
            {"hits": 1, "top_relevance": "high", "reason": null},
        ])
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn one_search_cited_is_recorded_as_not_suspected() {
    let Some(pool) = setup().await else { return };
    let tenant = format!("t-{}", uuid::Uuid::new_v4());
    let store = ChatStore::connect(pool.clone(), Arc::new(AllowAll), None)
        .await
        .unwrap();
    let c = ctx(&tenant);
    for mode in [Mode::Agent, Mode::Classic] {
        let (thread_id, message_id) = answer(&store, &c).await;
        chat::worker::record_answer_signal(
            &store,
            &c,
            thread_id,
            message_id,
            // 形式外の trace_id は保存しない（列の CHECK で書き込みを落とさない）。
            Some("not-a-trace".into()),
            record(mode, &[rec(2, Some(Relevance::Medium), &["a", "b"])]),
            &[cite(1, "a"), cite(2, "b"), text("規程では[1]")],
        )
        .unwrap()
        .await
        .unwrap();
        let ((miss, reasons, count, cited, idx, tid), _) =
            row(&pool, &tenant, message_id).await.expect("行が残る");
        assert!(!miss, "{mode:?}");
        assert!(reasons.is_empty());
        assert_eq!((count, cited, idx), (1, 1, vec![1]));
        assert_eq!(tid, None);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn answers_without_search_leave_no_row() {
    let Some(pool) = setup().await else { return };
    let tenant = format!("t-{}", uuid::Uuid::new_v4());
    let store = ChatStore::connect(pool.clone(), Arc::new(AllowAll), None)
        .await
        .unwrap();
    let c = ctx(&tenant);
    // 関数として: 検索が無ければ何もしない。
    let (thread_id, message_id) = answer(&store, &c).await;
    assert!(chat::worker::record_answer_signal(
        &store,
        &c,
        thread_id,
        message_id,
        None,
        Vec::new(),
        &[text("こんにちは")],
    )
    .is_none());

    // ワーカーを通して: 通常チャット（agent-core ループ）と古典の両方で、done まで進んでも行が無い。
    // 経路ごとに専用 DB にする（共有 DB だと、ほかのテストのワーカーがこの run を拾って確かめたい
    // 経路で生成されない。逆に、テストの終わりで止まるワーカーがほかのテストの run を握ったまま
    // 消え、そのテストをリースが切れるまで待たせる）。
    for classic_rag in [false, true] {
        let Some((pool, _db)) = isolated_setup("chat_signal").await else {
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
                system_prompt: "あなたはアシスタントです。".into(),
                model: Some("m".into()),
                lease_secs: 120,
                max_steps: 4,
                classic_rag,
                ..Default::default()
            },
        );
        let handles = worker.spawn(1);
        let thread = store
            .create_thread(&c, "t", false, None, None)
            .await
            .unwrap();
        let res = store
            .post_message(
                &c,
                thread.id,
                "hello",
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
        loop {
            let ev = tokio::time::timeout(Duration::from_secs(15), rx.next())
                .await
                .expect("イベント待ちがタイムアウト")
                .expect("done の前にストリームが閉じた");
            match ev.event {
                StreamEventKind::Done { .. } => break,
                StreamEventKind::Error { message } => panic!("生成失敗: {message}"),
                _ => {}
            }
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(
            row(&pool, &tenant, res.assistant_message_id)
                .await
                .is_none(),
            "検索しなかった回答は行が無い（classic_rag={classic_rag}）"
        );
        for h in handles {
            h.abort();
        }
    }
}

/// 書き込みは別タスク: DB の接続が空くのを待たずに返り、書き込みの失敗は回答に影響しない。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn write_is_spawned_and_its_failure_is_swallowed() {
    let Some(pool) = setup().await else { return };
    let db_url = shiki_testenv::var("STORAGE_TEST_DATABASE_URL").unwrap();
    let tenant = format!("t-{}", uuid::Uuid::new_v4());
    let c = ctx(&tenant);
    let store = ChatStore::connect(pool.clone(), Arc::new(AllowAll), None)
        .await
        .unwrap();
    let (thread_id, message_id) = answer(&store, &c).await;

    // 接続 1 本のプールで、その 1 本を握っておく（DB が詰まっている状態）。
    let tiny = PgPoolOptions::new()
        .max_connections(1)
        .connect(&db_url)
        .await
        .unwrap();
    let held = tiny.acquire().await.unwrap();
    let tiny_store = ChatStore::connect(tiny.clone(), Arc::new(AllowAll), None)
        .await
        .unwrap();
    let started = std::time::Instant::now();
    let handle = chat::worker::record_answer_signal(
        &tiny_store,
        &c,
        thread_id,
        message_id,
        None,
        vec![rec(0, None, &[])],
        &[text("見つかりません")],
    )
    .unwrap();
    assert!(
        started.elapsed() < Duration::from_millis(200),
        "書き込みを待たずに返る: {:?}",
        started.elapsed()
    );
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(!handle.is_finished(), "接続が空くまで別タスクで待っている");
    drop(held);
    handle.await.unwrap();
    assert!(row(&pool, &tenant, message_id).await.is_some());

    // 書き込みが失敗しても（存在しない回答 ID・閉じたプール）パニックしない。
    let missing = chat::worker::record_answer_signal(
        &store,
        &c,
        thread_id,
        uuid::Uuid::new_v4(),
        None,
        vec![rec(0, None, &[])],
        &[],
    )
    .unwrap();
    missing.await.expect("失敗は WARN で捨てる");
    tiny.close().await;
    let (thread2, message2) = answer(&store, &c).await;
    chat::worker::record_answer_signal(
        &tiny_store,
        &c,
        thread2,
        message2,
        None,
        vec![rec(0, None, &[])],
        &[],
    )
    .unwrap()
    .await
    .expect("接続できなくてもパニックしない");
    assert!(row(&pool, &tenant, message2).await.is_none());

    // 他テナントのスレッドを指す行は作らない。
    let other = ctx(&format!("t-{}", uuid::Uuid::new_v4()));
    let (_, message3) = answer(&store, &c).await;
    chat::worker::record_answer_signal(
        &store,
        &other,
        thread_id,
        message3,
        None,
        vec![rec(0, None, &[])],
        &[],
    )
    .unwrap()
    .await
    .unwrap();
    let n: i64 =
        sqlx::query_scalar("SELECT count(*) FROM answer_retrieval_signal WHERE message_id = $1")
            .bind(message3)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(n, 0);
}

/// 自分のスレッドに他テナントの回答 ID を付けても行を作らない（回答の所属も照合する）。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn other_tenants_message_id_is_not_recorded_under_own_thread() {
    let Some(pool) = setup().await else { return };
    let store = ChatStore::connect(pool.clone(), Arc::new(AllowAll), None)
        .await
        .unwrap();
    let mine = ctx(&format!("t-{}", uuid::Uuid::new_v4()));
    let theirs = ctx(&format!("t-{}", uuid::Uuid::new_v4()));
    let (my_thread, _) = answer(&store, &mine).await;
    let (_, their_message) = answer(&store, &theirs).await;
    // 同じテナントでも、別のスレッドの回答は付けない。
    let (_, my_other_message) = answer(&store, &mine).await;
    for message_id in [their_message, my_other_message] {
        chat::worker::record_answer_signal(
            &store,
            &mine,
            my_thread,
            message_id,
            None,
            vec![rec(0, None, &[])],
            &[],
        )
        .unwrap()
        .await
        .unwrap();
        let n: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM answer_retrieval_signal WHERE message_id = $1",
        )
        .bind(message_id)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(n, 0, "スレッドに属さない回答の行は作らない");
    }
}

/// 記録の唯一の文字列欄（0 件の理由）に検索語が紛れても保存しない。DB の制約も自由文を拒む。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn free_text_never_reaches_the_searches_column() {
    let Some(pool) = setup().await else { return };
    let tenant = format!("t-{}", uuid::Uuid::new_v4());
    let store = ChatStore::connect(pool.clone(), Arc::new(AllowAll), None)
        .await
        .unwrap();
    let c = ctx(&tenant);
    let (thread_id, message_id) = answer(&store, &c).await;
    let mut leaked = rec(0, None, &[]);
    leaked.reason = Some(format!("検索語: {SECRET}"));
    let mut known = rec(0, None, &[]);
    known.reason = Some("no_candidates".into());
    // 旧語彙（rag_search_log の理由）は保存しない。
    let mut stale = rec(0, None, &[]);
    stale.reason = Some("narrow_empty".into());
    chat::worker::record_answer_signal(
        &store,
        &c,
        thread_id,
        message_id,
        None,
        vec![leaked, known, stale],
        &[text("見つかりません")],
    )
    .unwrap()
    .await
    .unwrap();
    let (_, json) = row(&pool, &tenant, message_id).await.expect("行が残る");
    assert!(!json.to_string().contains(SECRET), "{json}");
    assert_eq!(
        json["searches"],
        serde_json::json!([
            {"hits": 0, "top_relevance": null, "reason": null},
            {"hits": 0, "top_relevance": null, "reason": "no_candidates"},
            {"hits": 0, "top_relevance": null, "reason": null},
        ])
    );

    // 書き込みの経路を通さずに入れても、制約が自由文・余計な鍵を拒む。
    let (thread2, message2) = answer(&store, &c).await;
    for searches in [
        serde_json::json!([{"hits": 0, "top_relevance": null, "reason": SECRET}]),
        serde_json::json!([{"hits": 0, "top_relevance": null, "reason": null, "query": SECRET}]),
        serde_json::json!([{"hits": SECRET, "top_relevance": null, "reason": null}]),
        serde_json::json!([{"hits": 1, "top_relevance": SECRET, "reason": null}]),
        // 語彙の値と自由文を配列に混ぜる（jsonpath の lax モードの配列展開で通さない）。
        serde_json::json!([{"hits": 0, "top_relevance": null, "reason": ["no_candidates", SECRET]}]),
        serde_json::json!([{"hits": 1, "top_relevance": ["low", SECRET], "reason": null}]),
        serde_json::json!([{"hits": [0, SECRET], "top_relevance": null, "reason": null}]),
        // 要素が配列（入れ子）でも通さない。
        serde_json::json!([[{"hits": 0, "top_relevance": null, "reason": SECRET}]]),
        serde_json::json!([{"hits": 0, "top_relevance": null, "reason": {"q": SECRET}}]),
        // 旧語彙（rag_search_log の理由・0132 で差し替え）は入らない。
        serde_json::json!([{"hits": 0, "top_relevance": null, "reason": "narrow_empty"}]),
    ] {
        let err = sqlx::query(
            "INSERT INTO answer_retrieval_signal \
               (message_id, thread_id, org, tenant_id, search_count, searches, cited_count, \
                suspected_miss, reasons) \
             VALUES ($1, $2, 'acme', $3, 1, $4, 0, true, ARRAY['zero_hits'])",
        )
        .bind(message2)
        .bind(thread2)
        .bind(&tenant)
        .bind(&searches)
        .execute(&pool)
        .await;
        assert!(err.is_err(), "制約が拒むこと: {searches}");
    }
    // 対照: 語彙どおりの値なら同じ INSERT が通る（上の失敗が別の理由でないこと）。
    sqlx::query(
        "INSERT INTO answer_retrieval_signal \
           (message_id, thread_id, org, tenant_id, search_count, searches, cited_count, \
            suspected_miss, reasons) \
         VALUES ($1, $2, 'acme', $3, 1, $4, 0, true, ARRAY['zero_hits'])",
    )
    .bind(message2)
    .bind(thread2)
    .bind(&tenant)
    .bind(serde_json::json!([{"hits": 0, "top_relevance": "low", "reason": "all_denied"}]))
    .execute(&pool)
    .await
    .expect("語彙どおりの値は入る");
}
