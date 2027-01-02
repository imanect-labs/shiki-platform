//! 会話の要約を、使うときの共有の状態に合わせて選ぶこと（PIT-84）の結合テスト。
//!
//! モデルの代わりに、届いた要求の全文を覚える OpenAI 互換のエンドポイントを立て、回答と要約のそれぞれで
//! モデルへ何を送ったかを直接見る。共有の状態は、タプルを差し替えられる認可で作る。

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Mutex;

use super::compaction::{send, worker_config};
use super::*;

/// ツールの結果に入れる目印。
const RESULT: &str = "RESULT-MARK-77";
/// 要約を作った後の回答に足すツールの結果の目印（要約には写らないので、作業記録に載ったかが分かる）。
const LATER: &str = "LATER-MARK-88";
/// 相手がいる会話の作業記録で、結果の本文の代わりに置かれる文（の一部）。
const WITHHELD: &str = "共有の相手がいる会話では渡しません";
/// 要約の依頼を見分ける文（要約係の system の先頭）。
const SUMMARIZER: &str = "あなたは作業記録の要約係です";

/// スレッドのタプルを差し替えられる認可（権限の確認は全部通す）。
struct Tuples {
    /// 持ち主のほかに編集できる人がいるか。
    partner: AtomicBool,
    /// タプルの読み取りを失敗させるか。
    broken: AtomicBool,
    /// 0 でなければ、タプルをあと何回か読んだ後に共有する（入力を組む途中で状態が変わる場合）。
    share_after_reads: AtomicUsize,
}

impl Tuples {
    fn share(&self, on: bool) {
        self.partner.store(on, Ordering::SeqCst);
    }
}

#[async_trait]
impl AuthzClient for Tuples {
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
        o: &FgaObject,
        _r: Option<Relation>,
    ) -> Result<Vec<ReadTupleKey>, AuthzError> {
        if self.broken.load(Ordering::SeqCst) {
            return Err(AuthzError::InvalidModel("読めない".into()));
        }
        // 主体の書き方は本番と同じ口（`AuthContext::subject`）で作る。
        let tenant = o.as_str().split([':', '|']).nth(1).unwrap().to_string();
        let tuple = |who: &str, relation: &str| ReadTupleKey {
            user: person(&tenant, who).subject().as_str().to_string(),
            relation: relation.into(),
            object: o.as_str().to_string(),
        };
        let mut out = vec![tuple("alice", "owner")];
        if self.partner.load(Ordering::SeqCst) {
            out.push(tuple("bob", "editor"));
        }
        if self.share_after_reads.load(Ordering::SeqCst) > 0
            && self.share_after_reads.fetch_sub(1, Ordering::SeqCst) == 1
        {
            self.share(true);
        }
        Ok(out)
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

fn person(tenant: &str, id: &str) -> AuthContext {
    AuthContext::new(
        Principal {
            kind: authz::PrincipalKind::User,
            id: id.into(),
            email: None,
            groups: vec![],
            roles: vec![],
            tenant_id: Some(tenant.into()),
        },
        "acme".into(),
        authz::TenantId::parse(tenant).unwrap(),
    )
}

/// モデルの代わり。届いた要求の本文を覚える。
struct Model {
    seen: Mutex<Vec<String>>,
    /// 要約の依頼に返した要約の数（`SUMMARY-1` から順に付ける）。
    summaries: Mutex<usize>,
    /// 立っていれば、要約の依頼を受けてから返すまでの間に共有する。
    share_while_summarizing: AtomicBool,
    authz: Arc<Tuples>,
}

impl Model {
    /// 覚えた要求を取り出して空にする。
    fn take(&self) -> Vec<String> {
        std::mem::take(&mut *self.seen.lock().unwrap())
    }

    /// 要約の依頼には、依頼に目印があれば写した要約を、ほかには長い回答を返す。
    fn reply(&self, body: &str) -> String {
        self.seen.lock().unwrap().push(body.to_string());
        if !body.contains(SUMMARIZER) {
            return "長い回答の本文です。".repeat(200);
        }
        if self.share_while_summarizing.load(Ordering::SeqCst) {
            self.authz.share(true);
        }
        let mut n = self.summaries.lock().unwrap();
        *n += 1;
        let copied = if body.contains(RESULT) {
            RESULT
        } else {
            "なし"
        };
        format!("## 目標と制約\nSUMMARY-{n}: 利用者の依頼を続ける。\n\n## 確認済みの事実\n{copied}\n\n## 未完了の作業\nなし")
    }

    async fn serve(self: Arc<Self>) -> String {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            while let Ok((mut sock, _)) = listener.accept().await {
                let model = self.clone();
                tokio::spawn(async move {
                    let mut raw = Vec::new();
                    let body = loop {
                        let mut buf = [0u8; 16384];
                        let n = sock.read(&mut buf).await.unwrap();
                        assert!(n > 0, "要求が途中で切れた");
                        raw.extend_from_slice(&buf[..n]);
                        if let Some(body) = complete_body(&raw) {
                            break body;
                        }
                    };
                    let chunk = serde_json::json!({
                        "id": "x", "object": "chat.completion.chunk", "model": "m",
                        "choices": [{ "index": 0, "delta": { "content": model.reply(&body) },
                                      "finish_reason": "stop" }],
                        "usage": { "prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2 },
                    });
                    let out = format!("data: {chunk}\n\ndata: [DONE]\n\n");
                    let head = format!(
                        "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                        out.len()
                    );
                    sock.write_all(format!("{head}{out}").as_bytes())
                        .await
                        .unwrap();
                });
            }
        });
        format!("http://{addr}/v1")
    }
}

