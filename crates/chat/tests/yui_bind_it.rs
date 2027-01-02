//! 図のボタンの実行先の解決（表示名）と、解決できなかったボタンに画面から実行先を結び付ける経路の結合テスト
//! （shiki-test#110）。`STORAGE_TEST_DATABASE_URL` が設定されている時のみ実行。

#![allow(
    clippy::pedantic,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::print_stderr
)]

mod yui_env;

use std::sync::Arc;

use serde_json::{json, Value};
use uuid::Uuid;
use workflow_engine::Catalog;
use yui_env::*;

/// 内部名と表示名を分けたワークフロー（AI が保存するものと同じ形・内部名は `flow-…`）。
fn named_ir(name: &str, display_name: &str) -> Value {
    let mut ir = expense_ir(name);
    ir["display_name"] = json!(display_name);
    ir
}

/// ボタンの実行先を表示名で書いた図も束縛され、「アプリとして保存」の材料にそのワークフローが入る
/// （shiki-test#110）。内部名が優先し、同じ表示名は自分のものを選び、見えないものは解決しない。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn workflow_buttons_resolve_by_display_name() {
    let Some(pool) = setup().await else { return };
    let e = env(pool).await;
    let tenant = format!("t-{}", Uuid::new_v4().simple());
    let alice = ctx(&tenant, "alice");
    let bob = ctx(&tenant, "bob");
    let dave = ctx(&tenant, "dave");
    let tag = &Uuid::new_v4().simple().to_string()[..8];
    let shown = format!("見積照会の受付（試し {tag}）");
    let (own, _) = e
        .workflows
        .create(
            &alice,
            &named_ir(&format!("flow-{tag}a"), &shown),
            &Catalog::default(),
            None,
        )
        .await
        .expect("ワークフローを保存");
    // 同じ表示名の他人のもの（新しい）よりも、自分のものを選ぶ。
    e.workflows
        .create(
            &bob,
            &named_ir(&format!("flow-{tag}b"), &shown),
            &Catalog::default(),
            None,
        )
        .await
        .expect("bob のワークフロー");
    let thread = e
        .store
        .create_thread(&alice, "t", false, None, None)
        .await
        .unwrap();

    // ① 同じ会話で作ったワークフローを表示名で書いたボタン: 束縛され、保存の材料に入る。
    let m = answer(&e.store, &alice, thread.id, &format!("yui:form {shown}")).await;
    let hash = block_hash(&m);
    assert_eq!(m.bound_actions, vec![format!("{hash}:a1")]);
    let draft = e
        .store
        .yui_app_for_saving(&alice, thread.id, m.id, &hash, None)
        .await
        .unwrap()
        .expect("図");
    assert_eq!(
        draft.workflows,
        vec![(shown.clone(), own, 1)],
        "別名はボタンに書いた表示名・実行先は自分のワークフロー"
    );
    // 押すと束縛したワークフローが起動する。
    let out = e
        .store
        .invoke_yui_action(
            &alice,
            &e.dispatcher,
            thread.id,
            m.id,
            req(
                &format!("{hash}:a1"),
                json!({ "amount": 10, "category": "交通費" }),
                Some("key-display-01"),
            ),
            None,
        )
        .await
        .expect("起動");
    assert!(out["run_id"].is_string(), "{out}");

    // ② 既存の（共有された）ワークフローを表示名で書いたボタンも束縛される（保存した表示名の前後の全角空白・タブは無視）。
    let shared = format!("共有の受付 {tag}");
    let (theirs, _) = e
        .workflows
        .create(
            &bob,
            &named_ir(
                &format!("flow-{tag}c"),
                &format!("\u{3000}\u{a0}{shared}\t\u{a0}"),
            ),
            &Catalog::default(),
            None,
        )
        .await
        .expect("bob のワークフロー");
    let m = answer(&e.store, &alice, thread.id, &format!("yui:form {shared}")).await;
    let hash = block_hash(&m);
    let draft = e
        .store
        .yui_app_for_saving(&alice, thread.id, m.id, &hash, None)
        .await
        .unwrap()
        .expect("図");
    assert_eq!(draft.workflows, vec![(shared.clone(), theirs, 1)]);

    // ②' 同じワークフローを内部名と表示名の両方で指す図: 束ねるのは 1 件で、本文のボタンは最初の名前にそろう
    // （ミニアプリは 1 つのワークフローを 1 つの別名で束ねる）。
    let internal = format!("flow-{tag}a");
    let m = answer(
        &e.store,
        &alice,
        thread.id,
        &format!("yui:form2 {internal} | {shown}"),
    )
    .await;
    let hash = block_hash(&m);
    assert_eq!(m.bound_actions.len(), 2);
    let draft = e
        .store
        .yui_app_for_saving(&alice, thread.id, m.id, &hash, None)
        .await
        .unwrap()
        .expect("図");
    assert_eq!(draft.workflows, vec![(internal.clone(), own, 1)]);
    let both = draft
        .source
        .matches(&format!("-> workflow {internal}\n"))
        .count();
    assert!(
        both == 2 && !draft.source.contains(&shown),
        "{}",
        draft.source
    );

    // ③ 内部名が表示名より優先する。
    let clash = format!("flow-{tag}a");
    let (_, _) = e
        .workflows
        .create(
            &alice,
            &named_ir(&format!("flow-{tag}d"), &clash),
            &Catalog::default(),
            None,
        )
        .await
        .expect("表示名が他の内部名と同じワークフロー");
    let resolver = gui::WorkflowResolver::new(Arc::new(artifact::ArtifactStore::new(
        e.pool.clone(),
        Arc::new(Policy),
    )));
    let pin = resolver
        .resolve_workflow_name(&alice, &clash, None)
        .await
        .expect("内部名で解決");
    assert_eq!(pin.artifact_id, Some(own));
    // 前後の空白は無視する。
    let pin = resolver
        .resolve_workflow_name(&alice, &format!("  {shown} "), None)
        .await
        .expect("表示名で解決");
    assert_eq!(pin.artifact_id, Some(own));

    // ④ 見えないワークフローは表示名でも解決しない（存在を明かさない）。
    assert!(resolver
        .resolve_workflow_name(&dave, &shared, None)
        .await
        .is_none());
    // 一部だけの一致・存在しない表示名は解決しない。
    assert!(resolver
        .resolve_workflow_name(&alice, "見積照会の受付", None)
        .await
        .is_none());
    let m = answer(&e.store, &alice, thread.id, "yui:form 無い受付").await;
    assert!(m.bound_actions.is_empty());
    let hash = block_hash(&m);
    let draft = e
        .store
        .yui_app_for_saving(&alice, thread.id, m.id, &hash, None)
        .await
        .unwrap()
        .expect("図");
    assert!(draft.workflows.is_empty());
}

