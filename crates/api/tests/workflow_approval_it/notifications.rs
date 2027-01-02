//! `GET /me/notifications` の結合テスト（実 Postgres ＋実 OpenFGA）。
//!
//! 差分の取り方（取りこぼしと重複）、認可で落ちるものの扱い、`cursor` の扱い、障害時の応答を確かめる。応答に内容が
//! 混ざらないことは、題名などに入れた目印（[`SECRET`]）が応答に無いことで、すべての取得について見る。

use std::collections::HashMap;

use super::*;
use chat::model::RunStatus;

/// 応答に出てはいけない中身。
const SECRET: &str = "ヒミツ";

struct Poll {
    body: Value,
}

impl Poll {
    fn cursor(&self) -> String {
        self.body["cursor"].as_str().unwrap().to_string()
    }
    fn events(&self) -> &Vec<Value> {
        self.body["events"].as_array().unwrap()
    }
    fn kinds(&self) -> Vec<&str> {
        let mut k: Vec<&str> = self
            .events()
            .iter()
            .map(|e| e["kind"].as_str().unwrap())
            .collect();
        k.sort_unstable();
        k
    }
    fn count(&self, kind: &str) -> Value {
        self.body["counts"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["kind"] == kind)
            .unwrap_or_else(|| panic!("{kind}: {}", self.body))["count"]
            .clone()
    }
    fn runs(&self) -> Vec<Uuid> {
        self.events()
            .iter()
            .filter_map(|e| e["target"]["run_id"].as_str())
            .map(|s| s.parse().unwrap())
            .collect()
    }
}

impl Env {
    async fn poll(&self, who: &AuthContext, cursor: Option<&str>) -> Poll {
        let path = cursor.map_or_else(
            || "/me/notifications".to_string(),
            |c| format!("/me/notifications?cursor={c}"),
        );
        let (st, body) = self.get(who, &path).await;
        assert_eq!(st, StatusCode::OK, "{body}");
        assert!(!body.to_string().contains(SECRET), "中身が出ている: {body}");
        Poll { body }
    }

    async fn thread(&self, who: &AuthContext) -> Uuid {
        let id: Uuid = sqlx::query_scalar(
            "INSERT INTO thread (org, tenant_id, owner, title) VALUES ('acme', $1, $2, $3) RETURNING id",
        )
        .bind(&self.tenant)
        .bind(&who.principal().id)
        .bind(SECRET)
        .fetch_one(&self.pool)
        .await
        .unwrap();
        self.fga
            .write_tuple(
                &who.subject(),
                Relation::Owner,
                &who.ns().thread(&id.to_string()),
            )
            .await
            .unwrap();
        id
    }

    /// 生成中の回答（`who` が頼んだもの）。
    async fn running(&self, who: &AuthContext, thread: Uuid) -> Uuid {
        sqlx::query_scalar(
            "WITH m AS (INSERT INTO message (thread_id, org, tenant_id, role, content) \
                        VALUES ($1, 'acme', $2, 'assistant', '[]') RETURNING id) \
             INSERT INTO generation_run (message_id, thread_id, org, tenant_id, actor, status, lease_until) \
             SELECT id, $1, 'acme', $2, $3, 'running', now() + interval '1 hour' FROM m RETURNING run_id",
        )
        .bind(thread)
        .bind(&self.tenant)
        .bind(&who.principal().id)
        .fetch_one(&self.pool)
        .await
        .unwrap()
    }

    /// 本番と同じ経路で確定する。
    async fn finish(&self, run: Uuid, status: RunStatus) {
        let content = [chat::ContentBlock::Text {
            text: SECRET.into(),
        }];
        assert!(self
            .chat
            .finalize_run(run, 0, status, &content, Some(SECRET), None)
            .await
            .unwrap());
    }

    async fn exec(&self, sql: &str, id: Uuid) {
        let n = sqlx::query(sql)
            .bind(id)
            .execute(&self.pool)
            .await
            .unwrap()
            .rows_affected();
        assert!(n > 0, "{sql}");
    }

    async fn fence(&self, run: Uuid) -> i64 {
        sqlx::query_scalar("SELECT fencing_token FROM generation_run WHERE run_id = $1")
            .bind(run)
            .fetch_one(&self.pool)
            .await
            .unwrap()
    }

    /// 別のワーカーが run を取り直す（`claim_run`。前のワーカーのリースは切れている）。
    async fn retake(&self, run: Uuid) {
        self.exec(
            "UPDATE generation_run SET lease_until = now() - interval '1 second' WHERE run_id = $1",
            run,
        )
        .await;
        let claimed = self.chat.claim_run(run, "w-next", 3600).await.unwrap();
        assert!(claimed.is_some());
    }

    /// 承認を求めて待つ（本番と同じく sink と approver が続けて記録し、状態を変える）。
    async fn wait_for(&self, run: Uuid, call: &str, tool: &str) {
        let fence = self.fence(run).await;
        let chat = &self.chat;
        assert!(chat
            .set_pending_approval(run, fence, call, tool)
            .await
            .unwrap());
        assert!(chat
            .set_pending_approval(run, fence, call, tool)
            .await
            .unwrap());
        assert!(self
            .chat
            .set_run_status_fenced(run, fence, RunStatus::WaitingApproval)
            .await
            .unwrap());
    }

    async fn wait_for_approval(&self, run: Uuid, call: &str) {
        self.wait_for(run, call, SECRET).await;
    }

    /// 決着の後の片付け（ワーカーが走行へ戻る）。
    async fn resume(&self, run: Uuid) {
        let fence = self.fence(run).await;
        assert!(self.chat.clear_pending_approval(run, fence).await.unwrap());
        assert!(self
            .chat
            .set_run_status_fenced(run, fence, RunStatus::Running)
            .await
            .unwrap());
    }

    /// 実行を失敗で終わらせる（行の更新と `run.failed` の追記を 1 つの Tx で・本番の失敗の経路と同じ書き方）。
    async fn fail_run(&self, run: Uuid) {
        self.exec(
            "WITH r AS (UPDATE workflow_run SET status = 'failed', finished_at = now() \
                        WHERE run_id = $1 RETURNING tenant_id, run_id) \
             INSERT INTO run_event (tenant_id, run_id, seq, kind) \
             SELECT r.tenant_id, r.run_id, \
                    (SELECT coalesce(max(seq), 0) + 1 FROM run_event e WHERE e.run_id = $1), \
                    'run.failed' FROM r",
            run,
        )
        .await;
    }

