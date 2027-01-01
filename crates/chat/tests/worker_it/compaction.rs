//! 会話の手動の圧縮（`thread_compaction`・`chat::compact`）の結合テスト。
//!
//! - 圧縮すると要約が 1 行残り、要約の生成が会計に積まれる。
//! - 次のターンでは要約が履歴に入り、system に「要約の扱い」が足される（stub の `echosystem:`）。
//! - 生成中（待機中の run がある）・まだ回答が無い・編集権限が無い会話は圧縮できない。

use super::*;

/// 何も許さない認可（編集権限の無い利用者の代わり）。
struct DenyAll;

#[async_trait]
impl AuthzClient for DenyAll {
    async fn check(
        &self,
        _s: &Subject,
        _r: Relation,
        _o: &FgaObject,
        _c: Consistency,
    ) -> Result<bool, AuthzError> {
        Ok(false)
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

/// 発話を送り、回答の本文を返す（done まで待つ）。
pub(super) async fn send(
    store: &ChatStore,
    c: &AuthContext,
    thread: uuid::Uuid,
    text: &str,
) -> String {
    let res = store
        .post_message(c, thread, text, &[], None, Some(false), false, &[], None)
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
            StreamEventKind::Done { .. } => break,
            StreamEventKind::Error { message } => panic!("生成失敗: {message}"),
            _ => {}
        }
    }
    body
}