/// 回答の確定時に実行先を解決できなかったボタンに、会話の編集者が画面から実行先のワークフローを結び付けられる。
/// 結び付けた後は押せて、「アプリとして保存」の材料にも入る（shiki-test#110）。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn editors_bind_unresolved_buttons_to_a_chosen_workflow() {
    let Some(pool) = setup().await else { return };
    let e = env(pool).await;
    let tenant = format!("t-{}", Uuid::new_v4().simple());
    let alice = ctx(&tenant, "alice");
    let bob = ctx(&tenant, "bob");
    let tag = &Uuid::new_v4().simple().to_string()[..8];
    let (wf, _) = e
        .workflows
        .create(
            &alice,
            &expense_ir(&format!("flow-{tag}")),
            &Catalog::default(),
            None,
        )
        .await
        .expect("ワークフロー");
    let resolver = gui::WorkflowResolver::new(Arc::new(artifact::ArtifactStore::new(
        e.pool.clone(),
        Arc::new(Policy),
    )));
    let thread = e
        .store
        .create_thread(&alice, "t", false, None, None)
        .await
        .unwrap();
    let missing = format!("無い受付 {tag}");
    let m = answer(&e.store, &alice, thread.id, &format!("yui:app {missing}")).await;
    assert!(m.bound_actions.is_empty());
    let hash = block_hash(&m);
    let (submit, consult) = (format!("{hash}:a1"), format!("{hash}:a2"));
    let bind = |c: authz::AuthContext, key: String, id: Uuid| {
        let (e, resolver) = (&e, &resolver);
        async move {
            e.store
                .bind_yui_workflow(&c, resolver, thread.id, m.id, &key, id, None)
                .await
        }
    };

    // 閲覧者は結び付けられない・読めない（無い）ワークフローは存在を区別せず NotFound・会話に送るボタンは断る・
    // 本文に無いボタンは NotFound。
    let err = bind(bob.clone(), submit.clone(), wf).await.unwrap_err();
    assert!(matches!(err, chat::ChatError::Forbidden), "{err:?}");
    let err = bind(alice.clone(), submit.clone(), Uuid::new_v4())
        .await
        .unwrap_err();
    assert!(matches!(err, chat::ChatError::NotFound), "{err:?}");
    let err = bind(alice.clone(), consult.clone(), wf).await.unwrap_err();
    assert!(matches!(err, chat::ChatError::Invalid(_)), "{err:?}");
    let err = bind(alice.clone(), format!("{hash}:a9"), wf)
        .await
        .unwrap_err();
    assert!(matches!(err, chat::ChatError::NotFound), "{err:?}");

    // 編集者が結び付けると押せるようになる。2 度目（上書き）は断る。
    bind(alice.clone(), submit.clone(), wf)
        .await
        .expect("結び付ける");
    let err = bind(alice.clone(), submit.clone(), wf).await.unwrap_err();
    assert!(matches!(err, chat::ChatError::Invalid(_)), "{err:?}");
    let m = message(&e.store, &alice, thread.id, m.id).await;
    assert_eq!(m.bound_actions, vec![submit.clone()]);
    let out = e
        .store
        .invoke_yui_action(
            &alice,
            &e.dispatcher,
            thread.id,
            m.id,
            req(
                &submit,
                json!({ "amount": 10, "category": "交通費" }),
                Some("key-bind-0001"),
            ),
            None,
        )
        .await
        .expect("起動");
    assert!(out["run_id"].is_string(), "{out}");

    // 「アプリとして保存」の材料には、ボタンに書いた名前を別名にして選んだワークフローが入る。
    let draft = e
        .store
        .yui_app_for_saving(&alice, thread.id, m.id, &hash, None)
        .await
        .unwrap()
        .expect("図");
    assert_eq!(draft.workflows, vec![(missing, wf, 1)]);
}

