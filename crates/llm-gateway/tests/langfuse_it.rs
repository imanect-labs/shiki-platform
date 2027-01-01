//! Langfuse ingestion クライアントの結線テスト（ローカル axum モック）。
//!
//! `/api/public/ingestion` へ送られる batch の JSON 形（trace-create ＋ generation-create）を
//! 実際に受信して検証する。207 応答を成功として扱い、best-effort 送信がエラーにならないことも確認。

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::sync::{Arc, Mutex};

use axum::extract::{Json, State};
use axum::http::StatusCode;
use axum::routing::post;
use axum::Router;
use serde_json::Value;

use llm_gateway::config::LangfuseConfig;
use llm_gateway::langfuse::{GenerationTrace, LangfuseClient, TraceAnnotation};
use llm_gateway::model::Usage;

/// **受信を全件ためる。** 1 件だけ保持する作りだと、
/// 「2 回目が 1 回目を上書きして消える」類の欠陥を検出できない。
type Captured = Arc<Mutex<Vec<Value>>>;

/// 受信した batch を捕捉し 207 を返すハンドラ。
async fn ingest(State(state): State<Captured>, Json(body): Json<Value>) -> StatusCode {
    state.lock().unwrap().push(body);
    StatusCode::MULTI_STATUS
}

/// モックサーバを立てて client を返す。
async fn spawn() -> (LangfuseClient, Captured) {
    let captured: Captured = Arc::new(Mutex::new(Vec::new()));
    let app = Router::new()
        .route("/api/public/ingestion", post(ingest))
        .with_state(captured.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    let cfg = LangfuseConfig {
        base_url: format!("http://{addr}"),
        public_key: "pk".into(),
        secret_key: "sk".into(),
    };
    (LangfuseClient::new(reqwest::Client::new(), &cfg), captured)
}

/// テスト用の既定値。差分だけ呼び出し側で上書きする。
fn trace(generation_id: &str, first: bool) -> GenerationTrace<'_> {
    GenerationTrace {
        trace_id: "trace-abc",
        generation_id,
        name: "chat.generation",
        model: "gpt-x",
        provider: "openai",
        input: "in",
        output: "out",
        usage: Usage {
            prompt_tokens: 11,
            completion_tokens: 22,
            ..Default::default()
        },
        user_id: "user-1",
        first_in_trace: first,
        started_at: Some(chrono::Utc::now() - chrono::Duration::seconds(3)),
        ended_at: chrono::Utc::now(),
        metadata: serde_json::json!({ "tenant_id": "t1" }),
    }
}

#[tokio::test]
async fn record_generation_sends_expected_batch_shape() {
    let (client, captured) = spawn().await;
    client.record_generation(trace("gen-1", true)).await;

    let all = captured.lock().unwrap().clone();
    assert_eq!(all.len(), 1);
    let batch = all[0]["batch"].as_array().expect("batch array");
    assert_eq!(batch.len(), 2);

    assert_eq!(batch[0]["type"], "trace-create");
    assert_eq!(batch[0]["body"]["id"], "trace-abc");
    assert_eq!(batch[0]["body"]["metadata"]["tenant_id"], "t1");
    // ユーザー別の集計に要る。metadata に入れるだけでは Langfuse が拾わない。
    assert_eq!(batch[0]["body"]["userId"], "user-1");
    // 一覧に出るのは trace 側。ここが無いと UI で input/output が空に見える。
    assert_eq!(batch[0]["body"]["input"], "in");
    assert_eq!(batch[0]["body"]["output"], "out");

    assert_eq!(batch[1]["type"], "generation-create");
    assert_eq!(batch[1]["body"]["id"], "gen-1");
    assert_eq!(batch[1]["body"]["traceId"], "trace-abc");
    assert_eq!(batch[1]["body"]["model"], "gpt-x");
    assert_eq!(batch[1]["body"]["usage"]["input"], 11);
    assert_eq!(batch[1]["body"]["usage"]["output"], 22);
    assert_eq!(batch[1]["body"]["metadata"]["provider"], "openai");
    // 所要時間。両方無いと UI が 0.00s と表示する。
    assert!(batch[1]["body"]["startTime"].is_string());
    assert!(batch[1]["body"]["endTime"].is_string());
}