    fn set_fga_down(&self, down: bool) {
        self.fga_calls
            .down
            .store(down, std::sync::atomic::Ordering::SeqCst);
    }

    /// 承認待ちの run を写して、失敗で終わった実行を作る。
    async fn failed_run(&self, from: Uuid) -> Uuid {
        let run = sqlx::query_scalar(
            "INSERT INTO workflow_run \
             SELECT (jsonb_populate_record(NULL::workflow_run, to_jsonb(r) || jsonb_build_object( \
                     'run_id', gen_random_uuid(), 'status', 'running', \
                     'fail_reason', $3::text, 'trigger_id', NULL))).* \
             FROM workflow_run r WHERE r.tenant_id = $1 AND r.run_id = $2 RETURNING run_id",
        )
        .bind(&self.tenant)
        .bind(from)
        .bind(SECRET)
        .fetch_one(&self.pool)
        .await
        .unwrap();
        self.fail_run(run).await;
        run
    }

    async fn share_workflow(&self, wf: Uuid, who: &AuthContext) {
        self.fga
            .write_tuple(
                &who.subject(),
                Relation::Viewer,
                &who.ns().artifact(&wf.to_string()),
            )
            .await
            .unwrap();
    }

    /// `who` が作ったワークフローにする（作成者の列と owner のタプル）。
    async fn own_workflow(&self, wf: Uuid, who: &AuthContext) {
        sqlx::query("UPDATE artifact SET owner = $2 WHERE id = $1")
            .bind(wf)
            .bind(&who.principal().id)
            .execute(&self.pool)
            .await
            .unwrap();
        self.fga
            .write_tuple(
                &who.subject(),
                Relation::Owner,
                &who.ns().artifact(&wf.to_string()),
            )
            .await
            .unwrap();
    }

    /// `from` を写して、`who` が画面から起動して失敗した実行を作る。
    async fn failed_run_by(&self, from: Uuid, who: &AuthContext) -> Uuid {
        let run = sqlx::query_scalar(
            "INSERT INTO workflow_run \
             SELECT (jsonb_populate_record(NULL::workflow_run, to_jsonb(r) || jsonb_build_object( \
                     'run_id', gen_random_uuid(), 'status', 'running', 'trigger_id', NULL, \
                     'trigger_kind', 'interactive', 'delegator', NULL, \
                     'principal', $3::text, 'principal_kind', 'user'))).* \
             FROM workflow_run r WHERE r.tenant_id = $1 AND r.run_id = $2 RETURNING run_id",
        )
        .bind(&self.tenant)
        .bind(from)
        .bind(&who.principal().id)
        .fetch_one(&self.pool)
        .await
        .unwrap();
        self.fail_run(run).await;
        run
    }

