//! Langfuse（self-host）計装（best-effort）。計装の正本は Rust の gateway 層（#97）。
//!
//! LLM 呼び出しごとに Langfuse へ 1 generation（trace 配下）を送る。リクエストの trace_id
//! （OTel 有効時は OTel の trace_id、無効時は api が採番した同じ形式の値）を Langfuse trace id に
//! 使い、**監査ログ↔Langfuse（↔OTel）を同一 trace_id で突合**できるようにする。
//! 送信は best-effort（失敗は warn ログのみ・生成本体を止めない）。未設定なら no-op。
//! 送り先が応答しなくても生成の完了を止めないよう、1 回の送信（応答ボディの読み取りまで）に
//! 総期限 [`INGEST_TIMEOUT`] を掛ける（生成・会計の後に await されるため）。

use serde_json::{json, Value};
use shiki_http_trace::TracedSend;

use crate::config::LangfuseConfig;
use crate::model::Usage;

/// 1 回の ingestion 送信（接続〜応答ボディの読み取り）の総期限の既定値。
///
/// 生成・会計の完了は送信の await の後に確定するので、送り先が無応答だと生成枠が返らない。
/// 期限を過ぎたら warn を出して諦める（best-effort）。
pub const INGEST_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

/// Langfuse ingestion クライアント。
#[derive(Clone)]
pub struct LangfuseClient {
    http: reqwest::Client,
    base_url: String,
    public_key: String,
    secret_key: String,
    timeout: std::time::Duration,
}

/// 1 generation の計装ペイロード。
pub struct GenerationTrace<'a> {
    pub trace_id: &'a str,
    /// **この 1 回の呼び出しを一意に指す id**（会計の冪等キーを流用する）。
    ///
    /// Langfuse の ingestion は id で upsert する。trace_id から機械的に作ると、
    /// **同一リクエスト内の 2 回目以降が 1 回目を上書きして消える**
    /// （実測で 67 呼び出しのうち 22 件が失われていた）。冪等キーは
    /// 呼び出しごとに一意で、かつ再試行では同じ値になるので、
    /// 取りこぼしも重複も同時に防げる。
    pub generation_id: &'a str,
    pub name: &'a str,
    pub model: &'a str,
    pub provider: &'a str,
    pub input: &'a str,
    pub output: &'a str,
    pub usage: Usage,
    /// trace をユーザー別に集計するための主体 id。
    pub user_id: &'a str,
    /// **この呼び出しがリクエスト内の最初か。**
    /// trace の input は最初の 1 回だけ載せる（upsert なので、毎回送ると
    /// 最後の呼び出しの入力で上書きされ、ユーザーの質問が消える）。
    pub first_in_trace: bool,
    /// 呼び出しの開始時刻。未指定なら所要時間が 0 と表示される。
    pub started_at: Option<chrono::DateTime<chrono::Utc>>,
    /// 呼び出しの終了時刻。**会計より前に確定させたものを渡すこと**
    /// （ここで now() を取ると、会計 DB の待ち時間が所要時間に混ざる）。
    pub ended_at: chrono::DateTime<chrono::Utc>,
    /// tenant/user 別コスト可視化のためのメタ。
    pub metadata: Value,
}

/// 既存の trace に付ける印（タグ・数値スコア）。本文（input / output）は持たない。
///
/// 生成の計装（[`GenerationTrace`]）とは別に、回答が確定した後で送る。trace-create は id で
/// upsert されるので、id・tags・テナントの印以外のフィールドは送らない（質問・応答・名前を上書きしない）。
pub struct TraceAnnotation<'a> {
    pub trace_id: &'a str,
    /// この印だけが届いて trace が新しくできても、撤去で見つけられるように trace に付ける。
    pub tenant_id: &'a str,
    /// この印を一意に指す id（回答の message_id）。score とイベントの id に使い、再送で重複させない。
    pub annotation_id: &'a str,
    /// 固定の語彙のタグ（例 `rag:zero`）。
    pub tags: &'a [String],
    /// 数値スコア（名前, 値）。
    pub scores: &'a [(&'a str, f64)],
}