/// **同一 trace の複数回の生成が、別々の observation として残ること。**
///
/// Langfuse の ingestion は id で upsert するので、generation の id を
/// trace_id から機械的に作ると 2 回目が 1 回目を上書きして消える。
/// 実環境で 67 呼び出しのうち 22 件が失われていた回帰。
#[tokio::test]
async fn generations_in_same_trace_do_not_overwrite_each_other() {
    let (client, captured) = spawn().await;
    client.record_generation(trace("gen-1", true)).await;
    client.record_generation(trace("gen-2", false)).await;

    let all = captured.lock().unwrap().clone();
    assert_eq!(all.len(), 2, "2 回ぶん送られること");

    let id1 = all[0]["batch"][1]["body"]["id"].clone();
    let id2 = all[1]["batch"][1]["body"]["id"].clone();
    assert_ne!(id1, id2, "generation の id が呼び出しごとに異なること");

    // trace 側は同じ id に集約される（別々の trace に分かれない）。
    assert_eq!(all[0]["batch"][0]["body"]["id"], "trace-abc");
    assert_eq!(all[1]["batch"][0]["body"]["id"], "trace-abc");

    // **2 回目は trace の input を送らない。** 送ると upsert で
    // ユーザーの最初の質問が上書きされて消える。
    assert_eq!(all[0]["batch"][0]["body"]["input"], "in");
    assert!(all[1]["batch"][0]["body"].get("input").is_none());
    // output は毎回送る（最後の応答が残るのが望ましい）。
    assert_eq!(all[1]["batch"][0]["body"]["output"], "out");
}

/// **会計より前に確定した終了時刻が使われること。**
///
/// ここで now() を取る実装だと、会計 DB が詰まった時にその待ち時間が
/// 生成の所要時間として記録されてしまう。
#[tokio::test]
async fn end_time_comes_from_caller_not_from_send_time() {
    let (client, captured) = spawn().await;
    let ended = chrono::Utc::now() - chrono::Duration::seconds(30);
    let mut t = trace("gen-1", true);
    t.ended_at = ended;
    client.record_generation(t).await;

    let all = captured.lock().unwrap().clone();
    assert_eq!(
        all[0]["batch"][1]["body"]["endTime"].as_str().unwrap(),
        ended.to_rfc3339(),
        "送信時刻ではなく呼び出し側が渡した終了時刻を使うこと"
    );
}

/// 印のテスト用。
fn annotation<'a>(
    trace_id: &'a str,
    id: &'a str,
    tags: &'a [String],
    scores: &'a [(&'a str, f64)],
) -> TraceAnnotation<'a> {
    TraceAnnotation {
        trace_id,
        tenant_id: "acme",
        annotation_id: id,
        tags,
        scores,
    }
}

/// JSON object のキー（並べ替え済み）。
fn keys(v: &Value) -> Vec<String> {
    let mut k: Vec<String> = v.as_object().unwrap().keys().cloned().collect();
    k.sort();
    k
}

/// **印は trace の id と tags、score の数値だけを送る。** 本文（input / output）・名前・
/// metadata を送らない（upsert で質問・応答を上書きせず、Langfuse に本文を増やさない）。
#[tokio::test]
async fn annotate_trace_sends_only_tags_and_numeric_scores() {
    let (client, captured) = spawn().await;
    let tags = vec!["rag:zero".to_owned(), "rag:reason:all_denied".to_owned()];
    client
        .annotate_trace(annotation(
            "trace-abc",
            "msg-1",
            &tags,
            &[("rag_outcome", 0.0)],
        ))
        .await;

    let all = captured.lock().unwrap().clone();
    assert_eq!(all.len(), 1);
    let batch = all[0]["batch"].as_array().unwrap();
    assert_eq!(batch.len(), 2);

    assert_eq!(batch[0]["type"], "trace-create");
    assert_eq!(batch[0]["id"], "msg-1-tags");
    // metadata はテナントの印だけ（印だけが届いて trace ができても、テナントの撤去で消せるようにする）。
    assert_eq!(keys(&batch[0]["body"]), vec!["id", "metadata", "tags"]);
    assert_eq!(
        batch[0]["body"]["metadata"],
        serde_json::json!({ "tenant_id": "acme" })
    );
    assert_eq!(batch[0]["body"]["id"], "trace-abc");
    assert_eq!(
        batch[0]["body"]["tags"],
        serde_json::json!(["rag:zero", "rag:reason:all_denied"])
    );

    assert_eq!(batch[1]["type"], "score-create");
    assert_eq!(
        keys(&batch[1]["body"]),
        vec!["dataType", "id", "name", "traceId", "value"]
    );
    assert_eq!(batch[1]["body"]["traceId"], "trace-abc");
    assert_eq!(batch[1]["body"]["name"], "rag_outcome");
    assert_eq!(batch[1]["body"]["value"], 0.0);
    assert_eq!(batch[1]["body"]["dataType"], "NUMERIC");
    // 同じ回答の再送は同じ score に upsert される（id が回答で決まる）。
    assert_eq!(batch[1]["body"]["id"], "msg-1-rag_outcome");
    // 本文を運ぶフィールドがどこにも無い。
    let text = all[0].to_string();
    for f in ["input", "output", "comment"] {
        assert!(
            !text.contains(&format!("\"{f}\"")),
            "{f} を送らないこと: {text}"
        );
    }
}