    async fn install_app(&self) -> Uuid {
        let app = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO app_installation \
             (tenant_id, org, app_id, app_name, installed_version, installed_by) \
             VALUES ($1, 'acme', $2, $3, '1.0.0', 'admin')",
        )
        .bind(&self.tenant)
        .bind(app)
        .bind(SECRET)
        .execute(&self.pool)
        .await
        .unwrap();
        app
    }

    async fn notify(&self, app: Uuid, to: &AuthContext) {
        app_gateway::NotificationStore::new(self.pool.clone())
            .send(&self.alice, app, &to.principal().id, SECRET, Some(SECRET))
            .await
            .unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn every_kind_arrives_once_without_its_contents() {
    let _serial = SERIAL.lock().await;
    let Some(env) = setup().await else { return };
    let bob = &env.bob;
    let table = env.expense_table().await;
    let wf = env.enable(table, None).await;
    let old = env.submit(table, SECRET, bob).await;
    let thread = env.thread(bob).await;
    let runs = [
        env.running(bob, thread).await,
        env.running(bob, thread).await,
        env.running(bob, thread).await,
        env.running(bob, thread).await,
    ];
    env.settle().await;
    env.finish(runs[3], RunStatus::Done).await;

    // 初めて: 件数だけ。もう終わった回答も、待っている承認も、できごとには出さない。
    let first = env.poll(bob, None).await;
    assert_eq!(first.body["resumed"], false);
    assert_eq!(first.body["has_more"], false);
    assert!(first.events().is_empty(), "{}", first.body);
    assert_eq!(first.count("workflow_approval"), 1);
    assert_eq!(first.count("chat_approval"), 0);

    // 変わりが無いときは空のまま。OpenFGA に聞くのは、待っている承認の担当のロールと、行が見えるかだけ。
    let quiet = env.poll(bob, Some(&first.cursor())).await;
    assert_eq!(quiet.body["resumed"], true);
    assert!(quiet.events().is_empty(), "{}", quiet.body);

    env.submit(table, SECRET, bob).await;
    env.settle().await;
    env.finish(runs[0], RunStatus::Done).await;
    env.finish(runs[1], RunStatus::Failed).await;
    env.wait_for_approval(runs[2], "tc-1").await;
    env.own_workflow(wf, bob).await;
    let failed = env.failed_run(env.run_of(wf, old).await).await;
    let app = env.install_app().await;
    env.notify(app, bob).await;
    env.notify(app, bob).await;

    let got = env.poll(bob, Some(&quiet.cursor())).await;
    assert_eq!(
        got.kinds(),
        [
            "answer_failed",
            "answer_ready",
            "app_notification",
            "chat_approval",
            "workflow_approval",
            "workflow_failed"
        ],
        "{}",
        got.body
    );
    let event = |kind: &str| got.events().iter().find(|e| e["kind"] == kind).unwrap();
    assert_eq!(
        event("answer_ready")["target"],
        json!({ "type": "thread", "id": thread, "run_id": runs[0] })
    );
    assert_eq!(event("answer_failed")["target"]["run_id"], json!(runs[1]));
    assert_eq!(event("chat_approval")["target"]["run_id"], json!(runs[2]));
    assert_eq!(
        event("workflow_failed")["target"],
        json!({ "type": "workflow", "id": wf, "run_id": failed })
    );
    assert_eq!(event("app_notification")["count"], 2);
    assert!(event("app_notification")["target"].is_null());
    let approval = event("workflow_approval")["target"]["id"].as_str().unwrap();
    let (st, _) = env.get(bob, &format!("/approvals/{approval}")).await;
    assert_eq!(st, StatusCode::OK, "開く先から承認を開ける");
    // 決まった欄だけを返す（中身の欄が後から混ざらない）。
    for e in got.events() {
        for (k, v) in e.as_object().unwrap() {
            assert!(
                ["kind", "target", "count", "at"].contains(&k.as_str()),
                "{e}"
            );
            for k in v.as_object().into_iter().flat_map(|t| t.keys()) {
                assert!(["type", "id", "run_id"].contains(&k.as_str()), "{e}");
            }
        }
    }

    // 件数は今の画面と同じ。
    assert_eq!(
        got.count("workflow_approval"),
        env.get(bob, "/approvals/count").await.1["count"]
    );
    assert_eq!(got.count("workflow_approval"), 2);
    let (_, mine) = env.get(bob, "/me/approvals").await;
    assert_eq!(
        got.count("chat_approval"),
        json!(mine["items"].as_array().unwrap().len())
    );
    assert_eq!(got.count("chat_approval"), 1);

    // 二度と届かない。終わった回答を後から止めても、承認待ちのハートビートやワーカーの取り直しが行を書き換えても同じ。
    env.chat
        .request_cancel(bob, thread, runs[0], None)
        .await
        .unwrap();
    // 本文の完了に間に合わなかった自動タイトルは、終わった回答にイベントを積めない（行の採番も動かさない）。
    let title = chat::StreamEventKind::ThreadTitle {
        title: SECRET.into(),
    };
    for ended in [runs[0], runs[1]] {
        let seq = env.chat.append_stream_event(ended, 0, &title).await;
        assert_eq!(seq.unwrap(), None);
    }
    assert!(!env.chat.clear_pending_approval(runs[0], 0).await.unwrap());
    env.chat.heartbeat(runs[2], 0, 60).await.unwrap();
    env.retake(runs[2]).await;
    env.wait_for_approval(runs[2], "tc-1").await;
    sqlx::query("UPDATE workflow_approval SET reconciled_at = now(), updated_at = now() WHERE tenant_id = $1")
        .bind(&env.tenant)
        .execute(&env.pool)
        .await
        .unwrap();
    let again = env.poll(bob, Some(&got.cursor())).await;
    assert!(again.events().is_empty(), "{}", again.body);
    // 別のワーカーが生成し直して、違う id で待ち直した: 同じ承認待ちの続き。
    env.retake(runs[2]).await;
    env.wait_for_approval(runs[2], "tc-1b").await;
    let retaken = env.poll(bob, Some(&again.cursor())).await;
    assert!(retaken.events().is_empty(), "{}", retaken.body);
    assert_eq!(retaken.count("chat_approval"), 1);
    // 同じ id で別のツールになった: 別の承認として知らせ、記録の中身も今回のものになる。
    env.retake(runs[2]).await;
    env.wait_for(runs[2], "tc-1b", "other.tool").await;
    let swapped = env.poll(bob, Some(&retaken.cursor())).await;
    assert_eq!(swapped.kinds(), ["chat_approval"], "{}", swapped.body);
    let item = env.get(bob, "/me/approvals").await.1["items"][0].clone();
    assert_eq!(item["tool_name"], "other.tool");
    let stale = env
        .chat
        .submit_approval(bob, thread, runs[2], "tc-1b", SECRET, true, None)
        .await;
    assert!(
        matches!(stale, Err(chat::ChatError::Invalid(_))),
        "古い中身では承認できない"
    );
    // 決着した後の次の承認は、新しい出来事。
    env.resume(runs[2]).await;
    env.wait_for_approval(runs[2], "tc-2").await;
    let next = env.poll(bob, Some(&swapped.cursor())).await;
    assert_eq!(next.kinds(), ["chat_approval"]);
    // 取得する前に決めた承認は、ワーカーが拾う前でも載らない。
    env.resume(runs[2]).await;
    env.wait_for_approval(runs[2], "tc-3").await;
    assert!(env
        .chat
        .submit_approval(bob, thread, runs[2], "tc-3", SECRET, true, None)
        .await
        .unwrap());
    let decided = env.poll(bob, Some(&next.cursor())).await;
    assert!(decided.events().is_empty(), "{}", decided.body);
    env.cleanup().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn answers_finishing_together_are_neither_lost_nor_repeated() {
    let _serial = SERIAL.lock().await;
    let Some(env) = setup().await else { return };
    let bob = &env.bob;
    let thread = env.thread(bob).await;

    // 先に始まり、後から確定する回答。間に聞いた位置より時刻は前になる。
    let (slow, quick) = (
        env.running(bob, thread).await,
        env.running(bob, thread).await,
    );
    let start = env.poll(bob, None).await;
    let mut tx = env.pool.begin().await.unwrap();
    sqlx::query("UPDATE generation_run SET status = 'done', updated_at = now() WHERE run_id = $1")
        .bind(slow)
        .execute(&mut *tx)
        .await
        .unwrap();
    env.finish(quick, RunStatus::Done).await;
    let mid = env.poll(bob, Some(&start.cursor())).await;
    assert_eq!(mid.runs(), [quick], "{}", mid.body);
    tx.commit().await.unwrap();
    let late = env.poll(bob, Some(&mid.cursor())).await;
    assert_eq!(late.runs(), [slow], "{}", late.body);

    // 並んで終わる間も聞き続ける。どれも 1 回だけ届く。
    let mut runs = Vec::new();
    for _ in 0..60 {
        runs.push(env.running(bob, thread).await);
    }
    let finishing = futures::future::join_all(runs.iter().map(|r| env.finish(*r, RunStatus::Done)));
    let polling = async {
        let (mut seen, mut cursor) = (HashMap::<Uuid, usize>::new(), late.cursor());
        for _ in 0..200 {
            let p = env.poll(bob, Some(&cursor)).await;
            cursor = p.cursor();
            for r in p.runs() {
                *seen.entry(r).or_default() += 1;
            }
            if seen.len() == runs.len() {
                break;
            }
        }
        (seen, cursor)
    };
    let (_, (seen, cursor)) = tokio::join!(finishing, polling);
    assert_eq!(seen.len(), runs.len());
    assert!(seen.values().all(|n| *n == 1), "{seen:?}");

    // 1 ページ（100 件）を超える分も、続きを読めば全部が 1 回ずつ届く。同じ時刻に並んでも抜けない。
    sqlx::query(
        "INSERT INTO generation_run (message_id, thread_id, org, tenant_id, actor, status) \
         SELECT message_id, thread_id, org, tenant_id, actor, 'done' FROM generation_run, \
                generate_series(1, 250) WHERE run_id = $1",
    )
    .bind(quick)
    .execute(&env.pool)
    .await
    .unwrap();
    let (mut cursor, mut sizes, mut all) = (cursor, vec![], vec![]);
    loop {
        let p = env.poll(bob, Some(&cursor)).await;
        cursor = p.cursor();
        sizes.push(p.events().len());
        all.extend(p.runs());
        if sizes.len() == 1 {
            // 読みかけの間に終わったものも届く。
            let r = env.running(bob, thread).await;
            env.finish(r, RunStatus::Done).await;
        }
        if p.body["has_more"] == false {
            break;
        }
    }
    // 最後の応答は、読みかけの範囲に続けて、その後に終わった 1 件まで読み切る。
    assert_eq!(sizes, [100, 100, 51]);
    let last = env.poll(bob, Some(&cursor)).await;
    all.extend(last.runs());
    let unique: std::collections::HashSet<Uuid> = all.iter().copied().collect();
    assert_eq!((all.len(), unique.len()), (251, 251));
    env.cleanup().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn hidden_foreign_and_stopped_items_never_show_up() {
    let _serial = SERIAL.lock().await;
    let Some(env) = setup().await else { return };
    let bob = &env.bob;
    let table = env.expense_table().await;
    let wf = env.enable(table, None).await;
    let record = env.submit(table, SECRET, bob).await;
    env.settle().await;
    let run_of_bob = env.run_of(wf, record).await;
    let start = env.poll(bob, None).await;

    // 権限を外した会話の run、削除した会話の run、停止した run。
    let unshared = env.thread(bob).await;
    let (a, b) = (
        env.running(bob, unshared).await,
        env.running(bob, unshared).await,
    );
    env.finish(a, RunStatus::Done).await;
    env.wait_for_approval(b, "tc-1").await;
    env.fga
        .delete_tuple(
            &bob.subject(),
            Relation::Owner,
            &bob.ns().thread(&unshared.to_string()),
        )
        .await
        .unwrap();
    let deleted = env.thread(bob).await;
    let (c, d) = (
        env.running(bob, deleted).await,
        env.running(bob, deleted).await,
    );
    env.finish(c, RunStatus::Failed).await;
    env.wait_for_approval(d, "tc-2").await;
    env.exec(
        "UPDATE thread SET deleted_at = now() WHERE id = $1",
        deleted,
    )
    .await;
    let open = env.thread(bob).await;
    let (stopped, crossed) = (env.running(bob, open).await, env.running(bob, open).await);
    env.chat
        .request_cancel(bob, open, stopped, None)
        .await
        .unwrap();
    env.finish(stopped, RunStatus::Cancelled).await;
    // 止めたのと失敗が重なった。
    env.chat
        .request_cancel(bob, open, crossed, None)
        .await
        .unwrap();
    env.finish(crossed, RunStatus::Failed).await;
    // 担当者の行を消した承認、行を読めない承認、権限の無いワークフローの run、アンインストールしたアプリ。
    let hidden = env.submit(table, SECRET, &env.dave).await;
    env.settle().await;
    let hidden_run = env.run_of(wf, hidden).await;
    env.clone_approvals(hidden_run, bob, 1, 3).await;
    env.clone_approvals(run_of_bob, bob, 1, 2).await;
    sqlx::query(
        "DELETE FROM workflow_approval_assignee x USING workflow_approval a \
         WHERE a.tenant_id = x.tenant_id AND a.approval_id = x.approval_id \
           AND a.tenant_id = $1 AND a.run_id = $2",
    )
    .bind(&env.tenant)
    .bind(run_of_bob)
    .execute(&env.pool)
    .await
    .unwrap();
    env.failed_run(hidden_run).await;
    let app = env.install_app().await;
    env.notify(app, bob).await;
    env.exec(
        "UPDATE app_installation SET status = 'revoked' WHERE app_id = $1",
        app,
    )
    .await;
    // 起案者が別の run（共有された会話でも、通知の相手は起案者だけ）。
    let shared = env.thread(&env.dave).await;
    env.fga
        .write_tuple(
            &bob.subject(),
            Relation::Editor,
            &bob.ns().thread(&shared.to_string()),
        )
        .await
        .unwrap();
    let daves = env.running(&env.dave, shared).await;
    env.finish(daves, RunStatus::Done).await;
    // 同じ人の id の、ほかのテナントの回答。
    let foreign = env.running(bob, open).await;
    let mut tx = env.pool.begin().await.unwrap();
    let other = format!("{}-x", env.tenant);
    sqlx::query("SET CONSTRAINTS ALL DEFERRED")
        .execute(&mut *tx)
        .await
        .unwrap();
    for sql in [
        "WITH t AS (INSERT INTO thread (org, tenant_id, owner, title) \
           SELECT org, $2, owner, title FROM thread WHERE id = (SELECT thread_id FROM generation_run WHERE run_id = $1) \
           RETURNING id), \
         m AS (INSERT INTO message (thread_id, org, tenant_id, role) \
           SELECT id, 'acme', $2, 'assistant' FROM t RETURNING id, thread_id) \
         INSERT INTO generation_run (message_id, thread_id, org, tenant_id, actor, status) \
           SELECT m.id, m.thread_id, 'acme', $2, r.actor, 'done' FROM m, generation_run r WHERE r.run_id = $1",
    ] {
        sqlx::query(sql)
            .bind(foreign)
            .bind(&other)
            .execute(&mut *tx)
            .await
            .unwrap();
    }
    tx.commit().await.unwrap();

    let got = env.poll(bob, Some(&start.cursor())).await;
    assert_eq!(got.body["resumed"], true);
    assert!(got.events().is_empty(), "{}", got.body);
    assert_eq!(got.count("chat_approval"), 0);
    assert_eq!(got.count("workflow_approval"), 0);

    // 別の利用者の cursor は復号できない。
    let dave_start = env.poll(&env.dave, None).await;
    env.finish(foreign, RunStatus::Done).await;
    let (st, body) = env
        .get(
            bob,
            &format!("/me/notifications?cursor={}", dave_start.cursor()),
        )
        .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{body}");
    // 本人の続きなら届く。
    let own = env.poll(bob, Some(&got.cursor())).await;
    assert_eq!(own.runs(), [foreign], "{}", own.body);

    // 復号できない cursor は 400、セッションが無ければ 401。
    let mut tampered = got.cursor();
    let last = tampered.pop().unwrap();
    tampered.push(if last == 'A' { 'B' } else { 'A' });
    for bad in ["x", "3.2-1-100-20-0...", tampered.as_str()] {
        let (st, body) = env
            .get(bob, &format!("/me/notifications?cursor={bad}"))
            .await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "{bad}: {body}");
    }
    let (st, _) = env
        .send(
            Request::builder()
                .uri("/me/notifications")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);
    env.storage
        .purge_tenant(&other, "acme", "provisioner:test")
        .await
        .unwrap();
    env.cleanup().await;
}

/// 種類をまたぐページ送りと、終わりが 1 回だけであること。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pages_across_kinds_and_a_run_ends_only_once() {
    let _serial = SERIAL.lock().await;
    let Some(env) = setup().await else { return };
    let bob = &env.bob;
    let table = env.expense_table().await;
    let wf = env.enable(table, None).await;
    let record = env.submit(table, SECRET, bob).await;
    env.settle().await;
    let run = env.run_of(wf, record).await;
    env.own_workflow(wf, bob).await;
    let thread = env.thread(bob).await;
    let answer = env.running(bob, thread).await;
    let start = env.poll(bob, None).await;

    // 回答 70・業務の承認 70・失敗 70 を、すべて同じ時刻にする（種類の順番だけが並びを決める）。
    env.clone_approvals(run, bob, 1, 70).await;
    let at = chrono::Utc::now();
    let mut tx = env.pool.begin().await.unwrap();
    for sql in [
        "UPDATE workflow_approval SET created_at = $2 WHERE run_id = $1",
        "WITH n AS (INSERT INTO workflow_run \
           SELECT (jsonb_populate_record(NULL::workflow_run, to_jsonb(r) || jsonb_build_object( \
             'run_id', gen_random_uuid(), 'status', 'failed', 'finished_at', $2, 'trigger_id', NULL))).* \
           FROM workflow_run r, generate_series(1, 70) WHERE r.run_id = $1 RETURNING tenant_id, run_id) \
         INSERT INTO run_event (tenant_id, run_id, seq, kind, created_at) \
           SELECT tenant_id, run_id, 1, 'run.failed', $2 FROM n",
    ] {
        sqlx::query(sql).bind(run).bind(at).execute(&mut *tx).await.unwrap();
    }
    sqlx::query(
        "INSERT INTO generation_run (message_id, thread_id, org, tenant_id, actor, status, updated_at) \
         SELECT message_id, thread_id, org, tenant_id, actor, 'done', $2 FROM generation_run, \
                generate_series(1, 70) WHERE run_id = $1",
    )
    .bind(answer)
    .bind(at)
    .execute(&mut *tx)
    .await
    .unwrap();
    // 同じテナントの、ほかの組織の回答（本人の id は同じ）は載らない。
    sqlx::query(
        "INSERT INTO generation_run (message_id, thread_id, org, tenant_id, actor, status, updated_at) \
         SELECT message_id, thread_id, 'other', tenant_id, actor, 'done', $2 FROM generation_run \
         WHERE run_id = $1",
    )
    .bind(answer)
    .bind(at)
    .execute(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();
    let (mut cursor, mut sizes, mut kinds) = (start.cursor(), vec![], HashMap::new());
    let mut targets = std::collections::HashSet::new();
    loop {
        let p = env.poll(bob, Some(&cursor)).await;
        cursor = p.cursor();
        sizes.push(p.events().len());
        for e in p.events() {
            *kinds
                .entry(e["kind"].as_str().unwrap().to_string())
                .or_insert(0) += 1;
            assert!(targets.insert(e["target"].to_string()), "二重: {e}");
        }
        if p.body["has_more"] == false {
            break;
        }
    }
    assert_eq!(sizes, [100, 100, 10]);
    assert_eq!(
        kinds,
        HashMap::from(
            ["answer_ready", "workflow_approval", "workflow_failed"].map(|k| (k.to_string(), 70))
        )
    );

    // 孤児回収が失敗にした後は、元のワーカーが別の結果で確定できない（失敗の後に「できた」が届かない）。
    assert!(env.chat.force_fail_run(answer, "x", SECRET).await.unwrap());
    assert!(!env
        .chat
        .finalize_run(answer, 0, RunStatus::Done, &[], None, None)
        .await
        .unwrap());
    assert!(!env
        .chat
        .set_run_status_fenced(answer, 0, RunStatus::Running)
        .await
        .unwrap());
    assert!(!env.chat.force_fail_run(answer, "x", SECRET).await.unwrap());
    let end = env.poll(bob, Some(&cursor)).await;
    assert_eq!(end.kinds(), ["answer_failed"], "{}", end.body);

    // 無い回答を止めようとしたら、これまでどおり見つからない。
    assert!(matches!(
        env.chat
            .request_cancel(bob, thread, Uuid::new_v4(), None)
            .await,
        Err(chat::ChatError::NotFound)
    ));
    env.cleanup().await;
}

/// 認可の確認ができないときは 503。続きは進まず、同じ位置で聞き直せば届く。回答・チャットの承認・ワークフローの失敗と、
/// 本人宛ての業務の承認（行の見え方の確認）のどれが候補でも同じ。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_authz_outage_does_not_lose_events() {
    let _serial = SERIAL.lock().await;
    let Some(env) = setup().await else { return };
    let bob = &env.bob;
    let thread = env.thread(bob).await;
    let (run, waiting) = (
        env.running(bob, thread).await,
        env.running(bob, thread).await,
    );
    let table = env.expense_table().await;
    let wf = env.enable(table, None).await;
    env.own_workflow(wf, bob).await;
    let mut cursor = env.poll(bob, None).await.cursor();
    for kind in [
        "answer_ready",
        "chat_approval",
        "workflow_approval",
        "workflow_failed",
    ] {
        match kind {
            "answer_ready" => env.finish(run, RunStatus::Done).await,
            "chat_approval" => env.wait_for_approval(waiting, "tc-1").await,
            "workflow_approval" => {
                // 前のチャットの承認で止まらないように片付ける。
                env.finish(waiting, RunStatus::Cancelled).await;
                let record = env.submit(table, SECRET, bob).await;
                env.settle().await;
                // 担当を本人だけにする（部署の確認ではなく、行の見え方の確認で止まることを確かめる）。
                sqlx::query(
                    "DELETE FROM workflow_approval_assignee WHERE tenant_id = $1 AND kind = 'role'",
                )
                .bind(&env.tenant)
                .execute(&env.pool)
                .await
                .unwrap();
                assert!(env.item_for(bob, record).await.is_some());
            }
            _ => {
                let from: Uuid = sqlx::query_scalar(
                    "SELECT run_id FROM workflow_run WHERE tenant_id = $1 LIMIT 1",
                )
                .bind(&env.tenant)
                .fetch_one(&env.pool)
                .await
                .unwrap();
                // 承認の実行ごと失敗で終わらせ、候補をワークフローの失敗だけにする。
                env.fail_run(from).await;
            }
        }
        env.set_fga_down(true);
        let (st, body) = env
            .get(bob, &format!("/me/notifications?cursor={cursor}"))
            .await;
        let (listed, _) = env.get(bob, "/me/approvals").await;
        env.set_fga_down(false);
        assert_eq!(st, StatusCode::SERVICE_UNAVAILABLE, "{kind}: {body}");
        if kind == "chat_approval" {
            assert_eq!(
                listed,
                StatusCode::INTERNAL_SERVER_ERROR,
                "一覧の応答は変えない"
            );
        }
        let got = env.poll(bob, Some(&cursor)).await;
        assert_eq!(got.kinds(), [kind], "{}", got.body);
        cursor = got.cursor();
    }
    env.cleanup().await;
}

/// 認可で落ちる候補がどれだけ並んでも、応答からは分からない: `has_more` は立たず、`cursor` の長さも同じで、id も
/// 出ない。後ろにある見える出来事は、次の取得で届く。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rejected_candidates_leave_no_trace_in_the_response() {
    use base64::Engine as _;
    let _serial = SERIAL.lock().await;
    let Some(env) = setup().await else { return };
    let bob = &env.bob;
    let table = env.expense_table().await;
    let wf = env.enable(table, None).await;
    let hidden = env.submit(table, SECRET, &env.dave).await;
    env.settle().await;
    let start = env.poll(bob, None).await;
    let calm = env.poll(bob, Some(&start.cursor())).await;
    let open = env.thread(bob).await;
    let (first, last) = (env.running(bob, open).await, env.running(bob, open).await);
    env.finish(first, RunStatus::Done).await;
    // bob 宛てだが行を読めない承認を、1 回に読む上限（500 件）より多く並べ、その後ろに見える回答を置く。
    let run = env.run_of(wf, hidden).await;
    env.clone_approvals(run, bob, 1, 520).await;
    env.finish(last, RunStatus::Done).await;
    env.exec(
        "UPDATE generation_run SET updated_at = now() + interval '1 minute' WHERE run_id = $1",
        last,
    )
    .await;
    let lost = env.thread(bob).await;
    let waiting = env.running(bob, lost).await;
    env.wait_for_approval(waiting, "tc-hidden").await;
    env.fga
        .delete_tuple(
            &bob.subject(),
            Relation::Owner,
            &bob.ns().thread(&lost.to_string()),
        )
        .await
        .unwrap();
    let page = env.poll(bob, Some(&calm.cursor())).await;
    assert_eq!(page.runs(), [first], "{}", page.body);
    assert_eq!(
        page.body["has_more"], false,
        "読む上限で止まっても表に出さない"
    );
    assert_eq!(page.count("chat_approval"), 0);
    for c in page.body["counts"].as_array().unwrap() {
        assert_eq!((&c["count"], &c["more"]), (&json!(0), &json!(false)), "{c}");
    }
    assert_eq!(page.cursor().len(), calm.cursor().len());
    let ids: Vec<Uuid> =
        sqlx::query_scalar("SELECT approval_id FROM workflow_approval WHERE tenant_id = $1")
            .bind(&env.tenant)
            .fetch_all(&env.pool)
            .await
            .unwrap();
    assert!(ids.len() > 520);
    let sealed = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(page.cursor())
        .unwrap();
    let mut shown = page.body.to_string();
    shown.push_str(&String::from_utf8_lossy(&sealed));
    for id in ids.iter().chain([&waiting, &lost]) {
        assert!(!shown.contains(&id.to_string()) && !shown.contains(&id.simple().to_string()));
    }
    let next = env.poll(bob, Some(&page.cursor())).await;
    assert_eq!(next.runs(), [last], "{}", next.body);
    let end = env.poll(bob, Some(&next.cursor())).await;
    assert!(end.events().is_empty(), "{}", end.body);
    // 載せる上限（100 件）ちょうどの後ろに、落ちる候補だけがあるときも立てない。101 件目が見えるときだけ立てる。
    let mut cursor = end.cursor();
    for (visible, want) in [(100, false), (101, true)] {
        sqlx::query(
            "INSERT INTO generation_run (message_id, thread_id, org, tenant_id, actor, status) \
             SELECT message_id, thread_id, org, tenant_id, actor, 'done' FROM generation_run, \
                    generate_series(1, $2) WHERE run_id = $1",
        )
        .bind(first)
        .bind(visible)
        .execute(&env.pool)
        .await
        .unwrap();
        let from = if want { 531 } else { 521 };
        env.clone_approvals(run, bob, from, from + 5).await;
        let full = env.poll(bob, Some(&cursor)).await;
        assert_eq!(full.events().len(), 100);
        assert_eq!(full.body["has_more"], want);
        cursor = full.cursor();
    }
    let rest = env.poll(bob, Some(&cursor)).await;
    assert_eq!(rest.events().len(), 1);
    // 見える承認がちょうど 99 件で、残りの候補を数え切れないとき: 既存の API は `more` を立てるが、こちらは立てない。
    let mine = env.submit(table, SECRET, bob).await;
    env.settle().await;
    env.clone_approvals(env.run_of(wf, mine).await, bob, 1, 98)
        .await;
    env.exec(
        "UPDATE workflow_approval SET created_at = now() + interval '1 hour' WHERE run_id = $1",
        env.run_of(wf, mine).await,
    )
    .await;
    let (_, inbox) = env.get(bob, "/approvals/count").await;
    assert_eq!(inbox, json!({ "count": 99, "more": true }));
    let full = env.poll(bob, Some(&rest.cursor())).await;
    assert_eq!(
        full.body["counts"][1],
        json!({ "kind": "workflow_approval", "count": 99, "more": false })
    );
    env.cleanup().await;
}

