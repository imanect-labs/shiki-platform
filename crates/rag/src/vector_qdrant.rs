//! Qdrant REST による [`VectorStore`] 実装（Task 2.4）。
//!
//! 公式 qdrant-client（tonic/prost 一式）は持ち込まず、必要 API（collection/alias/
//! upsert/delete/payload/search）だけの薄い REST クライアントにする。トレイト裏に
//! 閉じているため、gRPC クライアントや pgvector への差し替えはこのファイルの外に
//! 影響しない。
//!
//! - collection 名はモデル版を織り込む（`rag_chunks__<version>`）。検索・書込は
//!   alias `rag_chunks_active` 経由。モデル更新は shadow collection を再構築して
//!   alias を切り替える（PIT-8・docs/design.md §4.3）。
//! - payload: `tenant_id` / `node_id` / `version` / `authz_tags`。検索は
//!   `tenant_id = ctx.tenant_id` を**この実装内で無条件 AND**（呼び出し側は外せない）。

use std::sync::atomic::{AtomicBool, Ordering};

use async_trait::async_trait;
use authz::AuthContext;
use reqwest::header::HeaderValue;
use serde_json::{json, Value};
use shiki_http_trace::TracedSend;
use uuid::Uuid;

use crate::error::RagError;
use crate::vector_store::{
    ChunkPoint, IndexedChunk, PreFilter, ScoredChunk, VectorSearch, VectorStore,
};

/// 検索・書込に使う alias（正本設計 §4.3 の `rag_chunks_active`）。
pub const ACTIVE_ALIAS: &str = "rag_chunks_active";

/// 1 回の upsert に載せる点数の上限。
///
/// 1 点は「ベクタ（次元数ぶんの f32）＋ payload」なので、次元 1024 でも 1 バッチが
/// おおよそ数 MB に収まる大きさにしてある。これ以上大きくしても往復が減るだけで、
/// 中間表現のメモリと Qdrant 側の 1 リクエスト処理時間が伸びる。
const UPSERT_BATCH_POINTS: usize = 256;

/// テナントの一覧を 1 回で取る上限。届いたら一覧が切れているおそれがあるのでエラーにする。
const MAX_LISTED_TENANTS: usize = 100_000;

pub struct QdrantVectorStore {
    http: reqwest::Client,
    base_url: String,
    collection: String,
    /// Qdrant の API キー（`QDRANT__SERVICE__API_KEY` と対・#812）。None は無認証で送る。
    /// ログ・Debug に出ないよう sensitive 印付きのヘッダ値で持つ。
    api_key: Option<HeaderValue>,
    ready: AtomicBool,
}

/// API キーを載せるヘッダ名（Qdrant REST の正式名）。
const API_KEY_HEADER: &str = "api-key";

impl QdrantVectorStore {
    pub fn new(http: reqwest::Client, base_url: &str, embedding_model_version: &str) -> Self {
        QdrantVectorStore {
            http,
            base_url: base_url.trim_end_matches('/').to_string(),
            collection: collection_name(embedding_model_version),
            api_key: None,
            ready: AtomicBool::new(false),
        }
    }

    /// 全リクエストに API キーを付ける（#812）。
    ///
    /// 全テナントのベクタが単一 collection にあるため、Qdrant に届く内部コンポーネントが
    /// 1 つ侵害されるだけで全テナントに届く。ネットワーク到達性だけを信頼の根拠にしない。
    /// 空文字は「未設定」と同じに扱う（compose は未設定の env を空文字で渡す）。
    /// ヘッダに載せられない文字を含むキーは起動時に [`RagError::Config`] で落とす
    /// （送信のたびに不可解な HTTP エラーで全件失敗させない）。
    pub fn with_api_key(mut self, api_key: Option<&str>) -> Result<Self, RagError> {
        self.api_key = match api_key.filter(|k| !k.is_empty()) {
            Some(key) => {
                let mut value = HeaderValue::from_str(key).map_err(|_| {
                    RagError::Config("qdrant_api_key にヘッダへ載せられない文字があります".into())
                })?;
                value.set_sensitive(true);
                Some(value)
            }
            None => None,
        };
        Ok(self)
    }

    /// API キーを付けて送るか（起動時の警告判定用）。
    pub fn has_api_key(&self) -> bool {
        self.api_key.is_some()
    }

