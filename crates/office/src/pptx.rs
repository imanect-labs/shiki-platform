//! 見本の pptx の枠に中身を入れて、新しい pptx を作る（design §4.8）。
//!
//! 見本と絵を StorageService から**発話ユーザーの権限で**読み、ingestion-worker の `/pptx/template/*` に渡し、
//! できた bytes を StorageService へ新しいファイルとして保存する。worker はストレージも資料も読まない。
//! Collabora は使わない（無い環境でも作れる）。見本も、前に作ったファイルも書き換えない。

use std::sync::Arc;
use std::time::Duration;

use authz::AuthContext;
use base64::Engine as _;
use serde::{Deserialize, Serialize};
use shiki_http_trace::TracedSend;
use storage::{Node, OnNameTaken, StorageError, StorageService};
use tokio::sync::{Semaphore, SemaphorePermit};
use uuid::Uuid;

/// PowerPoint（.pptx）の content_type。
pub const PPTX_CONTENT_TYPE: &str =
    "application/vnd.openxmlformats-officedocument.presentationml.presentation";

/// 見本の大きさの上限（worker の `max_edit_bytes` 以下にする）。
const MAX_TEMPLATE_BYTES: i64 = 20 * 1024 * 1024;
/// 絵 1 枚の大きさの上限。
const MAX_PICTURE_BYTES: i64 = 10 * 1024 * 1024;
/// 絵の合計の上限（できたファイルの上限＝worker の `max_edit_bytes` と同じ。これより多くは入らない）。
const MAX_PICTURES_TOTAL: i64 = 20 * 1024 * 1024;
/// worker へ同時に送る数（worker の `max_concurrent_templates` の既定と同じ）。
const PARALLEL: usize = 4;
/// ほかのサーバーの分で worker がふさがっていたときに、送る回数の上限（最初の 1 回を含む）。
const MAX_SENDS: u32 = 3;
/// 止められたかを見る間隔。
const STOP_POLL: Duration = Duration::from_secs(1);

/// worker を待つ時間の上限。順番を待つ時間と、1 回の処理の時間は分けて数える。
#[derive(Debug, Clone, Copy)]
pub struct WorkerLimits {
    pub wait: Duration,
    pub work: Duration,
}

impl Default for WorkerLimits {
    fn default() -> Self {
        WorkerLimits {
            wait: Duration::from_mins(1),
            work: Duration::from_mins(1),
        }
    }
}

/// [`PptxError::Worker`] の種別のうち、止まっているのではなく混んでいるもの。
pub const WORKER_BUSY: &str = "busy";