/// チャットの承認待ちが 100 件を超えても、件数は 99+ になり、出来事は 1 件ずつ届く。ワーカーの取り直しで状態が
/// running に戻っている間に取得しても落とさず、待ち直しても増えない。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn many_chat_approvals_are_all_delivered_once() {
    let _serial = SERIAL.lock().await;
    let Some(env) = setup().await else { return };
    let bob = &env.bob;
    let thread = env.thread(bob).await;
    let start = env.poll(bob, None).await;
    let mut runs = Vec::new();
    for _ in 0..130 {
        let run = env.running(bob, thread).await;
        env.wait_for_approval(run, "tc-1").await;
        runs.push(run);
    }
    // 取り直しの途中: 記録は残ったまま、状態だけ running。
    env.retake(runs[0]).await;
    let one = env.poll(bob, Some(&start.cursor())).await;
    assert_eq!(one.count("chat_approval"), 99);
    assert_eq!(one.body["counts"][0]["more"], true);
    assert_eq!(one.body["has_more"], true);
    for run in &runs {
        if *run != runs[0] {
            env.retake(*run).await;
        }
        env.wait_for_approval(*run, "tc-1").await;
    }
    let two = env.poll(bob, Some(&one.cursor())).await;
    assert_eq!(two.body["has_more"], false);
    let mut got = one.runs();
    got.extend(two.runs());
    got.sort_unstable();
    runs.sort_unstable();
    assert_eq!(got, runs);
    let end = env.poll(bob, Some(&two.cursor())).await;
    assert!(end.events().is_empty(), "{}", end.body);
    env.cleanup().await;
}