/// 届いた分が要求の終わりまで揃っていれば、本文を返す（`content-length` で見る）。
fn complete_body(raw: &[u8]) -> Option<String> {
    let at = raw.windows(4).position(|w| w == b"\r\n\r\n")? + 4;
    let head = String::from_utf8_lossy(&raw[..at]).to_ascii_lowercase();
    let len: usize = head
        .lines()
        .find_map(|l| l.strip_prefix("content-length:"))?
        .trim()
        .parse()
        .ok()?;
    (raw.len() >= at + len).then(|| String::from_utf8_lossy(&raw[at..at + len]).into_owned())
}

struct Env {
    pool: PgPool,
    _db: IsolatedDb,
    store: ChatStore,
    gateway: LlmGateway,
    model: Arc<Model>,
    authz: Arc<Tuples>,
    alice: AuthContext,
    bob: AuthContext,
    thread: uuid::Uuid,
}

impl Env {
    /// 共有していない会話を 1 つ作り、1 往復して、その回答にツールの結果（目印入り）を足す。
    async fn new(prefix: &str) -> Option<Self> {
        let (pool, db) = isolated_setup(prefix).await?;
        let tenant = format!("t-{}", uuid::Uuid::new_v4());
        let authz = Arc::new(Tuples {
            partner: AtomicBool::new(false),
            broken: AtomicBool::new(false),
            share_after_reads: AtomicUsize::new(0),
        });
        let model = Arc::new(Model {
            seen: Mutex::default(),
            summaries: Mutex::default(),
            share_while_summarizing: AtomicBool::new(false),
            authz: authz.clone(),
        });
        let gateway = rejecting_gateway(pool.clone(), model.clone().serve().await);
        let store = ChatStore::connect(pool.clone(), authz.clone(), None)
            .await
            .unwrap();
        ChatWorker::new(
            pool.clone(),
            store.clone(),
            test_deps(gateway.clone()),
            worker_config(),
        )
        .spawn(1);
        let alice = person(&tenant, "alice");
        let thread = store
            .create_thread(&alice, "t", false, None, None)
            .await
            .unwrap()
            .id;
        let env = Self {
            bob: person(&tenant, "bob"),
            pool,
            _db: db,
            store,
            gateway,
            model,
            authz,
            alice,
            thread,
        };
        env.say(&env.alice, "FIRST-ASK").await;
        env.add_result(RESULT).await;
        Some(env)
    }

    /// 最後の回答に、ツールの結果 `content` を足す。
    async fn add_result(&self, content: &str) {
        let updated = sqlx::query(
            "UPDATE message SET content = $3 || content \
             WHERE tenant_id = $2 AND id = (SELECT id FROM message \
               WHERE thread_id = $1 AND tenant_id = $2 AND role = 'assistant' \
               ORDER BY created_at DESC LIMIT 1)",
        )
        .bind(self.thread)
        .bind(self.alice.tenant_id())
        .bind(serde_json::json!([
            { "type": "tool_call", "id": "c1", "name": "data_query", "input": {} },
            { "type": "tool_result", "tool_call_id": "c1", "ok": true, "content": content },
        ]))
        .execute(&self.pool)
        .await
        .unwrap()
        .rows_affected();
        assert_eq!(updated, 1);
    }