    fn url(&self, path: &str) -> String {
        format!("{}{}", self.base_url, path)
    }

    /// 全リクエストの起点。API キーの付与をここに一本化する（経路ごとの付け忘れを作らない）。
    fn request(&self, method: reqwest::Method, url: String) -> reqwest::RequestBuilder {
        let req = self.http.request(method, url);
        match &self.api_key {
            Some(key) => req.header(API_KEY_HEADER, key.clone()),
            None => req,
        }
    }

    fn get(&self, url: String) -> reqwest::RequestBuilder {
        self.request(reqwest::Method::GET, url)
    }

    fn put(&self, url: String) -> reqwest::RequestBuilder {
        self.request(reqwest::Method::PUT, url)
    }

    fn post(&self, url: String) -> reqwest::RequestBuilder {
        self.request(reqwest::Method::POST, url)
    }

    async fn put_points(&self, body: &Value) -> Result<reqwest::Response, RagError> {
        Ok(self
            .put(self.url(&format!("/collections/{ACTIVE_ALIAS}/points?wait=true")))
            .json(body)
            .send_traced()
            .await?)
    }

    /// 非 2xx を [`RagError::Vector`] に写す。
    async fn ensure_ok(resp: reqwest::Response) -> Result<Value, RagError> {
        let status = resp.status();
        if status.is_success() {
            return Ok(resp.json().await.unwrap_or(Value::Null));
        }
        let body = resp.text().await.unwrap_or_default();
        Err(RagError::Vector(format!("qdrant HTTP {status}: {body}")))
    }

    /// tenant 無条件 AND ＋ prefilter ＋ スコープ ＋ 除外を Qdrant filter JSON に組む。
    fn build_filter(
        ctx: &AuthContext,
        prefilter: &PreFilter,
        scope_tags: &[String],
        exclude: &[Uuid],
    ) -> Value {
        // tenant フィルタは常に must（authz_tags と独立の防壁・design §4.3）。
        let mut must = vec![json!({"key": "tenant_id", "match": {"value": ctx.tenant_id()}})];
        if let PreFilter::Tags(tags) = prefilter {
            must.push(json!({"key": "authz_tags", "match": {"any": tags}}));
        }
        // 知識スコープ（Task 6.8）: 権限境界と独立の AND 句（TenantOnly 縮退時も維持）。
        if !scope_tags.is_empty() {
            must.push(json!({"key": "authz_tags", "match": {"any": scope_tags}}));
        }
        let mut filter = json!({"must": must});
        if !exclude.is_empty() {
            let ids: Vec<String> = exclude.iter().map(Uuid::to_string).collect();
            filter["must_not"] = json!([{"has_id": ids}]);
        }
        filter
    }
}

/// モデル版から collection 名を組む（英数以外を `-` に正規化）。
fn collection_name(embedding_model_version: &str) -> String {
    let sanitized: String = embedding_model_version
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    format!("rag_chunks__{sanitized}")
}