/// 失敗は起きた回数だけ届く: 聞く前に再開しても抜けず、後から実行の行が書き換わっても増えない。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn workflow_failures_survive_resume_and_later_writes() {
    let _serial = SERIAL.lock().await;
    let Some(env) = setup().await else { return };
    let bob = &env.bob;
    let table = env.expense_table().await;
    let wf = env.enable(table, None).await;
    let record = env.submit(table, SECRET, &env.dave).await;
    env.settle().await;
    env.own_workflow(wf, bob).await;
    let from = env.run_of(wf, record).await;
    let start = env.poll(bob, None).await;
    let run = env.failed_run(from).await;
    // 聞く前に再開した（`resume_failed` と同じく、同じ行を実行中に戻す）。
    env.exec(
        "UPDATE workflow_run SET status = 'running', finished_at = NULL WHERE run_id = $1",
        run,
    )
    .await;
    let first = env.poll(bob, Some(&start.cursor())).await;
    assert_eq!(first.kinds(), ["workflow_failed"], "{}", first.body);
    assert_eq!(first.runs(), [run]);
    // 起動元の情報の追記（発火の記録）が後から確定しても、もう一度は届かない。
    env.exec(
        "UPDATE workflow_run SET cause_run_id = run_id WHERE run_id = $1",
        run,
    )
    .await;
    let quiet = env.poll(bob, Some(&first.cursor())).await;
    assert!(quiet.events().is_empty(), "{}", quiet.body);
    // 再開した実行がまた失敗したら、新しいできごと。
    env.fail_run(run).await;
    let again = env.poll(bob, Some(&quiet.cursor())).await;
    assert_eq!(again.runs(), [run], "{}", again.body);
    env.cleanup().await;
}

