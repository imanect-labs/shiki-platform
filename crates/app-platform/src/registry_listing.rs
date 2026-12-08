//! レジストリの掲載情報（ストア・#1482）。
//!
//! マニフェストは artifact の viewer しか読めないが、ストアでアプリを選ぶ人の多くは viewer ではない。publish の
//! 時点で、導入を決める人が確かめるべき範囲（説明・要求スコープ・テーブルと列・AI のツールと予算・ワークフローの数・
//! 画面の有無・サーバ関数・外部への通信先・購読するイベント・定期実行）を registry_entry の `listing` に写し、
//! 組織の人がレジストリと同じ範囲（テナント＋組織・取り下げていないもの）で読めるようにする。コード・バンドルの
//! 置き場所・行の決まり（row_policy 等）は写さない。
//!
//! 古い publish の掲載情報（説明・スコープ・テーブル名だけ）も読めるよう、足した項目は省略時に空で読む。

use authz::AuthContext;
use data::FieldType;
use serde::{Deserialize, Serialize};
use sqlx::PgConnection;
use utoipa::ToSchema;
use uuid::Uuid;

use crate::{map_db, AppPlatformError, InstallService, MiniAppManifest};

/// テーブルの列（表示名・型・必須）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ListingField {
    /// 表示名（無ければ参照名）。
    pub name: String,
    #[serde(rename = "type")]
    pub field_type: FieldType,
    #[serde(default)]
    pub required: bool,
}

/// 入れると組織にできるテーブル（名前と列）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ListingTable {
    pub name: String,
    pub fields: Vec<ListingField>,
}

/// 定期実行（cron 式と動かすサーバ関数）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ListingSchedule {
    pub function: String,
    /// cron 式（5 フィールド）。
    pub expr: String,
}

/// AI の予算（使えるモデル・1 日の上限）。
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, ToSchema)]
pub struct ListingBudget {
    /// 使えるモデル（空なら組織のカタログに任せる）。
    #[serde(default)]
    pub models: Vec<String>,
    /// 1 日の上限（マイクロ USD・無ければ管理者の上限だけ）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub daily_usd_micros: Option<i64>,
}

/// ストアに並べるアプリ 1 件の掲載情報（publish の時点のマニフェストから写したもの）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct AppListing {
    /// レジストリの行の id（`GET /apps/registry` の `id`）。
    pub entry_id: Uuid,
    #[serde(flatten)]
    pub body: ListingBody,
}

impl AppListing {
    fn new(entry_id: Uuid, body: ListingBody) -> Self {
        AppListing { entry_id, body }
    }
}

/// 掲載情報の中身（registry_entry.listing に JSON で持つ・API では [`AppListing`] に平らにして返す）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ListingBody {
    /// アプリの説明（マニフェストの description）。
    pub description: String,
    /// 入れるときに同意する権限（マニフェストの requested_scopes）。
    pub requested_scopes: Vec<String>,
    /// 入れると組織にできるテーブルの名前（古い掲載情報にもある）。
    pub tables: Vec<String>,
    /// テーブルの列（古い掲載情報には無い＝空）。
    #[serde(default)]
    pub table_schemas: Vec<ListingTable>,
    /// AI が使うツール（マニフェストの tools）。
    #[serde(default)]
    pub tools: Vec<String>,
    /// AI の予算。
    #[serde(default)]
    pub budget: ListingBudget,
    /// 一緒に入るワークフローの数。
    #[serde(default)]
    pub workflow_count: u32,
    /// 画面（フロント）を持つか。
    #[serde(default)]
    pub has_screen: bool,
    /// サーバ関数の名前。
    #[serde(default)]
    pub server_functions: Vec<String>,
    /// サーバ関数が通信してよい外部の宛先。
    #[serde(default)]
    pub egress: Vec<String>,
    /// 購読するイベント。
    #[serde(default)]
    pub events: Vec<String>,
    /// 定期実行。
    #[serde(default)]
    pub schedules: Vec<ListingSchedule>,
}

impl ListingBody {
    /// マニフェストから、組織に出す範囲だけを写す。
    pub fn of(manifest: &MiniAppManifest) -> Self {
        let server = manifest.server.as_ref();
        ListingBody {
            description: manifest.description.clone(),
            requested_scopes: manifest.requested_scopes.clone(),
            tables: manifest.tables.iter().map(|t| t.name.clone()).collect(),
            table_schemas: manifest
                .tables
                .iter()
                .map(|t| ListingTable {
                    name: t.name.clone(),
                    fields: t
                        .schema
                        .fields
                        .iter()
                        .map(|f| ListingField {
                            name: if f.display_name.trim().is_empty() {
                                f.key.clone()
                            } else {
                                f.display_name.clone()
                            },
                            field_type: f.field_type,
                            required: f.required,
                        })
                        .collect(),
                })
                .collect(),
            tools: manifest.tools.clone(),
            budget: ListingBudget {
                models: manifest.budget.models.clone(),
                daily_usd_micros: manifest.budget.daily_usd_micros,
            },
            workflow_count: u32::try_from(manifest.workflows.len()).unwrap_or(u32::MAX),
            has_screen: manifest.frontend.is_some(),
            server_functions: server.map(|s| s.functions.clone()).unwrap_or_default(),
            egress: server
                .map(|s| s.egress_allowlist.clone())
                .unwrap_or_default(),
            events: server.map(|s| s.events.clone()).unwrap_or_default(),
            schedules: server
                .map(|s| {
                    s.cron
                        .iter()
                        .map(|c| ListingSchedule {
                            function: c.function.clone(),
                            expr: c.expr.clone(),
                        })
                        .collect()
                })
                .unwrap_or_default(),
        }
    }
}