/// タグが無い（hit の）回答は trace-create を送らない（空のタグで既存のタグを上書きしない）。
#[tokio::test]
async fn annotate_trace_without_tags_sends_only_the_score() {
    let (client, captured) = spawn().await;
    client
        .annotate_trace(annotation(
            "trace-abc",
            "msg-2",
            &[],
            &[("rag_outcome", 1.0)],
        ))
        .await;
    let all = captured.lock().unwrap().clone();
    let batch = all[0]["batch"].as_array().unwrap();
    assert_eq!(batch.len(), 1);
    assert_eq!(batch[0]["type"], "score-create");

    // 何も付けない印は送らない。
    client
        .annotate_trace(annotation("trace-abc", "msg-3", &[], &[]))
        .await;
    assert_eq!(captured.lock().unwrap().len(), 1);
}

/// **207 のボディの `errors` を読む。** 一部のイベント（例えばスコア）だけが拒まれても 207 が
/// 返るので、ステータスだけでは見逃す。拒まれたイベントの id が返ること。
#[tokio::test]
async fn annotate_trace_reports_events_rejected_inside_a_207() {
    async fn partial(Json(body): Json<Value>) -> (StatusCode, Json<Value>) {
        let score_id = body["batch"][1]["id"].clone();
        (
            StatusCode::MULTI_STATUS,
            Json(serde_json::json!({
                "successes": [{ "id": body["batch"][0]["id"], "status": 201 }],
                "errors": [{ "id": score_id, "status": 400, "message": "invalid" }],
            })),
        )
    }
    let app = Router::new().route("/api/public/ingestion", post(partial));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    let client = LangfuseClient::new(
        reqwest::Client::new(),
        &LangfuseConfig {
            base_url: format!("http://{addr}"),
            public_key: "pk".into(),
            secret_key: "sk".into(),
        },
    );
    let tags = vec!["rag:zero".to_owned()];
    let failed = client
        .annotate_trace(annotation(
            "trace-abc",
            "msg-9",
            &tags,
            &[("rag_outcome", 0.0)],
        ))
        .await;
    assert_eq!(failed, vec!["msg-9-score-rag_outcome".to_owned()]);

    // 全件成功（errors が空）・ボディが JSON でない 207 は失敗なし。
    let (ok_client, _) = spawn().await;
    assert!(ok_client
        .annotate_trace(annotation("trace-abc", "msg-10", &tags, &[]))
        .await
        .is_empty());
}

#[test]
fn failed_events_reads_ids_and_statuses() {
    use llm_gateway::langfuse::failed_events;
    let body = serde_json::json!({
        "successes": [{ "id": "a", "status": 201 }],
        "errors": [{ "id": "b", "status": 400 }, { "id": "c", "status": 500 }],
    });
    assert_eq!(
        failed_events(&body),
        vec![("b".to_owned(), 400), ("c".to_owned(), 500)]
    );
    assert!(failed_events(&serde_json::json!({ "successes": [] })).is_empty());
    assert!(failed_events(&Value::Null).is_empty());
}

/// 接続を 1 件受けて要求を読み、`partial_body` なら応答ヘッダと本文の一部だけ返して止まるスタブ。
/// 返す値は「要求を受け取った」「部分応答を送った」の印（呼び出しごとに 1 つ立てる）。
async fn stalling_endpoint(
    partial_body: bool,
) -> (
    String,
    tokio::sync::oneshot::Receiver<()>,
    tokio::sync::oneshot::Receiver<()>,
) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (got_req, got_req_rx) = tokio::sync::oneshot::channel();
    let (sent_partial, sent_partial_rx) = tokio::sync::oneshot::channel();
    tokio::spawn(async move {
        let (mut sock, _) = listener.accept().await.unwrap();
        // 要求ヘッダの終わりまで読む（本文は小さいので同じ読み取りで届くことが多いが、要らない）。
        let mut req = Vec::new();
        let mut buf = [0u8; 4096];
        while !req.windows(4).any(|w| w == b"\r\n\r\n") {
            let n = sock.read(&mut buf).await.unwrap();
            assert!(n > 0, "要求ヘッダの前に切断された");
            req.extend_from_slice(&buf[..n]);
        }
        assert!(req.starts_with(b"POST /api/public/ingestion "));
        let _ = got_req.send(());
        if partial_body {
            sock.write_all(
                b"HTTP/1.1 207 Multi-Status\r\ncontent-type: application/json\r\ncontent-length: 100\r\n\r\n{\"succ",
            )
            .await
            .unwrap();
            sock.flush().await.unwrap();
            let _ = sent_partial.send(());
        }
        tokio::time::sleep(std::time::Duration::from_mins(1)).await;
        drop(sock);
    });
    (format!("http://{addr}"), got_req_rx, sent_partial_rx)
}