/// 失敗は、ワークフローの所有者（予定・イベントでの起動も）と、その実行を起動した本人だけに届く。共有されただけの人には
/// 届かない。権限は届ける時点のものを見る。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn workflow_failures_reach_only_the_owner_and_the_starter() {
    let _serial = SERIAL.lock().await;
    let Some(env) = setup().await else { return };
    let (alice, bob, dave) = (&env.alice, &env.bob, &env.dave);
    let table = env.expense_table().await;
    let wf = env.enable(table, None).await;
    let record = env.submit(table, SECRET, dave).await;
    env.settle().await;
    env.share_workflow(wf, bob).await;
    let from = env.run_of(wf, record).await;
    let mut owner = env.poll(alice, None).await.cursor();
    let mut shared = env.poll(bob, None).await.cursor();

    let by_event = env.failed_run(from).await;
    let by_schedule = env.failed_run(from).await;
    env.exec(
        "UPDATE workflow_run SET trigger_kind = 'schedule' WHERE run_id = $1",
        by_schedule,
    )
    .await;
    let by_dave = env.failed_run_by(from, dave).await;
    let by_bob = env.failed_run_by(from, bob).await;
    // 実行主体の種類が利用者でなければ、id が同じでも本人の起動ではない。
    let namesake = env.failed_run_by(from, bob).await;
    env.exec(
        "UPDATE workflow_run SET principal_kind = 'workflow' WHERE run_id = $1",
        namesake,
    )
    .await;

    let got = env.poll(alice, Some(&owner)).await;
    let mut all = vec![by_event, by_schedule, by_dave, by_bob, namesake];
    let mut runs = got.runs();
    all.sort_unstable();
    runs.sort_unstable();
    assert_eq!(runs, all, "所有者には全部: {}", got.body);
    owner = got.cursor();
    let got = env.poll(bob, Some(&shared)).await;
    assert_eq!(got.kinds(), ["workflow_failed"], "{}", got.body);
    assert_eq!(got.runs(), [by_bob], "共有された人には自分の起動だけ");
    shared = got.cursor();

    // 共有を外された後は、自分が起動した実行の失敗も届かない。所有者でなくなった人にも届かない。
    env.failed_run_by(from, bob).await;
    let object = alice.ns().artifact(&wf.to_string());
    for (who, relation) in [(bob, Relation::Viewer), (alice, Relation::Owner)] {
        env.fga
            .delete_tuple(&who.subject(), relation, &object)
            .await
            .unwrap();
    }
    // 閲覧だけが残っても、所有者としては扱わない。
    env.share_workflow(wf, alice).await;
    for (who, cursor) in [(bob, &shared), (alice, &owner)] {
        let got = env.poll(who, Some(cursor)).await;
        assert!(got.events().is_empty(), "{}", got.body);
    }
    env.cleanup().await;
}

