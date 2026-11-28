//! 回答ごとの文脈の控え（`answer_context_snapshot`・#52 の 1/3）の結合テスト。
//!
//! - ワーカーが回答を確定すると、その回答に 1 行だけ控えが残る（引用が無ければ 0 件の行）。
//! - 読み出しは tenant_id ＋ org ＋スレッドの持ち主本人に絞られる（他テナント・同テナントの
//!   他人は、OpenFGA が通しても読めない）。
//! - 控えに本文（snippet）は入らない。

use super::*;

/// 控えの 1 件を比べやすい形にしたもの（chunk, file, version, position, round, folded）。
type EntryView<'a> = (&'a str, &'a str, Option<i64>, u32, u32, bool);

/// 同テナントの別の利用者（共有された閲覧者・管理者の代わり）。
fn other_user(tenant: &str) -> AuthContext {
    AuthContext::new(
        Principal {
            kind: authz::PrincipalKind::User,
            id: "mallory".into(),
            email: None,
            groups: vec![],
            roles: vec![],
            tenant_id: Some(tenant.into()),
        },
        "acme".into(),
        authz::TenantId::parse(tenant).unwrap(),
    )
}

#[allow(clippy::too_many_lines)] // 生成から読み出しの絞り込みまでを一つのシナリオとして検証する。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn finished_answer_leaves_one_snapshot_readable_only_by_its_owner() {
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

    // 控えは確定の直後に書く（done の後）。少し待って引く。
    let mut snapshot = None;
    for _ in 0..100 {
        snapshot = store
            .context_snapshot(&c, thread.id, res.assistant_message_id, None)
            .await
            .unwrap();
        if snapshot.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let snapshot = snapshot.expect("確定した回答に控えが残ること");
    assert_eq!(snapshot.run_id, res.run_id);
    assert_eq!(snapshot.message_id, res.assistant_message_id);
    assert!(snapshot.entries.is_empty(), "検索していない回答は 0 件");
    assert_eq!(snapshot.truncated_count, 0);
    let rows: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM answer_context_snapshot WHERE tenant_id = $1 AND message_id = $2",
    )
    .bind(&tenant)
    .bind(res.assistant_message_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(rows, 1, "回答 1 件に 1 行");

    // 中身のある控え（2 回の検索・1 回目は畳まれた）に置き換えて、読み出しの形と絞り込みを見る。
    let entries = serde_json::json!([
        {"chunk_id": "c1", "file_id": "f1", "version": 3, "position": 1, "search_round": 1, "folded": true},
        {"chunk_id": "c2", "file_id": "f2", "version": null, "position": 2, "search_round": 2, "folded": false}
    ]);
    sqlx::query(
        "UPDATE answer_context_snapshot SET entries = $3, truncated_count = 1 \
         WHERE tenant_id = $1 AND message_id = $2",
    )
    .bind(&tenant)
    .bind(res.assistant_message_id)
    .bind(&entries)
    .execute(&pool)
    .await
    .unwrap();
    let own = store
        .context_snapshot(&c, thread.id, res.assistant_message_id, None)
        .await
        .unwrap()
        .expect("本人は読める");
    assert_eq!(own.truncated_count, 1);
    let got: Vec<EntryView<'_>> = own
        .entries
        .iter()
        .map(|e| {
            (
                e.chunk_id.as_str(),
                e.file_id.as_str(),
                e.version,
                e.position,
                e.search_round,
                e.folded,
            )
        })
        .collect();
    assert_eq!(
        got,
        vec![
            ("c1", "f1", Some(3), 1, 1, true),
            ("c2", "f2", None, 2, 2, false)
        ]
    );
    // 保存した JSON に本文の鍵は無い（ワーカーが書いた形で確かめる）。
    let stored: serde_json::Value = sqlx::query_scalar(
        "SELECT to_jsonb(s) FROM answer_context_snapshot s WHERE tenant_id = $1 AND message_id = $2",
    )
    .bind(&tenant)
    .bind(res.assistant_message_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(!stored.to_string().contains("snippet"), "{stored}");

    // 他テナント: 同じスレッド・回答の ID を渡しても読めない。
    let other_tenant = ctx(&format!("t-{}", uuid::Uuid::new_v4()));
    let cross = store
        .context_snapshot(&other_tenant, thread.id, res.assistant_message_id, None)
        .await;
    assert!(
        !matches!(cross, Ok(Some(_))),
        "他テナントから読めてはいけない: {cross:?}"
    );
    // 同テナントの他人: OpenFGA（モック）が通しても、持ち主本人でなければ読めない。
    let stranger = store
        .context_snapshot(
            &other_user(&tenant),
            thread.id,
            res.assistant_message_id,
            None,
        )
        .await
        .unwrap();
    assert!(stranger.is_none(), "持ち主以外は読めない");
}