/// 送信・応答の読み取りの失敗を warn に出す。期限切れは [`LangfuseClient::ingest`] の総期限と同じ文言にする。
fn warn_send_error(e: &reqwest::Error) {
    if e.is_timeout() {
        tracing::warn!(error = %e, "langfuse ingestion timed out");
    } else {
        tracing::warn!(error = %e, "langfuse ingestion failed");
    }
}

/// ingestion の応答ボディ（`{"successes": [...], "errors": [{"id", "status", ...}]}`）から、
/// 登録に失敗したイベントの id とステータスを取り出す（形が違えば空）。
#[must_use]
pub fn failed_events(body: &Value) -> Vec<(String, u64)> {
    body.get("errors")
        .and_then(Value::as_array)
        .map(|errs| {
            errs.iter()
                .map(|e| {
                    (
                        e.get("id").and_then(Value::as_str).unwrap_or("").to_owned(),
                        e.get("status").and_then(Value::as_u64).unwrap_or(0),
                    )
                })
                .collect()
        })
        .unwrap_or_default()
}

/// trace の印の batch（[`LangfuseClient::annotate_trace`] が送るもの）。
#[must_use]
pub fn annotation_batch(a: &TraceAnnotation<'_>, timestamp: &str) -> Value {
    let mut batch = Vec::new();
    // タグが無ければ trace-create を送らない（空のタグで既存のタグを上書きしない）。
    if !a.tags.is_empty() {
        batch.push(json!({
            "id": format!("{}-tags", a.annotation_id),
            "type": "trace-create",
            "timestamp": timestamp,
            // id・tags と tenant_id だけ（metadata は併合されるので、他の項目を消さない・本文を増やさない）。
            "body": { "id": a.trace_id, "tags": a.tags, "metadata": { "tenant_id": a.tenant_id } },
        }));
    }
    for (name, value) in a.scores {
        batch.push(json!({
            "id": format!("{}-score-{name}", a.annotation_id),
            "type": "score-create",
            "timestamp": timestamp,
            "body": {
                "id": format!("{}-{name}", a.annotation_id),
                "traceId": a.trace_id,
                "name": name,
                "value": value,
                "dataType": "NUMERIC",
            },
        }));
    }
    json!({ "batch": batch })
}

impl LangfuseClient {
    /// 既存の trace に印（タグ・スコア）を付ける（best-effort・エラーは warn）。
    /// 戻り値は Langfuse が登録を拒んだイベントの id（207 の `errors`）。
    pub async fn annotate_trace(&self, a: TraceAnnotation<'_>) -> Vec<String> {
        if a.tags.is_empty() && a.scores.is_empty() {
            return Vec::new();
        }
        let now = chrono::Utc::now().to_rfc3339();
        self.ingest(&annotation_batch(&a, &now)).await
    }

    /// ingestion へ batch を送る（best-effort・エラーは warn）。登録に失敗したイベントの id を返す。
    ///
    /// Langfuse の ingestion は batch の一部だけが失敗しても 207 を返し、失敗はボディの `errors`
    /// にだけ載る。ステータスだけ見ると個別のタグ・スコアの登録失敗を見逃すため、ボディも読む。
    async fn ingest(&self, batch: &Value) -> Vec<String> {
        if let Ok(failed) = tokio::time::timeout(self.timeout, self.ingest_inner(batch)).await {
            failed
        } else {
            tracing::warn!(
                timeout_ms = u64::try_from(self.timeout.as_millis()).unwrap_or(u64::MAX),
                "langfuse ingestion timed out"
            );
            Vec::new()
        }
    }