/// 再実行で待ち直した業務の承認は、その回の待ち始めの日時で届く。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_repeated_approval_carries_the_time_of_its_own_round() {
    let _serial = SERIAL.lock().await;
    let Some(env) = setup().await else { return };
    let bob = &env.bob;
    let table = env.expense_table().await;
    let wf = env.enable(table, None).await;
    let record = env.submit(table, SECRET, bob).await;
    env.settle().await;
    let run = env.run_of(wf, record).await;
    env.exec(
        "UPDATE workflow_approval SET created_at = now() - interval '1 day' WHERE run_id = $1",
        run,
    )
    .await;
    let start = env.poll(bob, None).await;
    let resumed_at = chrono::Utc::now();
    // 停止（`suspend`）と同じく、台帳の行を残して担当者の行だけを入れ直す。
    env.exec(
        "WITH gone AS (DELETE FROM workflow_approval_assignee x USING workflow_approval a \
                       WHERE a.tenant_id = x.tenant_id AND a.approval_id = x.approval_id \
                         AND a.run_id = $1 RETURNING x.tenant_id, x.approval_id) \
         UPDATE workflow_approval a SET updated_at = now() FROM gone \
         WHERE a.tenant_id = gone.tenant_id AND a.approval_id = gone.approval_id",
        run,
    )
    .await;
    sqlx::query(
        "INSERT INTO workflow_approval_assignee (tenant_id, approval_id, kind, subject) \
         SELECT tenant_id, approval_id, 'user', $2 FROM workflow_approval WHERE run_id = $1",
    )
    .bind(run)
    .bind(&bob.principal().id)
    .execute(&env.pool)
    .await
    .unwrap();
    let got = env.poll(bob, Some(&start.cursor())).await;
    assert_eq!(got.kinds(), ["workflow_approval"], "{}", got.body);
    let at: chrono::DateTime<chrono::Utc> =
        got.events()[0]["at"].as_str().unwrap().parse().unwrap();
    assert!(at >= resumed_at - chrono::Duration::seconds(5), "{at}");
    env.cleanup().await;
}