/// publish と同じ Tx で、書いたばかりの行に掲載情報を付ける（[`crate::MiniAppCodeStore::publish`]）。
pub(crate) async fn set_listing_on(
    conn: &mut PgConnection,
    ctx: &AuthContext,
    entry_id: Uuid,
    body: &ListingBody,
) -> Result<(), AppPlatformError> {
    let value = serde_json::to_value(body)
        .map_err(|e| AppPlatformError::Internal(format!("listing: {e}")))?;
    sqlx::query(
        "UPDATE registry_entry SET listing = $4 WHERE tenant_id = $1 AND org = $2 AND id = $3",
    )
    .bind(ctx.tenant_id())
    .bind(ctx.org())
    .bind(entry_id)
    .bind(value)
    .execute(conn)
    .await
    .map_err(map_db)?;
    Ok(())
}

/// 一度に返す掲載情報の上限（レジストリの一覧 [`crate::Registry::list`] の上限と同じ）。
const MAX_LISTINGS: i64 = 200;

impl InstallService {
    /// 呼ぶ人の組織に publish され、取り下げていないアプリの掲載情報（新しい順）。
    ///
    /// 見える範囲はインストールできるレジストリの一覧（[`crate::Registry::list_installable`]）と同じ（テナント＋組織で
    /// 絞り、取り下げたものと実体の artifact を消したものを除く）。掲載情報の無い古い行は返さない。
    pub async fn app_listings(
        &self,
        ctx: &AuthContext,
    ) -> Result<Vec<AppListing>, AppPlatformError> {
        let rows: Vec<(Uuid, sqlx::types::Json<ListingBody>)> = sqlx::query_as(
            "SELECT r.id, r.listing FROM registry_entry r \
             JOIN artifact a ON a.tenant_id = r.tenant_id AND a.org = r.org AND a.id = r.artifact_id \
             WHERE r.tenant_id = $1 AND r.org = $2 AND r.artifact_kind = 'mini_app_code' \
               AND NOT r.yanked AND r.listing IS NOT NULL AND a.deleted_at IS NULL \
             ORDER BY r.created_at DESC LIMIT $3",
        )
        .bind(ctx.tenant_id())
        .bind(ctx.org())
        .bind(MAX_LISTINGS)
        .fetch_all(&self.db)
        .await
        .map_err(map_db)?;
        Ok(rows
            .into_iter()
            .map(|(entry_id, body)| AppListing::new(entry_id, body.0))
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn listing_copies_what_installers_check() {
        let manifest: MiniAppManifest = serde_json::from_value(serde_json::json!({
            "name": "expense",
            "version": "1.0.0",
            "description": "経費の申請を受け付ける",
            "requested_scopes": ["data.read", "notify.send"],
            "tools": ["doc_search"],
            "tables": [{ "name": "経費申請", "schema": { "fields": [
                { "key": "title", "display_name": "件名", "type": "text", "required": true },
                { "key": "amount", "type": "number" }
            ] } }],
            "workflows": [Uuid::nil()],
            "budget": { "models": ["m1"], "daily_usd_micros": 5_000_000 },
            "frontend": { "bundle_key": "k", "sha256": "s" },
            "server": {
                "functions": ["notify"],
                "egress_allowlist": ["api.example.com"],
                "events": ["data.record_created"],
                "cron": [{ "function": "notify", "expr": "0 9 * * 1" }]
            },
            "trust_tier": "in_house"
        }))
        .expect("manifest");
        let body = ListingBody::of(&manifest);
        assert_eq!(body.description, "経費の申請を受け付ける");
        assert_eq!(body.requested_scopes, ["data.read", "notify.send"]);
        assert_eq!(body.tables, ["経費申請"]);
        let fields = &body.table_schemas[0].fields;
        assert_eq!(
            (fields[0].name.as_str(), fields[0].required),
            ("件名", true)
        );
        // 表示名が無ければ参照名。
        assert_eq!(
            (fields[1].name.as_str(), fields[1].field_type),
            ("amount", FieldType::Number)
        );
        assert_eq!(body.tools, ["doc_search"]);
        assert_eq!(body.budget.daily_usd_micros, Some(5_000_000));
        assert_eq!(body.workflow_count, 1);
        assert!(body.has_screen);
        assert_eq!(body.egress, ["api.example.com"]);
        assert_eq!(body.schedules[0].expr, "0 9 * * 1");
        let json = serde_json::to_value(AppListing::new(Uuid::nil(), body)).expect("json");
        // 掲載情報は平らな形で返す（entry_id と中身が同じ階層）。
        assert_eq!(json["entry_id"], Uuid::nil().to_string());
        assert_eq!(json["tables"][0], "経費申請");
        assert_eq!(json["table_schemas"][0]["fields"][0]["type"], "text");
    }

    #[test]
    fn old_listing_without_details_still_reads() {
        // 掲載情報を足す前の publish（説明・スコープ・テーブル名だけ）。
        let body: ListingBody = serde_json::from_value(serde_json::json!({
            "description": "古いアプリ",
            "requested_scopes": [],
            "tables": ["台帳"]
        }))
        .expect("old listing");
        assert_eq!(body.tables, ["台帳"]);
        assert!(body.table_schemas.is_empty() && body.tools.is_empty() && !body.has_screen);
        assert_eq!(body.budget, ListingBudget::default());
    }
}