/// 失敗。**見られないものと無いものは区別しない**（[`PptxError::NotFound`]）。
#[derive(Debug, thiserror::Error)]
pub enum PptxError {
    #[error("対象が見つかりません")]
    NotFound,
    /// 見本として受け取れない（理由は PowerPoint で直す人向けの言葉）。
    #[error("{0}")]
    Refused(String),
    /// worker につながらない・応答がおかしい。中身は種別だけ（文言には文書の中身が混ざりうるので持たない）。
    #[error("pptx を作るサービスのエラー: {0}")]
    Worker(&'static str),
    /// 利用者が生成を止めた。
    #[error("生成が止められました")]
    Stopped,
    /// 止められたかを確かめられなかった（止められたものを保存しないよう、作らない）。
    #[error("生成が止められたかを確かめられません")]
    StopUnknown,
    #[error(transparent)]
    Storage(StorageError),
}

impl From<StorageError> for PptxError {
    fn from(e: StorageError) -> Self {
        match e {
            StorageError::NotFound | StorageError::Forbidden => PptxError::NotFound,
            other => PptxError::Storage(other),
        }
    }
}

/// 見本を読んだ結果（worker の応答そのまま）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TemplateInfo {
    pub width_mm: u32,
    pub height_mm: u32,
    pub total_pages: u32,
    pub pages: Vec<TemplatePage>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TemplatePage {
    pub page: u32,
    /// 発表者ノート（そのページの使い方）。
    pub usage: String,
    pub slots: Vec<TemplateSlot>,
    /// 必要な値（`{{名前}}`）。
    pub values: Vec<TemplateValue>,
    pub problems: Vec<TemplateProblem>,
}

/// `{{名前}}` と、それが入る文（「全{{件数}}件」など）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TemplateValue {
    pub name: String,
    /// いくつもの所に入るなら「 ／ 」でつながっている。
    pub used_in: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TemplateSlot {
    pub name: String,
    /// `text` / `table` / `picture`。
    pub kind: String,
    pub description: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_chars: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub columns: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_rows: Option<u32>,
}

/// 見本の誤り。`blocking` が付いたページは、直すまで作れない。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TemplateProblem {
    pub page: u32,
    pub shape: String,
    pub code: String,
    pub message: String,
    pub blocking: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SlotText {
    pub slot: String,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SlotTable {
    pub slot: String,
    pub columns: Vec<String>,
    pub rows: Vec<Vec<String>>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NamedValue {
    pub name: String,
    pub value: String,
    /// 値を入れた後の文（入る箇所ごと。確かめた結果で返る。渡すときは空でよい）。
    #[serde(default)]
    pub shown: Vec<String>,
}

/// 枠に入れる絵（ドライブの画像）。
#[derive(Debug, Clone, PartialEq)]
pub struct SlotPicture {
    pub slot: String,
    pub node_id: Uuid,
    pub alt: String,
}

/// 枠に入れる中身。
#[derive(Debug, Clone, PartialEq, Default)]
pub struct PptxContent {
    pub page: i64,
    pub texts: Vec<SlotText>,
    pub tables: Vec<SlotTable>,
    pub values: Vec<NamedValue>,
    pub pictures: Vec<SlotPicture>,
}

/// 確かめた結果。`problems` が空なら入る。
#[derive(Debug, Clone, PartialEq)]
pub struct PptxCheck {
    /// 入らない理由（`{slot, code, message, now_chars, max_chars, …}`）。
    pub problems: Vec<serde_json::Value>,
    pub notes: Vec<String>,
    /// 実際にファイルへ入る形に整えた中身（制御文字などを除いた後）。
    pub content: PptxContent,
    pub sources: PptxSources,
}

/// 確かめたときに使ったもの。作るときに同じ中身かを見比べる。
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct PptxSources {
    pub template_name: String,
    pub template_sha256: String,
    /// 絵の名前とハッシュ（`PptxContent::pictures` と同じ並び）。
    pub pictures: Vec<PictureSource>,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct PictureSource {
    pub name: String,
    pub sha256: String,
}

#[derive(Serialize)]
struct FillRequest<'a> {
    tenant_id: &'a str,
    data_base64: String,
    page: i64,
    texts: &'a [SlotText],
    tables: &'a [SlotTable],
    values: &'a [NamedValue],
    pictures: Vec<FillPicture<'a>>,
    output: bool,
}

#[derive(Serialize)]
struct FillPicture<'a> {
    slot: &'a str,
    data_base64: String,
    alt: &'a str,
}

#[derive(Deserialize)]
struct FillResponse {
    problems: Vec<serde_json::Value>,
    notes: Vec<String>,
    texts: Vec<SlotText>,
    tables: Vec<SlotTable>,
    values: Vec<NamedValue>,
    alts: Vec<String>,
    /// できる（できた）ファイルの大きさ。
    size_bytes: i64,
    data_base64: Option<String>,
}

/// 冪等な保存が返す結果の要約。
#[derive(Deserialize)]
struct SavedFile {
    id: Uuid,
    name: String,
    version: i64,
}

/// worker の 422（`{"detail": {"error", "detail"}}`）。
#[derive(Deserialize)]
struct Refusal {
    detail: RefusalDetail,
}

#[derive(Deserialize)]
struct RefusalDetail {
    detail: String,
}

/// 利用者が生成を止めたか。**いまの記録**を答える（間を置いて届く写しではなく）。
#[async_trait::async_trait]
pub trait StopSignal: Send + Sync {
    /// 確かめられなければ `None`（保存の前は、止められていないと言えるときだけ進む）。
    async fn requested(&self) -> Option<bool>;
}

/// 作るファイル。確かめた中身（[`PptxCheck`]）と、どこに何という名前で作るか。
#[derive(Clone, Copy)]
pub struct PptxCreate<'a> {
    pub template_id: Uuid,
    pub content: &'a PptxContent,
    /// 確かめたときに使ったもの。見本か絵がこれから変わっていたら作らない。
    pub expected: &'a PptxSources,
    /// 値と表を引いた資料。見本と絵と同じく、保存の直前に見られることを確かめる。
    pub data: Option<Uuid>,
    pub parent_id: Option<Uuid>,
    pub name: &'a str,
    /// 同じ作成をやり直したときに、2 つ目を作らずに前の結果を返すための印。
    pub operation: &'a str,
    /// 止められたら、保存の前ならやめる。
    pub stop: &'a dyn StopSignal,
}

/// できたファイル。
#[derive(Debug, Clone, PartialEq)]
pub struct PptxCreated {
    pub id: Uuid,
    pub name: String,
    pub version: i64,
    pub notes: Vec<String>,
}

/// 見本を読む・確かめる・作る。
pub struct PptxComposer {
    http: reqwest::Client,
    worker_base_url: String,
    storage: Arc<StorageService>,
    turns: Semaphore,
    limits: WorkerLimits,
}

impl PptxComposer {
    /// `http` には worker の共有トークンを載せておく。
    pub fn new(http: reqwest::Client, worker_base_url: &str, storage: Arc<StorageService>) -> Self {
        PptxComposer {
            http,
            worker_base_url: worker_base_url.trim_end_matches('/').to_string(),
            storage,
            turns: Semaphore::new(PARALLEL),
            limits: WorkerLimits::default(),
        }
    }