/// ミニアプリの通知は、100 件を超えても数を落とさない。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn app_notifications_are_counted_in_full() {
    let _serial = SERIAL.lock().await;
    let Some(env) = setup().await else { return };
    let bob = &env.bob;
    let app = env.install_app().await;
    let mut cursor = env.poll(bob, None).await.cursor();
    let mut total = 0;
    for n in [130, 1] {
        for _ in 0..n {
            env.notify(app, bob).await;
        }
        let got = env.poll(bob, Some(&cursor)).await;
        assert_eq!(got.kinds(), ["app_notification"], "{}", got.body);
        total += got.events()[0]["count"].as_u64().unwrap();
        cursor = got.cursor();
    }
    assert_eq!(total, 131);
    assert!(env.poll(bob, Some(&cursor)).await.events().is_empty());
    env.cleanup().await;
}

/// 孤児回収が待つ間に元のワーカーが完了を確定したら、回収は見送り、失敗のイベントも残さない（購読が「失敗」で閉じない）。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_reaper_that_loses_the_race_leaves_no_error_event() {
    let _serial = SERIAL.lock().await;
    let Some(env) = setup().await else { return };
    let bob = &env.bob;
    let thread = env.thread(bob).await;
    let run = env.running(bob, thread).await;
    let start = env.poll(bob, None).await;
    let errors = || async {
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM generation_event WHERE run_id = $1 AND type = 'error'",
        )
        .bind(run)
        .fetch_one(&env.pool)
        .await
        .unwrap()
    };
    // 元のワーカーの確定（thread → run の順にロックする）の途中で、孤児回収が始まる。
    let mut worker = env.pool.begin().await.unwrap();
    for sql in [
        "UPDATE thread SET updated_at = now() WHERE id = \
           (SELECT thread_id FROM generation_run WHERE run_id = $1)",
        "UPDATE generation_run SET status = 'done', updated_at = now() WHERE run_id = $1",
    ] {
        sqlx::query(sql)
            .bind(run)
            .execute(&mut *worker)
            .await
            .unwrap();
    }
    let chat = Arc::clone(&env.chat);
    let reaper = tokio::spawn(async move { chat.force_fail_run(run, "x", SECRET).await });
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(!reaper.is_finished());
    assert_eq!(errors().await, 0, "確定の前に失敗のイベントを見せない");
    worker.commit().await.unwrap();
    assert!(!reaper.await.unwrap().unwrap());
    assert_eq!(errors().await, 0);
    let got = env.poll(bob, Some(&start.cursor())).await;
    assert_eq!(got.kinds(), ["answer_ready"], "{}", got.body);
    env.cleanup().await;
}

/// 変わりが無く、担当の承認も無い人の 1 回は、OpenFGA に 1 度も聞かない。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_quiet_poll_does_not_ask_openfga() {
    let _serial = SERIAL.lock().await;
    let Some(env) = setup().await else { return };
    let start = env.poll(&env.bob, None).await;
    let before = env.fga_calls.snapshot();
    env.poll(&env.bob, Some(&start.cursor())).await;
    assert_eq!(env.fga_calls.snapshot(), before);
    env.cleanup().await;
}