    /// [`Self::ingest`] の本体（期限なし）。
    async fn ingest_inner(&self, batch: &Value) -> Vec<String> {
        let url = format!("{}/api/public/ingestion", self.base_url);
        let res = self
            .http
            .post(&url)
            .basic_auth(&self.public_key, Some(&self.secret_key))
            .json(batch)
            .send_traced()
            .await;
        match res {
            Ok(r) if r.status().is_success() => {
                // 応答ボディの読み取り中の期限切れ・切断も黙って捨てずに warn に出す（送信自体の失敗と同じ扱い）。
                let body: Value = match r.json().await {
                    Ok(v) => v,
                    Err(e) => {
                        warn_send_error(&e);
                        Value::Null
                    }
                };
                let failed = failed_events(&body);
                for (id, status) in &failed {
                    // 文言（message）は載せない（イベントの id とステータスだけ）。
                    tracing::warn!(event_id = %id, status = *status, "langfuse ingestion event rejected");
                }
                failed.into_iter().map(|(id, _)| id).collect()
            }
            Ok(r) => {
                tracing::warn!(status = %r.status(), "langfuse ingestion non-success");
                Vec::new()
            }
            Err(e) => {
                warn_send_error(&e);
                Vec::new()
            }
        }
    }

    pub fn new(http: reqwest::Client, cfg: &LangfuseConfig) -> Self {
        LangfuseClient {
            http,
            base_url: cfg.base_url.trim_end_matches('/').to_string(),
            public_key: cfg.public_key.clone(),
            secret_key: cfg.secret_key.clone(),
            timeout: INGEST_TIMEOUT,
        }
    }

    /// 1 回の送信の総期限を変える（既定は [`INGEST_TIMEOUT`]）。
    #[must_use]
    pub fn with_timeout(mut self, timeout: std::time::Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// 1 generation を trace 配下に送る（best-effort・非同期・エラーは warn）。
    pub async fn record_generation(&self, t: GenerationTrace<'_>) {
        let now = t.ended_at.to_rfc3339();

        // trace の body。**upsert なので「毎回送ってよいもの」と
        // 「最初だけ送るもの」を分ける。**
        //   output … 毎回送る（最後の呼び出し＝最終的な応答が残る）
        //   input  … 最初だけ（毎回送るとユーザーの質問が上書きで消える）
        let mut trace_body = json!({
            "id": t.trace_id,
            "name": t.name,
            "userId": t.user_id,
            "output": t.output,
            "metadata": t.metadata,
        });
        if t.first_in_trace {
            trace_body["input"] = json!(t.input);
        }

        let mut gen_body = json!({
            // **trace_id から作らない。** 作ると 1 trace に 1 件しか残らない。
            "id": t.generation_id,
            "traceId": t.trace_id,
            "name": t.name,
            "model": t.model,
            "input": t.input,
            "output": t.output,
            "endTime": now,
            "usage": {
                "input": t.usage.prompt_tokens,
                "output": t.usage.completion_tokens,
                "unit": "TOKENS",
            },
            // tenant_id は trace にもあるが、trace の登録だけが失敗しても撤去で見つけられるように両方に付ける。
            "metadata": { "provider": t.provider, "tenant_id": t.metadata.get("tenant_id") },
        });
        if let Some(started) = t.started_at {
            gen_body["startTime"] = json!(started.to_rfc3339());
        }

        // trace-create ＋ generation-create のバッチ。
        // **batch 要素の id はイベントの id で、body の id とは別物。**
        // 再送で重複しないよう、こちらも呼び出し単位で一意にする。
        let batch = json!({
            "batch": [
                {
                    "id": format!("{}-trace", t.generation_id),
                    "type": "trace-create",
                    "timestamp": now,
                    "body": trace_body,
                },
                {
                    "id": format!("{}-gen", t.generation_id),
                    "type": "generation-create",
                    "timestamp": now,
                    "body": gen_body,
                }
            ]
        });
        let _ = self.ingest(&batch).await;
    }
}