#[async_trait]
impl VectorStore for QdrantVectorStore {
    async fn ensure_ready(&self, dimension: usize) -> Result<(), RagError> {
        if self.ready.load(Ordering::Acquire) {
            return Ok(());
        }
        // collection 存在確認 → 無ければ作成（並行作成の 409 は成功扱い＝冪等）。
        let exists = self
            .get(self.url(&format!("/collections/{}/exists", self.collection)))
            .send_traced()
            .await?;
        let exists = Self::ensure_ok(exists).await?["result"]["exists"]
            .as_bool()
            .unwrap_or(false);
        if !exists {
            let resp = self
                .put(self.url(&format!("/collections/{}", self.collection)))
                .json(&json!({
                    "vectors": {"size": dimension, "distance": "Cosine"}
                }))
                .send_traced()
                .await?;
            if resp.status() != reqwest::StatusCode::CONFLICT {
                Self::ensure_ok(resp).await?;
            }
            // pre-filter の走査経路に payload index を張る。
            for (field, schema) in [
                ("tenant_id", "keyword"),
                ("authz_tags", "keyword"),
                ("node_id", "keyword"),
                ("version", "integer"),
            ] {
                let resp = self
                    .put(self.url(&format!("/collections/{}/index", self.collection)))
                    .json(&json!({"field_name": field, "field_schema": schema}))
                    .send_traced()
                    .await?;
                if resp.status() != reqwest::StatusCode::CONFLICT {
                    Self::ensure_ok(resp).await?;
                }
            }
        }
        // alias を自 collection へ向ける（shadow 移行はここを別 collection に切替える）。
        let resp = self
            .post(self.url("/collections/aliases"))
            .json(&json!({
                "actions": [
                    {"delete_alias": {"alias_name": ACTIVE_ALIAS}},
                    {"create_alias": {
                        "alias_name": ACTIVE_ALIAS,
                        "collection_name": self.collection
                    }}
                ]
            }))
            .send_traced()
            .await?;
        // delete_alias は初回（alias 不在）に 404 相当で失敗するため、その場合は
        // create のみで再試行する。
        if !resp.status().is_success() {
            let resp = self
                .post(self.url("/collections/aliases"))
                .json(&json!({
                    "actions": [{"create_alias": {
                        "alias_name": ACTIVE_ALIAS,
                        "collection_name": self.collection
                    }}]
                }))
                .send_traced()
                .await?;
            Self::ensure_ok(resp).await?;
        }
        self.ready.store(true, Ordering::Release);
        Ok(())
    }

    async fn upsert(&self, ctx: &AuthContext, points: &[ChunkPoint]) -> Result<(), RagError> {
        if points.is_empty() {
            return Ok(());
        }
        // 1 リクエストにまとめない。1 文書のチャンク数は文書長に比例し、空行を持たない
        // 大きな text/plain では数万点に達する（PIT-67）。全点を 1 度に送ると
        // serde_json::Value の中間表現を丸ごと組み立ててから直列化するため、
        // リクエストボディが数百 MB になって Qdrant の上限に当たるか、その前に OOM する。
        for batch in points.chunks(UPSERT_BATCH_POINTS) {
            let body_points: Vec<Value> = batch
                .iter()
                .map(|p| {
                    json!({
                        "id": p.chunk_id.to_string(),
                        "vector": p.vector,
                        "payload": {
                            "tenant_id": ctx.tenant_id(),
                            "node_id": p.node_id.to_string(),
                            "version": p.version,
                            "authz_tags": p.authz_tags,
                        }
                    })
                })
                .collect();
            let body = json!({"points": body_points});
            let mut resp = self.put_points(&body).await?;
            // 準備した後に collection が消えた（稼働中に索引を空にした・復旧した）。準備済みの印を下ろして
            // 作り直す。印を残すと、再起動するまで全ての取り込みが 404 で失敗し続ける。
            if resp.status() == reqwest::StatusCode::NOT_FOUND {
                self.ready.store(false, Ordering::Release);
                self.ensure_ready(points[0].vector.len()).await?;
                resp = self.put_points(&body).await?;
            }
            Self::ensure_ok(resp).await?;
        }
        Ok(())
    }

    async fn delete_node(&self, ctx: &AuthContext, node_id: Uuid) -> Result<(), RagError> {
        let resp = self
            .post(self.url(&format!(
                "/collections/{ACTIVE_ALIAS}/points/delete?wait=true"
            )))
            .json(&json!({"filter": {"must": [
                {"key": "tenant_id", "match": {"value": ctx.tenant_id()}},
                {"key": "node_id", "match": {"value": node_id.to_string()}}
            ]}}))
            .send_traced()
            .await?;
        // 未インジェスト（collection/alias 不在）の削除は no-op（消すものが無い）。
        if resp.status() == reqwest::StatusCode::NOT_FOUND {
            return Ok(());
        }
        Self::ensure_ok(resp).await?;
        Ok(())
    }

    async fn delete_stale_versions(
        &self,
        ctx: &AuthContext,
        node_id: Uuid,
        keep_version: i64,
    ) -> Result<(), RagError> {
        let resp = self
            .post(self.url(&format!(
                "/collections/{ACTIVE_ALIAS}/points/delete?wait=true"
            )))
            .json(&json!({"filter": {
                "must": [
                    {"key": "tenant_id", "match": {"value": ctx.tenant_id()}},
                    {"key": "node_id", "match": {"value": node_id.to_string()}}
                ],
                "must_not": [{"key": "version", "match": {"value": keep_version}}]
            }}))
            .send_traced()
            .await?;
        if resp.status() == reqwest::StatusCode::NOT_FOUND {
            return Ok(());
        }
        Self::ensure_ok(resp).await?;
        Ok(())
    }