    /// 待つ時間の上限を変える（既定は [`WorkerLimits::default`]）。
    #[must_use]
    pub fn with_limits(mut self, limits: WorkerLimits) -> Self {
        self.limits = limits;
        self
    }

    /// 見本を読む（viewer）。
    pub async fn read(
        &self,
        ctx: &AuthContext,
        template_id: Uuid,
        trace_id: Option<&str>,
    ) -> Result<(String, TemplateInfo), PptxError> {
        let _turn = self.turn().await?;
        let (node, bytes) = self.template(ctx, template_id, trace_id).await?;
        let body = serde_json::json!({
            "tenant_id": ctx.tenant_id(),
            "data_base64": encode(&bytes),
        });
        Ok((node.name, self.post("read", &body, None).await?))
    }

    /// 保存先に作れるかを確かめる（承認の前に断るため。保存のときにも StorageService が確かめる）。
    pub async fn authorize_parent(
        &self,
        ctx: &AuthContext,
        parent_id: Option<Uuid>,
        trace_id: Option<&str>,
    ) -> Result<(), PptxError> {
        Ok(self
            .storage
            .authorize_create(ctx, parent_id, trace_id)
            .await?)
    }

    /// 資料を今も見られるかを確かめ、名前を返す。
    pub async fn readable(
        &self,
        ctx: &AuthContext,
        node_id: Uuid,
        trace_id: Option<&str>,
    ) -> Result<String, PptxError> {
        Ok(self
            .storage
            .get_metadata(ctx, node_id, trace_id)
            .await?
            .name)
    }