/// warn 以上のイベントの message を集めるレイヤ。
#[derive(Clone, Default)]
struct Warnings(Arc<Mutex<Vec<String>>>);

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for Warnings {
    fn on_event(&self, event: &tracing::Event<'_>, _: tracing_subscriber::layer::Context<'_, S>) {
        struct V(String);
        impl tracing::field::Visit for V {
            fn record_debug(&mut self, f: &tracing::field::Field, v: &dyn std::fmt::Debug) {
                if f.name() == "message" {
                    self.0 = format!("{v:?}");
                }
            }
        }
        if *event.metadata().level() <= tracing::Level::WARN {
            let mut v = V(String::new());
            event.record(&mut v);
            self.0.lock().unwrap().push(v.0);
        }
    }
}

/// 送り先が接続を受けたまま応答しない（ヘッダを返さない・本文の途中で止まる）ときも、生成記録・注釈の
/// 送信は期限で打ち切られて戻り（生成・会計の完了を止めない）、期限切れを warn に出す。
///
/// 期限は本番と同じ二重（reqwest の総期限 ＋ `ingest` の総期限）。どちらが先に切れても同じ扱いになることを、
/// reqwest 側が先（`reqwest_first`）と `ingest` 側が先の両方で確かめる。呼び出しごとにスタブを立て、
/// 要求が届いたこと・本文の途中まで返したことを確かめてから期限切れを見る（即座の失敗で通らないように）。
#[tokio::test]
async fn ingest_gives_up_when_endpoint_stalls() {
    use std::time::Duration;
    use tracing_subscriber::layer::SubscriberExt;

    let warnings = Warnings::default();
    let _guard =
        tracing::subscriber::set_default(tracing_subscriber::registry().with(warnings.clone()));

    for reqwest_first in [false, true] {
        for partial_body in [false, true] {
            for call in ["record_generation", "annotate_trace"] {
                let (base_url, got_req, sent_partial) = stalling_endpoint(partial_body).await;
                let cfg = LangfuseConfig {
                    base_url,
                    public_key: "pk".into(),
                    secret_key: "sk".into(),
                };
                let (http, ingest_timeout) = if reqwest_first {
                    // ループバックのスタブに直接届くよう、環境のプロキシ設定は使わない。
                    let http = reqwest::Client::builder()
                        .no_proxy()
                        .timeout(Duration::from_millis(200))
                        .build()
                        .unwrap();
                    (http, Duration::from_secs(3))
                } else {
                    (
                        reqwest::Client::builder().no_proxy().build().unwrap(),
                        Duration::from_millis(200),
                    )
                };
                let client = LangfuseClient::new(http, &cfg).with_timeout(ingest_timeout);
                warnings.0.lock().unwrap().clear();

                let tags = vec!["rag:zero".to_string()];
                let started = std::time::Instant::now();
                let send = async {
                    if call == "record_generation" {
                        client.record_generation(trace("gen-stall", true)).await;
                    } else {
                        let rejected = client
                            .annotate_trace(TraceAnnotation {
                                trace_id: "trace-abc",
                                tenant_id: "acme",
                                annotation_id: "msg-stall",
                                tags: &tags,
                                scores: &[],
                            })
                            .await;
                        assert!(rejected.is_empty());
                    }
                };
                tokio::time::timeout(Duration::from_secs(5), send)
                    .await
                    .expect("期限で打ち切られて戻る");
                let elapsed = started.elapsed();
                let case =
                    format!("{call} partial_body={partial_body} reqwest_first={reqwest_first}");

                // 印の待ちにも期限を掛ける（要求がスタブに届かないときもテストを止めずに落とす）。
                tokio::time::timeout(Duration::from_secs(2), got_req)
                    .await
                    .unwrap_or_else(|_| panic!("{case}: 要求が期限内に届かない"))
                    .unwrap_or_else(|_| panic!("{case}: 要求が届いていない"));
                if partial_body {
                    tokio::time::timeout(Duration::from_secs(2), sent_partial)
                        .await
                        .unwrap_or_else(|_| panic!("{case}: 部分応答を期限内に送れない"))
                        .unwrap_or_else(|_| panic!("{case}: 部分応答を送れていない"));
                }
                assert!(
                    elapsed >= Duration::from_millis(150) && elapsed < Duration::from_secs(2),
                    "{case}: 期限で戻っていない（{elapsed:?}）"
                );
                let warned = warnings.0.lock().unwrap().clone();
                assert!(
                    warned.iter().any(|m| m == "langfuse ingestion timed out"),
                    "{case}: 期限切れの warn が無い: {warned:?}"
                );
            }
        }
    }
}