/// 同じ図で同じ実行先の名前を書いたボタンは、まとめて同じワークフローに結び付く。別々のワークフローに結び付いた
/// 同名のボタンがあれば、結び付けも「アプリとして保存」も黙ってどちらかに寄せずに断る（shiki-test#110）。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn same_named_buttons_share_one_target() {
    let Some(pool) = setup().await else { return };
    let e = env(pool.clone()).await;
    let tenant = format!("t-{}", Uuid::new_v4().simple());
    let alice = ctx(&tenant, "alice");
    let tag = &Uuid::new_v4().simple().to_string()[..8];
    let mut ids = Vec::new();
    for n in ["a", "b"] {
        let (id, _) = e
            .workflows
            .create(
                &alice,
                &expense_ir(&format!("flow-{tag}{n}")),
                &Catalog::default(),
                None,
            )
            .await
            .expect("ワークフロー");
        ids.push(id);
    }
    let resolver = gui::WorkflowResolver::new(Arc::new(artifact::ArtifactStore::new(
        e.pool.clone(),
        Arc::new(Policy),
    )));
    let thread = e
        .store
        .create_thread(&alice, "t", false, None, None)
        .await
        .unwrap();
    let name = format!("同じ名前 {tag}");
    let form2 = format!("yui:form2 {name} | {name}");

    // ① 1 つ選ぶと、同じ名前のもう 1 つも同じワークフローに結び付く。
    let m = answer(&e.store, &alice, thread.id, &form2).await;
    let hash = block_hash(&m);
    e.store
        .bind_yui_workflow(
            &alice,
            &resolver,
            thread.id,
            m.id,
            &format!("{hash}:a1"),
            ids[0],
            None,
        )
        .await
        .expect("結び付ける");
    let audits: Vec<(String, serde_json::Value)> = sqlx::query_as(
        "SELECT actor, metadata - 'version' FROM audit_log \
         WHERE tenant_id = $1 AND org = $2 AND object_id = $3 \
           AND action = 'thread.ui_action' AND decision = 'allow'",
    )
    .bind(alice.tenant_id())
    .bind(alice.org())
    .bind(thread.id.to_string())
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(
        audits,
        vec![(
            alice.principal().id.clone(),
            serde_json::json!({
                "message_id": m.id,
                "action_ids": [format!("{hash}:a1"), format!("{hash}:a2")],
                "workflow_id": ids[0],
            })
        )],
        "実行先を決めたことが監査に 1 行残る"
    );
    let m = message(&e.store, &alice, thread.id, m.id).await;
    assert_eq!(m.bound_actions.len(), 2, "{:?}", m.bound_actions);
    let draft = e
        .store
        .yui_app_for_saving(&alice, thread.id, m.id, &hash, None)
        .await
        .unwrap()
        .expect("図");
    assert_eq!(draft.workflows, vec![(name.clone(), ids[0], 1)]);

    // ② 同名のボタンが別のワークフローに結び付いていたら、結び付けを断り、保存も断る。
    let m = answer(&e.store, &alice, thread.id, &form2).await;
    let hash = block_hash(&m);
    let put = |action: String, wf: Uuid| {
        let (pool, tenant) = (e.pool.clone(), tenant.clone());
        async move {
            sqlx::query(
                "INSERT INTO ui_action_binding \
                     (tenant_id, thread_id, message_id, action_id, workflow_id, workflow_version, workflow_name) \
                 VALUES ($1, $2, $3, $4, $5, 1, 'x')",
            )
            .bind(&tenant)
            .bind(thread.id)
            .bind(m.id)
            .bind(action)
            .bind(wf)
            .execute(&pool)
            .await
            .unwrap();
        }
    };
    put(format!("{hash}:a2"), ids[1]).await;
    let err = e
        .store
        .bind_yui_workflow(
            &alice,
            &resolver,
            thread.id,
            m.id,
            &format!("{hash}:a1"),
            ids[0],
            None,
        )
        .await
        .unwrap_err();
    assert!(matches!(err, chat::ChatError::Invalid(_)), "{err:?}");
    put(format!("{hash}:a1"), ids[0]).await;
    let err = e
        .store
        .yui_app_for_saving(&alice, thread.id, m.id, &hash, None)
        .await
        .unwrap_err();
    assert!(
        matches!(err, chat::ChatError::Invalid(ref msg) if msg.contains(&name)),
        "{err:?}"
    );
}