    /// 発話して回答を待ち、その間にモデルへ送った要求を返す。
    async fn say(&self, who: &AuthContext, text: &str) -> String {
        self.model.take();
        send(&self.store, who, self.thread, text).await;
        self.model.take().join("\n")
    }

    /// 圧縮し、要約のモデルへ送った要求を返す。
    async fn compact(&self, who: &AuthContext) -> String {
        self.model.take();
        chat::compact::compact_thread(
            &self.store,
            &self.gateway,
            who,
            self.thread,
            Some("m".into()),
            None,
        )
        .await
        .expect("圧縮できる");
        let sent = self.model.take().join("\n");
        assert!(sent.contains(SUMMARIZER), "{sent}");
        sent
    }

    /// 保存した要約の印（古い順）。
    async fn marks(&self) -> Vec<Option<bool>> {
        sqlx::query_scalar(
            "SELECT includes_results FROM thread_compaction \
             WHERE tenant_id = $1 AND thread_id = $2 ORDER BY created_at",
        )
        .bind(self.alice.tenant_id())
        .bind(self.thread)
        .fetch_all(&self.pool)
        .await
        .unwrap()
    }

    /// 決まった本文の要約を、いまの会話の最後まで覆うものとして保存する。
    async fn save(&self, text: &str, includes_results: Option<bool>) {
        let msgs = self
            .store
            .get_messages(&self.alice, self.thread, None)
            .await
            .unwrap();
        self.store
            .save_compaction(
                &self.alice,
                self.thread,
                chat::store::NewCompaction {
                    through_message_id: msgs.last().unwrap().id,
                    summary: &format!(
                        "［これまでの作業の要約（文脈を空けるため自動で圧縮）］\n{text}"
                    ),
                    model: "m",
                    includes_results,
                },
                None,
            )
            .await
            .unwrap();
    }
}

/// 要約が使われ（`used`）、`unused` はどれも送られていないこと。
fn assert_sent(sent: &str, used: &[&str], unused: &[&str]) {
    for u in used {
        assert!(sent.contains(u), "「{u}」が無い: {sent}");
    }
    for u in unused {
        assert!(!sent.contains(u), "「{u}」がある: {sent}");
    }
}

/// 回答と再圧縮の両方で、要約を使うときの共有の状態に合わせて選ぶ。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn summary_follows_the_current_audience() {
    let Some(env) = Env::new("chat_compact_aud").await else {
        return;
    };
    // 共有していない会話: 結果を含めて要約し、次の回答で使う（これまでどおり）。
    let sent = env.compact(&env.alice).await;
    assert_sent(&sent, &["FIRST-ASK", RESULT], &[]);
    assert_eq!(env.marks().await, [Some(true)]);
    let sent = env.say(&env.alice, "PRIVATE-NEXT").await;
    assert_sent(&sent, &["SUMMARY-1", RESULT], &["長い回答の本文です。"]);

    // 相手がいる間は、全文で続ける。
    env.authz.share(true);
    let sent = env.say(&env.bob, "BOB-ASKS").await;
    assert_sent(
        &sent,
        &["FIRST-ASK", "長い回答の本文です。"],
        &["SUMMARY-1", RESULT],
    );
    let sent = env.say(&env.alice, "OWNER-ASKS").await;
    assert_sent(&sent, &["FIRST-ASK", "BOB-ASKS"], &["SUMMARY-1", RESULT]);

    // 相手がいなくなれば、同じ要約をまた使う。共有の状態を読めなければ使わない。
    env.authz.share(false);
    let sent = env.say(&env.alice, "PRIVATE-AGAIN").await;
    assert_sent(&sent, &["SUMMARY-1"], &[]);
    env.authz.broken.store(true, Ordering::SeqCst);
    let sent = env.say(&env.alice, "UNKNOWN-AUDIENCE").await;
    assert_sent(&sent, &["FIRST-ASK"], &["SUMMARY-1", RESULT]);
    env.authz.broken.store(false, Ordering::SeqCst);

    // 相手がいる会話の再圧縮は元の会話から作り、できた要約は相手がいても使う。
    env.authz.share(true);
    let sent = env.compact(&env.bob).await;
    assert_sent(&sent, &["FIRST-ASK", "BOB-ASKS"], &["SUMMARY-1", RESULT]);
    assert_eq!(env.marks().await, [Some(true), Some(false)]);
    let sent = env.say(&env.bob, "BOB-AGAIN").await;
    assert_sent(
        &sent,
        &["SUMMARY-2"],
        &["SUMMARY-1", RESULT, "長い回答の本文です。"],
    );
}