    async fn set_authz_tags(
        &self,
        ctx: &AuthContext,
        node_id: Uuid,
        tags: &[String],
    ) -> Result<(), RagError> {
        let resp = self
            .post(self.url(&format!(
                "/collections/{ACTIVE_ALIAS}/points/payload?wait=true"
            )))
            .json(&json!({
                "payload": {"authz_tags": tags},
                "filter": {"must": [
                    {"key": "tenant_id", "match": {"value": ctx.tenant_id()}},
                    {"key": "node_id", "match": {"value": node_id.to_string()}}
                ]}
            }))
            .send_traced()
            .await?;
        if resp.status() == reqwest::StatusCode::NOT_FOUND {
            return Ok(());
        }
        Self::ensure_ok(resp).await?;
        Ok(())
    }

    async fn search(
        &self,
        ctx: &AuthContext,
        query: &VectorSearch<'_>,
    ) -> Result<Vec<ScoredChunk>, RagError> {
        let resp = self
            .post(self.url(&format!("/collections/{ACTIVE_ALIAS}/points/search")))
            .json(&json!({
                "vector": query.vector,
                "limit": query.limit,
                "filter": Self::build_filter(ctx, query.prefilter, query.scope_tags, query.exclude),
                "with_payload": ["node_id"],
            }))
            .send_traced()
            .await?;
        // 未インジェスト（collection/alias 不在）は「ヒット 0」として扱う。
        if resp.status() == reqwest::StatusCode::NOT_FOUND {
            return Ok(Vec::new());
        }
        let body = Self::ensure_ok(resp).await?;
        let hits = body["result"].as_array().cloned().unwrap_or_default();
        let mut out = Vec::with_capacity(hits.len());
        for hit in hits {
            let chunk_id = hit["id"]
                .as_str()
                .and_then(|s| Uuid::parse_str(s).ok())
                .ok_or_else(|| RagError::Vector("qdrant 応答の id が不正です".into()))?;
            let node_id = hit["payload"]["node_id"]
                .as_str()
                .and_then(|s| Uuid::parse_str(s).ok())
                .ok_or_else(|| RagError::Vector("qdrant 応答の node_id が不正です".into()))?;
            let score = hit["score"].as_f64().unwrap_or(0.0) as f32;
            out.push(ScoredChunk {
                chunk_id,
                node_id,
                score,
            });
        }
        Ok(out)
    }

    async fn list_chunks(
        &self,
        ctx: &AuthContext,
        after: Option<Uuid>,
        limit: usize,
    ) -> Result<Vec<IndexedChunk>, RagError> {
        // scroll は ID の昇順で、`offset` はその ID を**含む**。1 件多く取って先頭の `after` を除く。
        let mut body = json!({
            "limit": limit.max(1) + 1,
            "filter": Self::build_filter(ctx, &PreFilter::TenantOnly, &[], &[]),
            "with_payload": ["node_id", "version"],
            "with_vector": false,
        });
        if let Some(after) = after {
            body["offset"] = json!(after.to_string());
        }
        let resp = self
            .post(self.url(&format!("/collections/{ACTIVE_ALIAS}/points/scroll")))
            .json(&body)
            .send_traced()
            .await?;
        if resp.status() == reqwest::StatusCode::NOT_FOUND {
            return Ok(Vec::new());
        }
        let body = Self::ensure_ok(resp).await?;
        let points = body["result"]["points"]
            .as_array()
            .ok_or_else(|| RagError::Vector("qdrant 応答に points がありません".into()))?;
        let mut out = Vec::with_capacity(points.len());
        for p in points {
            let uuid = |v: &Value| v.as_str().and_then(|s| Uuid::parse_str(s).ok());
            let (Some(chunk_id), Some(node_id), Some(version)) = (
                uuid(&p["id"]),
                uuid(&p["payload"]["node_id"]),
                p["payload"]["version"].as_i64(),
            ) else {
                return Err(RagError::Vector("qdrant 応答の point が不正です".into()));
            };
            if after.is_none_or(|a| chunk_id > a) {
                out.push(IndexedChunk {
                    chunk_id,
                    node_id,
                    version,
                });
            }
        }
        out.truncate(limit.max(1));
        Ok(out)
    }