/// 同じ図の同名のボタンに、2 人が同時に別々のワークフローを選んでも、同名のボタンが別々の実行先に分かれない
/// （片方だけが通り、もう片方は断られる。メッセージの行で結び付けを直列にする・shiki-test#110）。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_binds_do_not_split_same_named_buttons() {
    let Some(pool) = setup().await else { return };
    let e = env(pool).await;
    let tenant = format!("t-{}", Uuid::new_v4().simple());
    let alice = ctx(&tenant, "alice");
    let carol = ctx(&tenant, "carol");
    let tag = &Uuid::new_v4().simple().to_string()[..8];
    let mut ids = Vec::new();
    for n in ["a", "b"] {
        let (id, _) = e
            .workflows
            .create(
                &alice,
                &expense_ir(&format!("flow-{tag}{n}")),
                &Catalog::default(),
                None,
            )
            .await
            .expect("ワークフロー");
        ids.push(id);
    }
    let resolver = gui::WorkflowResolver::new(Arc::new(artifact::ArtifactStore::new(
        e.pool.clone(),
        Arc::new(Policy),
    )));
    let thread = e
        .store
        .create_thread(&alice, "t", false, None, None)
        .await
        .unwrap();
    let name = format!("同時 {tag}");
    for _ in 0..5 {
        let m = answer(
            &e.store,
            &alice,
            thread.id,
            &format!("yui:form2 {name} | {name}"),
        )
        .await;
        let hash = block_hash(&m);
        let (a1, a2) = (format!("{hash}:a1"), format!("{hash}:a2"));
        let (r1, r2) = tokio::join!(
            e.store
                .bind_yui_workflow(&alice, &resolver, thread.id, m.id, &a1, ids[0], None),
            e.store
                .bind_yui_workflow(&carol, &resolver, thread.id, m.id, &a2, ids[1], None),
        );
        assert!(r1.is_ok() != r2.is_ok(), "片方だけが通る: {r1:?} {r2:?}");
        let bound: Vec<Uuid> = sqlx::query_scalar(
            "SELECT workflow_id FROM ui_action_binding WHERE tenant_id = $1 AND message_id = $2",
        )
        .bind(&tenant)
        .bind(m.id)
        .fetch_all(&e.pool)
        .await
        .unwrap();
        let winner = if r1.is_ok() { ids[0] } else { ids[1] };
        assert_eq!(bound, vec![winner, winner], "同名のボタンは同じ実行先");
    }
}