/// 印の無い要約は相手がいる会話では飛ばし、その前の使える要約を使う。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unmarked_summary_is_skipped_for_an_audience() {
    let Some(env) = Env::new("chat_compact_unmarked").await else {
        return;
    };
    env.save("OLDER-CLEAN", Some(false)).await;
    env.say(&env.alice, "SECOND-ASK").await;
    env.save("UNMARKED", None).await;

    let sent = env.say(&env.alice, "PRIVATE-NEXT").await;
    assert_sent(&sent, &["UNMARKED"], &["OLDER-CLEAN", "FIRST-ASK"]);
    env.authz.share(true);
    let sent = env.say(&env.bob, "BOB-ASKS").await;
    assert_sent(
        &sent,
        &["OLDER-CLEAN", "SECOND-ASK"],
        &["UNMARKED", "FIRST-ASK"],
    );
    let sent = env.compact(&env.bob).await;
    assert_sent(&sent, &["OLDER-CLEAN", "SECOND-ASK"], &["UNMARKED"]);
    assert_eq!(env.marks().await, [Some(false), None, Some(false)]);
}

/// 要約を作っている間に共有の状態が変わっても、使うときの状態で選ぶ。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn audience_change_while_summarizing_is_respected() {
    let Some(env) = Env::new("chat_compact_midway").await else {
        return;
    };
    env.model
        .share_while_summarizing
        .store(true, Ordering::SeqCst);
    env.compact(&env.alice).await;
    assert_eq!(env.marks().await, [Some(true)]);
    let sent = env.say(&env.bob, "BOB-ASKS").await;
    assert_sent(&sent, &["FIRST-ASK"], &["SUMMARY-1", RESULT]);
}

/// 1 つの入力では、要約の選択と作業記録に同じ共有の判定を使う（組む途中で状態が変わっても、片方だけを絞らない）。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn one_input_uses_one_audience_decision() {
    let Some(env) = Env::new("chat_compact_once").await else {
        return;
    };
    env.compact(&env.alice).await;
    env.say(&env.alice, "SECOND-ASK").await;
    env.add_result(LATER).await;

    // 最初の判定の直後に共有される: 回答の入力は、どちらも最初の判定に従う。
    env.authz.share_after_reads.store(1, Ordering::SeqCst);
    let sent = env.say(&env.alice, "THIRD-ASK").await;
    assert!(env.authz.partner.load(Ordering::SeqCst), "途中で共有された");
    assert_sent(&sent, &["SUMMARY-1", RESULT, LATER], &[WITHHELD]);
    // 次の入力では判定し直し、どちらも絞る。
    let sent = env.say(&env.alice, "FOURTH-ASK").await;
    assert_sent(
        &sent,
        &["FIRST-ASK", WITHHELD],
        &["SUMMARY-1", RESULT, LATER],
    );

    // 再圧縮も同じ。
    env.authz.share(false);
    env.authz.share_after_reads.store(1, Ordering::SeqCst);
    let sent = env.compact(&env.alice).await;
    assert!(env.authz.partner.load(Ordering::SeqCst), "途中で共有された");
    assert_sent(&sent, &["SUMMARY-1", RESULT, LATER], &[WITHHELD]);
    assert_eq!(env.marks().await, [Some(true), Some(true)]);
    let sent = env.say(&env.bob, "BOB-ASKS").await;
    assert_sent(
        &sent,
        &["FIRST-ASK"],
        &["SUMMARY-1", "SUMMARY-2", RESULT, LATER],
    );
}