    /// 枠に入るかを確かめる。ファイルは作らない。
    pub async fn check(
        &self,
        ctx: &AuthContext,
        template_id: Uuid,
        content: &PptxContent,
        trace_id: Option<&str>,
    ) -> Result<PptxCheck, PptxError> {
        let (sources, filled) = self.fill(ctx, template_id, content, None, trace_id).await?;
        let mut problems = filled.problems;
        // worker の上限に収まっていても、この環境の保存の上限を超えるなら、承認の前に断る。
        let limit = self.storage.max_upload_size();
        if problems.is_empty() && filled.size_bytes > limit {
            problems.push(serde_json::json!({
                "slot": "",
                "code": "too_large",
                "message": format!(
                    "できるファイルが、保存できる大きさ（{} MB）を超えます。渡す絵を減らすか、小さい画像に替えてください。",
                    limit / (1024 * 1024)
                ),
            }));
        }
        let mut pictures = content.pictures.clone();
        for (picture, alt) in pictures.iter_mut().zip(filled.alts) {
            picture.alt = alt;
        }
        Ok(PptxCheck {
            problems,
            notes: filled.notes,
            content: PptxContent {
                page: content.page,
                texts: filled.texts,
                tables: filled.tables,
                values: filled.values,
                pictures,
            },
            sources,
        })
    }

    /// 作って保存する。
    pub async fn create(
        &self,
        ctx: &AuthContext,
        request: PptxCreate<'_>,
        trace_id: Option<&str>,
    ) -> Result<PptxCreated, PptxError> {
        let digest = storage::content_address::sha256_hex(request.operation.as_bytes());
        let key = format!("pptx-create:{digest}");
        // 保存した後、会話の記録の前に落ちた回のやり直し（2 つ目を作らない）。
        if let Some(node) = self
            .storage
            .replay_internal_file_write(ctx, &key, &digest, trace_id)
            .await?
        {
            return Ok(PptxCreated {
                id: node.id,
                name: node.name,
                version: node.version,
                notes: Vec::new(),
            });
        }
        // 保存の前までは、止められたらすぐやめる（何も残っていない）。保存は途中で切らずに最後まで行う。
        let built = tokio::select! {
            biased;
            () = stopped(request.stop) => return Err(PptxError::Stopped),
            built = self.build(ctx, request, trace_id) => built?,
        };
        match request.stop.requested().await {
            Some(false) => {}
            Some(true) => return Err(PptxError::Stopped),
            None => return Err(PptxError::StopUnknown),
        }
        let (bytes, notes) = built;
        let saved = self
            .storage
            .write_file_internal_idempotent(
                ctx,
                request.parent_id,
                request.name,
                &bytes,
                PPTX_CONTENT_TYPE,
                OnNameTaken::AddNumber,
                &key,
                &digest,
                trace_id,
            )
            .await?;
        let saved: SavedFile = serde_json::from_value(saved)
            .map_err(|e| PptxError::Storage(StorageError::Integrity(e.to_string())))?;
        Ok(PptxCreated {
            id: saved.id,
            name: saved.name,
            version: saved.version,
            notes,
        })
    }

    /// worker に作らせ、保存してよいかを確かめる（まだ保存しない）。
    async fn build(
        &self,
        ctx: &AuthContext,
        request: PptxCreate<'_>,
        trace_id: Option<&str>,
    ) -> Result<(Vec<u8>, Vec<String>), PptxError> {
        let PptxCreate {
            template_id,
            content,
            ..
        } = request;
        let (sources, filled) = self
            .fill(ctx, template_id, content, Some(request.stop), trace_id)
            .await?;
        if sources != *request.expected {
            return Err(PptxError::Refused(
                "確かめた後に、見本か絵が変わりました。もう一度作り直してください。".into(),
            ));
        }
        if let Some(problem) = filled.problems.first() {
            return Err(PptxError::Refused(
                problem["message"].as_str().unwrap_or_default().to_string(),
            ));
        }
        let bytes = filled
            .data_base64
            .and_then(|raw| {
                base64::engine::general_purpose::STANDARD
                    .decode(raw.as_bytes())
                    .ok()
            })
            .filter(|bytes| bytes.starts_with(b"PK"))
            .ok_or_else(|| PptxError::Worker("no_output"))?;
        // worker が作っている間に共有が外れたものを、ファイルに残さない（保存先は保存のときに確かめる）。
        let used = std::iter::once(template_id)
            .chain(request.data)
            .chain(content.pictures.iter().map(|p| p.node_id));
        for id in used {
            self.readable(ctx, id, trace_id).await?;
        }
        Ok((bytes, filled.notes))
    }