pub(super) fn worker_config() -> WorkerConfig {
    WorkerConfig {
        system_prompt: "あなたはアシスタントです。".into(),
        model: Some("m".into()),
        lease_secs: 120,
        max_steps: 4,
        ..Default::default()
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn compaction_is_saved_and_used_by_the_next_turn() {
    let Some((pool, _db)) = isolated_setup("chat_compact").await else {
        return;
    };
    let tenant = format!("t-{}", uuid::Uuid::new_v4());
    let store = ChatStore::connect(pool.clone(), Arc::new(AllowAll), None)
        .await
        .unwrap();
    let gateway = stub_gateway(pool.clone());
    let worker = ChatWorker::new(
        pool.clone(),
        store.clone(),
        test_deps(gateway.clone()),
        worker_config(),
    );
    worker.spawn(1);
    let c = ctx(&tenant);
    let thread = store
        .create_thread(&c, "t", false, None, None)
        .await
        .unwrap();
    // 長い回答（stub の `long:`）を先に置き、要約の方が短くなるようにする（会話が短すぎると要約が
    // 元より長くなり、保存しない）。`stub:short-summary` は stub に短い要約を返させる合図。
    send(&store, &c, thread.id, "long:10").await;
    send(
        &store,
        &c,
        thread.id,
        "売上を集計して ALPHA-123 stub:short-summary",
    )
    .await;

    let out =
        chat::compact::compact_thread(&store, &gateway, &c, thread.id, Some("m".into()), None)
            .await
            .expect("圧縮できる");
    assert!(out.before_tokens > 0, "{out:?}");
    assert!(out.after_tokens > 0, "{out:?}");

    let (summary, through): (String, uuid::Uuid) = sqlx::query_as(
        "SELECT summary, through_message_id FROM thread_compaction \
         WHERE tenant_id = $1 AND thread_id = $2",
    )
    .bind(&tenant)
    .bind(thread.id)
    .fetch_one(&pool)
    .await
    .expect("要約が 1 行残る");
    assert!(summary.starts_with("［これまでの作業の要約"), "{summary}");
    // 利用者の発言は要約に任せず原文で写る。
    assert!(summary.contains("ALPHA-123"), "{summary}");
    let msgs = store.get_messages(&c, thread.id, None).await.unwrap();
    assert_eq!(
        Some(through),
        msgs.last().map(|m| m.id),
        "表示中の枝の最後まで"
    );
    // 画面のメッセージは消さない。
    assert_eq!(msgs.len(), 4);

    // 要約の生成も会計に積まれる（本文の生成・タイトルと別の行）。
    let compact_usage: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM llm_usage WHERE tenant_id = $1 AND idempotency_key LIKE 'compact:%'",
    )
    .bind(&tenant)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(compact_usage, 1);

    // 次のターン: 要約が履歴に入り、system に要約の扱いが足される。
    let body = send(&store, &c, thread.id, "echosystem: 続き").await;
    assert!(body.contains("## 要約の扱い"), "{body}");

    // 再圧縮: 前の要約を引き継ぎ、新しい行が足される（原文の写しも残る）。
    chat::compact::compact_thread(&store, &gateway, &c, thread.id, Some("m".into()), None)
        .await
        .expect("再圧縮できる");
    let latest: String = sqlx::query_scalar(
        "SELECT summary FROM thread_compaction WHERE tenant_id = $1 AND thread_id = $2 \
         ORDER BY created_at DESC LIMIT 1",
    )
    .bind(&tenant)
    .bind(thread.id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(latest.contains("ALPHA-123"), "{latest}");
    assert!(latest.contains("echosystem: 続き"), "{latest}");
    // 前の要約ブロックは外して置き換える（新しい要約が先頭に来る）。stub は依頼文をそのまま返す
    // ので、前回の要約の本文は依頼の中の引用として残る。
    assert!(latest.starts_with("［これまでの作業の要約"), "{latest}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn compaction_is_refused_while_generating_or_without_answers() {
    // ワーカーを起動しない DB（送った run は待機中のまま残る）。
    let Some((pool, _db)) = isolated_setup("chat_compact_busy").await else {
        return;
    };
    let tenant = format!("t-{}", uuid::Uuid::new_v4());
    let store = ChatStore::connect(pool.clone(), Arc::new(AllowAll), None)
        .await
        .unwrap();
    let gateway = stub_gateway(pool.clone());
    let c = ctx(&tenant);

    let empty = store
        .create_thread(&c, "t", false, None, None)
        .await
        .unwrap();
    let err = chat::compact::compact_thread(&store, &gateway, &c, empty.id, None, None)
        .await
        .expect_err("空の会話は圧縮できない");
    assert!(matches!(err, chat::ChatError::Invalid(_)), "{err:?}");

    let thread = store
        .create_thread(&c, "t", false, None, None)
        .await
        .unwrap();
    store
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
    let err = chat::compact::compact_thread(&store, &gateway, &c, thread.id, None, None)
        .await
        .expect_err("生成中は圧縮できない");
    match err {
        chat::ChatError::Invalid(msg) => assert!(msg.contains("生成中"), "{msg}"),
        other => panic!("{other:?}"),
    }
    // 要約を待つ間に生成が始まった場合も保存しない（保存と同じ文で生成中を確かめる）。
    let msgs = store.get_messages(&c, thread.id, None).await.unwrap();
    let err = store
        .save_compaction(
            &c,
            thread.id,
            chat::store::NewCompaction {
                through_message_id: msgs[0].id,
                summary: "［これまでの作業の要約（文脈を空けるため自動で圧縮）］\n要約",
                model: "m",
                includes_results: Some(false),
            },
            None,
        )
        .await
        .expect_err("生成中は保存しない");
    match err {
        chat::ChatError::Invalid(msg) => assert!(msg.contains("生成が始まった"), "{msg}"),
        other => panic!("{other:?}"),
    }
    let rows: i64 =
        sqlx::query_scalar("SELECT count(*) FROM thread_compaction WHERE tenant_id = $1")
            .bind(&tenant)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(rows, 0);

    // 同じ会話で同時に 2 つ圧縮しない（印が付いている間は断り、外せば始められる）。
    store
        .begin_compaction(&c, empty.id)
        .await
        .expect("印を付けられる");
    let err = store
        .begin_compaction(&c, empty.id)
        .await
        .expect_err("2 つ目は断る");
    match err {
        chat::ChatError::Invalid(msg) => assert!(msg.contains("いま圧縮しています"), "{msg}"),
        other => panic!("{other:?}"),
    }
    store.end_compaction(&c, empty.id).await.unwrap();
    store
        .begin_compaction(&c, empty.id)
        .await
        .expect("外した後は始められる");
    store.end_compaction(&c, empty.id).await.unwrap();

    // 編集権限が無ければ拒否（LLM を呼ぶ前に止まる・会計に積まれない）。
    let denied = ChatStore::connect(pool.clone(), Arc::new(DenyAll), None)
        .await
        .unwrap();
    let err = chat::compact::compact_thread(&denied, &gateway, &c, thread.id, None, None)
        .await
        .expect_err("権限が無ければ圧縮できない");
    assert!(matches!(err, chat::ChatError::Forbidden), "{err:?}");
    let usage: i64 = sqlx::query_scalar("SELECT count(*) FROM llm_usage WHERE tenant_id = $1")
        .bind(&tenant)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(usage, 0);
}