    async fn list_tenants(&self) -> Result<Vec<String>, RagError> {
        // facet は payload index（`tenant_id` は keyword）だけを読む。
        let resp = self
            .post(self.url(&format!("/collections/{ACTIVE_ALIAS}/facet")))
            .json(&json!({"key": "tenant_id", "limit": MAX_LISTED_TENANTS, "exact": true}))
            .send_traced()
            .await?;
        if resp.status() == reqwest::StatusCode::NOT_FOUND {
            return Ok(Vec::new());
        }
        let body = Self::ensure_ok(resp).await?;
        let hits = body["result"]["hits"]
            .as_array()
            .ok_or_else(|| RagError::Vector("qdrant 応答に hits がありません".into()))?;
        if hits.len() >= MAX_LISTED_TENANTS {
            return Err(RagError::Vector("テナントの一覧が上限に届きました".into()));
        }
        Ok(hits
            .iter()
            .filter_map(|h| h["value"].as_str().map(str::to_string))
            .collect())
    }

    async fn purge_tenant(&self, tenant_id: &str) -> Result<(), RagError> {
        let resp = self
            .post(self.url(&format!(
                "/collections/{ACTIVE_ALIAS}/points/delete?wait=true"
            )))
            .json(&json!({"filter": {"must": [
                {"key": "tenant_id", "match": {"value": tenant_id}}
            ]}}))
            .send_traced()
            .await?;
        // インデックス自体が未作成なら消すものが無い。
        if resp.status() == reqwest::StatusCode::NOT_FOUND {
            return Ok(());
        }
        Self::ensure_ok(resp).await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn collection_name_is_sanitized_per_model_version() {
        assert_eq!(
            collection_name("cl-nagoya/ruri-v3-30m"),
            "rag_chunks__cl-nagoya-ruri-v3-30m"
        );
    }

    #[test]
    fn filter_always_contains_tenant_and_optionally_tags() {
        let ctx = authz::AuthContext::new(
            authz::Principal {
                kind: authz::PrincipalKind::User,
                id: "alice".into(),
                email: None,
                groups: vec![],
                roles: vec![],
                tenant_id: Some("a-corp".into()),
            },
            "acme".into(),
            authz::TenantId::parse("a-corp").unwrap(),
        );
        // TenantOnly 縮退でも tenant must は残る（第二の防壁）。
        let f = QdrantVectorStore::build_filter(&ctx, &PreFilter::TenantOnly, &[], &[]);
        assert_eq!(f["must"][0]["key"], "tenant_id");
        assert_eq!(f["must"][0]["match"]["value"], "a-corp");
        assert_eq!(f["must"].as_array().map(Vec::len), Some(1));

        let f = QdrantVectorStore::build_filter(
            &ctx,
            &PreFilter::Tags(vec!["file:a-corp|f1".into()]),
            &[],
            &[Uuid::nil()],
        );
        assert_eq!(f["must"][0]["key"], "tenant_id");
        assert_eq!(f["must"][1]["key"], "authz_tags");
        assert_eq!(f["must"][1]["match"]["any"][0], "file:a-corp|f1");
        assert!(f["must_not"][0]["has_id"].is_array());

        // 知識スコープ（Task 6.8）は権限境界と独立の AND 句。TenantOnly 縮退でも維持される。
        let scope = vec!["folder:a-corp|d1".to_string()];
        let f = QdrantVectorStore::build_filter(&ctx, &PreFilter::TenantOnly, &scope, &[]);
        assert_eq!(f["must"][1]["key"], "authz_tags");
        assert_eq!(f["must"][1]["match"]["any"][0], "folder:a-corp|d1");
        let f = QdrantVectorStore::build_filter(
            &ctx,
            &PreFilter::Tags(vec!["file:a-corp|f1".into()]),
            &scope,
            &[],
        );
        // 可読タグ句とスコープ句は別 must（∩ セマンティクス）。
        assert_eq!(f["must"].as_array().map(Vec::len), Some(3));
    }
}