    async fn template(
        &self,
        ctx: &AuthContext,
        template_id: Uuid,
        trace_id: Option<&str>,
    ) -> Result<(Node, Vec<u8>), PptxError> {
        self.storage
            .read_file_internal_bounded(ctx, template_id, MAX_TEMPLATE_BYTES, trace_id)
            .await
            .map_err(|e| too_large(e, "見本のファイルが大きすぎます（最大 20 MB）。"))
    }

    async fn fill(
        &self,
        ctx: &AuthContext,
        template_id: Uuid,
        content: &PptxContent,
        creating: Option<&dyn StopSignal>,
        trace_id: Option<&str>,
    ) -> Result<(PptxSources, FillResponse), PptxError> {
        // 見本と絵を読む前に順番を取る（待っている要求が、大きな中身を抱えたままにならない）。
        let _turn = self.turn().await?;
        let (node, template) = self.template(ctx, template_id, trace_id).await?;
        let mut sources = PptxSources {
            template_name: node.name,
            template_sha256: storage::content_address::sha256_hex(&template),
            pictures: Vec::with_capacity(content.pictures.len()),
        };
        let mut pictures = Vec::with_capacity(content.pictures.len());
        let mut left = MAX_PICTURES_TOTAL;
        for picture in &content.pictures {
            // 大きすぎる絵で紙全体を失敗にしない。空の中身を渡すと、worker が見本の絵のまま残して知らせる。
            // 合計の残りに入らない絵も、同じ扱いにする（権限は確かめる）。
            let (name, bytes) = self
                .picture(ctx, picture.node_id, left.min(MAX_PICTURE_BYTES), trace_id)
                .await?;
            left -= i64::try_from(bytes.len()).unwrap_or(left);
            sources.pictures.push(PictureSource {
                name,
                sha256: storage::content_address::sha256_hex(&bytes),
            });
            pictures.push(FillPicture {
                slot: &picture.slot,
                data_base64: encode(&bytes),
                alt: &picture.alt,
            });
        }
        let body = FillRequest {
            tenant_id: ctx.tenant_id(),
            data_base64: encode(&template),
            page: content.page,
            texts: &content.texts,
            tables: &content.tables,
            values: &content.values,
            pictures,
            output: creating.is_some(),
        };
        Ok((sources, self.post("fill", &body, creating).await?))
    }

    /// 絵を読む（viewer）。`limit` より大きいものは空にする。
    async fn picture(
        &self,
        ctx: &AuthContext,
        node_id: Uuid,
        limit: i64,
        trace_id: Option<&str>,
    ) -> Result<(String, Vec<u8>), PptxError> {
        match self
            .storage
            .read_file_internal_bounded(ctx, node_id, limit, trace_id)
            .await
        {
            Ok((node, bytes)) => Ok((node.name, bytes)),
            Err(StorageError::Invalid(_)) => {
                Ok((self.readable(ctx, node_id, trace_id).await?, Vec::new()))
            }
            Err(e) => Err(e.into()),
        }
    }

    /// このサーバーの中で、worker へ送る順番を待つ。持っている間は 1 つ分をふさぐ。
    async fn turn(&self) -> Result<SemaphorePermit<'_>, PptxError> {
        match tokio::time::timeout(self.limits.wait, self.turns.acquire()).await {
            Ok(Ok(turn)) => Ok(turn),
            _ => Err(PptxError::Worker(WORKER_BUSY)),
        }
    }

