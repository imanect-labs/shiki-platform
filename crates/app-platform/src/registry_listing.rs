//! レジストリの掲載情報（ストア・#1482）。
//!
//! マニフェストは artifact の viewer しか読めないが、ストアでアプリを選ぶ人の多くは viewer ではない。publish の
//! 時点で、持ち主が組織に出すと決めた範囲（説明・要求スコープ・テーブル名）だけを registry_entry の `listing` に
//! 写し、組織の人がレジストリと同じ範囲（テナント＋組織・取り下げていないもの）で読めるようにする。マニフェストの
//! 本体は写さない（ツール・画面・サーバ・予算は従来どおり viewer の読み取りで見る）。

use authz::AuthContext;
use serde::{Deserialize, Serialize};
use sqlx::PgConnection;
use utoipa::ToSchema;
use uuid::Uuid;

use crate::{map_db, AppPlatformError, InstallService, MiniAppManifest};

/// ストアに並べるアプリ 1 件の掲載情報（publish の時点のマニフェストから写したもの）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct AppListing {
    /// レジストリの行の id（`GET /apps/registry` の `id`）。
    pub entry_id: Uuid,
    /// アプリの説明（マニフェストの description）。
    pub description: String,
    /// 入れるときに同意する権限（マニフェストの requested_scopes）。
    pub requested_scopes: Vec<String>,
    /// 入れると組織にできるテーブルの名前。
    pub tables: Vec<String>,
}

impl AppListing {
    fn new(entry_id: Uuid, body: ListingBody) -> Self {
        AppListing {
            entry_id,
            description: body.description,
            requested_scopes: body.requested_scopes,
            tables: body.tables,
        }
    }
}

/// 掲載情報の中身（registry_entry.listing に JSON で持つ・API では [`AppListing`] に平らにして返す）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListingBody {
    /// アプリの説明（マニフェストの description）。
    pub description: String,
    /// 入れるときに同意する権限（マニフェストの requested_scopes）。
    pub requested_scopes: Vec<String>,
    /// 入れると組織にできるテーブルの名前。
    pub tables: Vec<String>,
}

impl ListingBody {
    /// マニフェストから、組織に出す範囲だけを写す。
    pub fn of(manifest: &MiniAppManifest) -> Self {
        ListingBody {
            description: manifest.description.clone(),
            requested_scopes: manifest.requested_scopes.clone(),
            tables: manifest.tables.iter().map(|t| t.name.clone()).collect(),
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
    fn listing_copies_only_what_the_store_shows() {
        let manifest: MiniAppManifest = serde_json::from_value(serde_json::json!({
            "name": "expense",
            "version": "1.0.0",
            "description": "経費の申請を受け付ける",
            "requested_scopes": ["data.read", "notify.send"],
            "tools": [],
            "tables": [{ "name": "経費申請", "schema": { "fields": [] } }],
            "workflows": [],
            "budget": {},
            "frontend": null,
            "server": null,
            "trust_tier": "in_house"
        }))
        .expect("manifest");
        let body = ListingBody::of(&manifest);
        assert_eq!(body.description, "経費の申請を受け付ける");
        assert_eq!(body.requested_scopes, ["data.read", "notify.send"]);
        assert_eq!(body.tables, ["経費申請"]);
        let json = serde_json::to_value(AppListing::new(Uuid::nil(), body)).expect("json");
        // 掲載情報は平らな形で返す（entry_id と中身が同じ階層）。
        assert_eq!(json["entry_id"], Uuid::nil().to_string());
        assert_eq!(json["tables"][0], "経費申請");
    }
}