    /// worker を呼ぶ（順番は [`Self::turn`] で取っておく）。ほかのサーバーの分で worker がふさがっていたときだけ、間を空けて決まった回数まで送り直す
    /// （上限の 503 は処理を始める前に返り、worker は何も保存しないので、重ねて送っても害が無い）。
    /// 送り直す前に、止められていないかを `stop` で確かめる。
    async fn post<B: Serialize + Sync, R: serde::de::DeserializeOwned>(
        &self,
        path: &str,
        body: &B,
        stop: Option<&dyn StopSignal>,
    ) -> Result<R, PptxError> {
        let mut busy = 0;
        let resp = loop {
            let resp = self
                .http
                .post(format!("{}/pptx/template/{path}", self.worker_base_url))
                .timeout(self.limits.work)
                .json(body)
                .send_traced()
                .await
                .map_err(|e| call_failed(&e, busy > 0))?;
            // 混んでいるときの 503 だけが `Retry-After` を持つ。
            let Some(wait) = retry_after(&resp) else {
                break resp;
            };
            busy += 1;
            if busy == MAX_SENDS {
                return Err(PptxError::Worker(WORKER_BUSY));
            }
            tokio::time::sleep(wait * busy).await;
            if let Some(stop) = stop {
                if stop.requested().await == Some(true) {
                    return Err(PptxError::Stopped);
                }
            }
        };
        let status = resp.status();
        if status == reqwest::StatusCode::UNPROCESSABLE_ENTITY {
            // 要求の形そのものの誤り（FastAPI の検証）は `detail` が配列で、ここには読めない。
            let reason = resp.json::<Refusal>().await.map_or_else(
                |_| "渡された中身が多すぎるか、長すぎます。減らしてください。".to_string(),
                |r| r.detail.detail,
            );
            return Err(PptxError::Refused(reason));
        }
        if !status.is_success() {
            return Err(PptxError::Worker(if status.is_server_error() {
                "server_error"
            } else {
                "rejected"
            }));
        }
        resp.json().await.map_err(|e| call_failed(&e, busy > 0))
    }
}

/// 混んでいるという返事なら、待つ時間。
fn retry_after(resp: &reqwest::Response) -> Option<Duration> {
    if resp.status() != reqwest::StatusCode::SERVICE_UNAVAILABLE {
        return None;
    }
    let value = resp.headers().get(reqwest::header::RETRY_AFTER)?;
    let seconds: u64 = value.to_str().ok()?.parse().ok()?;
    Some(Duration::from_secs(seconds.clamp(1, 10)))
}

/// 送受信の失敗の種別。混んでいた後の時間切れは、止まっているのではなく混雑として伝える。
fn call_failed(e: &reqwest::Error, was_busy: bool) -> PptxError {
    PptxError::Worker(match (e.is_timeout(), was_busy) {
        (true, true) => WORKER_BUSY,
        (true, false) => "timeout",
        (false, _) if e.is_decode() => "bad_response",
        (false, _) => "unreachable",
    })
}

/// 止められるまで待つ（確かめられない間は待ち続ける。保存の直前にもう一度確かめる）。
async fn stopped(stop: &dyn StopSignal) {
    while stop.requested().await != Some(true) {
        tokio::time::sleep(STOP_POLL).await;
    }
}

/// 大きさの上限で断られたときだけ、理由を分かる言葉にする。
fn too_large(e: StorageError, message: &str) -> PptxError {
    match e {
        StorageError::Invalid(_) => PptxError::Refused(message.to_string()),
        other => other.into(),
    }
}

fn encode(bytes: &[u8]) -> String {
    base64::engine::general_purpose::STANDARD.encode(bytes)
}
