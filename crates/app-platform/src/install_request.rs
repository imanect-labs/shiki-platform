//! ストアからのアプリの導入申請（#1482・migration 0173）。
//!
//! アプリのインストールは mini_app_code の artifact の **owner** だけができる（[`InstallService::install`]・human 確定
//! 判断）。ストアで見つけた人は自分では入れられないので、申請を残す。判断できる人は、インストールの関門と同じ
//! owner の関係だけで決める（新しい relation を作らない・PIT-79: 判断できる人の正は 1 つ）。
//!
//! - **申請**: 呼ぶ人の組織のレジストリにある、取り下げていない版だけ（org は隔離境界・PIT-45）。組織に入れてあれば
//!   409（申請は要らない）。同じ人が同じアプリを申請中なら、その申請を返す（重ねない）。
//! - **承認**: owner が同意内容（付与するスコープ・テーブルを使える部署）を添えて承認すると、その場で
//!   [`InstallService::install`] を通してから申請を承認にする。インストールに失敗したら申請は申請中のまま。
//!   組織にもう入っていれば、インストールせずに承認にする。
//! - **却下**: owner がコメントを添えて却下する。
//! - **取り下げ**: 申請した本人だけ、申請中のものを取り下げられる。
//! - 承認・却下・取り下げは、申請中の行だけを 1 回だけ変える（同時に 2 人が決めても、後の人は 409）。

use authz::{AuthContext, CheckTuple, Consistency, Relation};
use chrono::{DateTime, Utc};
use serde::Serialize;
use storage::audit::{record_on, AuditAction, AuditEntry, Chain, Decision};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::{map_db, AppPlatformError, InstallRequest, InstallService, RegistryEntry};

/// 申請の対象の種類（コードアプリだけ）。
const KIND: &str = "mini_app_code";
/// 受信箱・自分の申請の一覧で読む上限（新しい順）。
const LIST_LIMIT: i64 = 200;
/// 申請の理由・判断のコメントの長さの上限（文字数）。
pub const MAX_REQUEST_TEXT: usize = 1000;

/// 申請の状態。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum InstallRequestStatus {
    Pending,
    Approved,
    Rejected,
    Withdrawn,
}

impl InstallRequestStatus {
    fn parse(s: &str) -> Result<Self, AppPlatformError> {
        match s {
            "pending" => Ok(Self::Pending),
            "approved" => Ok(Self::Approved),
            "rejected" => Ok(Self::Rejected),
            "withdrawn" => Ok(Self::Withdrawn),
            other => Err(AppPlatformError::Internal(format!(
                "申請の状態が不正です: {other}"
            ))),
        }
    }
}

/// 導入申請の 1 件。
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct AppInstallRequest {
    pub id: Uuid,
    pub app_name: String,
    pub app_version: String,
    /// アプリ（mini_app_code の artifact）の ID。同意の内容は `GET /apps/manifests/{id}` で読む。
    pub app_id: Uuid,
    pub requested_by: String,
    pub reason: String,
    pub status: InstallRequestStatus,
    pub decided_by: Option<String>,
    pub decided_at: Option<DateTime<Utc>>,
    pub decision_comment: String,
    /// 申請した人が結果を見たか（決まっていない申請は常に `false`）。
    pub seen: bool,
    pub created_at: DateTime<Utc>,
}

#[derive(sqlx::FromRow)]
struct Row {
    id: Uuid,
    app_name: String,
    app_version: String,
    app_id: Uuid,
    requested_by: String,
    reason: String,
    status: String,
    decided_by: Option<String>,
    decided_at: Option<DateTime<Utc>>,
    decision_comment: String,
    requester_seen_at: Option<DateTime<Utc>>,
    created_at: DateTime<Utc>,
}

impl TryFrom<Row> for AppInstallRequest {
    type Error = AppPlatformError;

    fn try_from(r: Row) -> Result<Self, Self::Error> {
        Ok(AppInstallRequest {
            id: r.id,
            app_name: r.app_name,
            app_version: r.app_version,
            app_id: r.app_id,
            requested_by: r.requested_by,
            reason: r.reason,
            status: InstallRequestStatus::parse(&r.status)?,
            decided_by: r.decided_by,
            decided_at: r.decided_at,
            decision_comment: r.decision_comment,
            seen: r.requester_seen_at.is_some(),
            created_at: r.created_at,
        })
    }
}

/// 申請の列（registry_entry と結んで app_id を引く）。
const COLS: &str =
    "r.id, r.app_name, r.app_version, e.artifact_id AS app_id, r.requested_by, r.reason, \
     r.status, r.decided_by, r.decided_at, r.decision_comment, r.requester_seen_at, r.created_at";

/// 承認か却下か。
#[derive(Debug, Clone)]
pub enum InstallDecision {
    /// 同意内容を添えて承認する（その場でインストールする）。
    Approve {
        granted_scopes: Vec<String>,
        viewer_roles: Vec<String>,
        editor_roles: Vec<String>,
        submitter_roles: Vec<String>,
    },
    /// 却下する。
    Reject,
}

/// 受信箱と自分の申請の数（ベルの数え）。
#[derive(Debug, Clone, Copy, Serialize, ToSchema)]
pub struct InstallRequestCounts {
    /// 呼ぶ人が判断できる、申請中の申請の数。
    pub inbox_pending: usize,
    /// 呼ぶ人の申請のうち、決まっていてまだ見ていないものの数。
    pub mine_unseen: usize,
}

/// 理由・コメントの長さを確かめ、前後の空白を落とす。
pub fn normalize_request_text(text: &str) -> Result<String, AppPlatformError> {
    let text = text.trim();
    if text.chars().count() > MAX_REQUEST_TEXT {
        return Err(AppPlatformError::Invalid(format!(
            "{MAX_REQUEST_TEXT} 文字以内で書いてください"
        )));
    }
    Ok(text.to_string())
}

impl InstallService {
    /// アプリの導入を申請する（呼ぶ人の組織のレジストリにある、取り下げていない版）。
    pub async fn request_install(
        &self,
        ctx: &AuthContext,
        name: &str,
        version: &str,
        reason: &str,
        trace_id: Option<&str>,
    ) -> Result<AppInstallRequest, AppPlatformError> {
        let reason = normalize_request_text(reason)?;
        let entry = self.entry_in_org(ctx, name, version).await?;
        if entry.yanked {
            return Err(AppPlatformError::Conflict(crate::YANKED_VERSION.into()));
        }
        if self.installed_in_org(ctx, entry.artifact_id).await? {
            return Err(AppPlatformError::Conflict(ALREADY_INSTALLED.into()));
        }
        if let Some(existing) = self.pending_of_requester(ctx, name).await? {
            return Ok(existing);
        }
        let id = Uuid::new_v4();
        let mut tx = self.db.begin().await.map_err(map_db)?;
        let inserted = sqlx::query(
            "INSERT INTO app_install_request \
                 (tenant_id, org, id, app_name, app_version, registry_entry_id, requested_by, reason) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8) \
             ON CONFLICT (tenant_id, org, requested_by, app_name) WHERE status = 'pending' DO NOTHING",
        )
        .bind(ctx.tenant_id())
        .bind(ctx.org())
        .bind(id)
        .bind(&entry.name)
        .bind(&entry.version)
        .bind(entry.id)
        .bind(&ctx.principal().id)
        .bind(&reason)
        .execute(&mut *tx)
        .await
        .map_err(map_db)?
        .rows_affected();
        if inserted == 0 {
            // 同時に同じ申請が入った。入った方を返す。
            drop(tx);
            return self
                .pending_of_requester(ctx, name)
                .await?
                .ok_or_else(|| AppPlatformError::Internal("申請を読み直せません".into()));
        }
        record_on(
            &mut tx,
            ctx,
            AuditEntry {
                action: AuditAction::AppInstallRequest,
                object_type: "miniapp",
                object_id: &entry.artifact_id.to_string(),
                decision: Decision::Allow,
                trace_id,
                metadata: serde_json::json!({
                    "request_id": id,
                    "name": entry.name,
                    "version": entry.version,
                }),
            },
            Chain::Yes,
        )
        .await
        .map_err(|e| AppPlatformError::Internal(format!("audit: {e}")))?;
        tx.commit().await.map_err(map_db)?;
        self.request_by_id(ctx, id)
            .await?
            .ok_or(AppPlatformError::NotFound)
    }

    /// 呼ぶ人の申請（新しい順）。
    pub async fn my_install_requests(
        &self,
        ctx: &AuthContext,
    ) -> Result<Vec<AppInstallRequest>, AppPlatformError> {
        let sql = format!(
            "SELECT {COLS} FROM app_install_request r \
             JOIN registry_entry e ON e.tenant_id = r.tenant_id AND e.id = r.registry_entry_id \
             WHERE r.tenant_id = $1 AND r.org = $2 AND r.requested_by = $3 \
             ORDER BY r.created_at DESC LIMIT $4"
        );
        let rows: Vec<Row> = sqlx::query_as(&sql)
            .bind(ctx.tenant_id())
            .bind(ctx.org())
            .bind(&ctx.principal().id)
            .bind(LIST_LIMIT)
            .fetch_all(&self.db)
            .await
            .map_err(map_db)?;
        rows.into_iter().map(TryFrom::try_from).collect()
    }

    /// 呼ぶ人が判断できる申請中の申請（アプリの owner であるもの・新しい順）。
    ///
    /// 組織の申請中を読み、アプリごとに owner かを batch_check でまとめて引いて絞る（同じアプリの申請は 1 問）。
    /// 表示のための判定なので `MinimizeLatency` で引き、判断の口（[`Self::decide_install_request`]）が確かめ直す。
    pub async fn install_request_inbox(
        &self,
        ctx: &AuthContext,
    ) -> Result<Vec<AppInstallRequest>, AppPlatformError> {
        let sql = format!(
            "SELECT {COLS} FROM app_install_request r \
             JOIN registry_entry e ON e.tenant_id = r.tenant_id AND e.id = r.registry_entry_id \
             WHERE r.tenant_id = $1 AND r.org = $2 AND r.status = 'pending' \
             ORDER BY r.created_at DESC LIMIT $3"
        );
        let rows: Vec<Row> = sqlx::query_as(&sql)
            .bind(ctx.tenant_id())
            .bind(ctx.org())
            .bind(LIST_LIMIT)
            .fetch_all(&self.db)
            .await
            .map_err(map_db)?;
        let items: Vec<AppInstallRequest> = rows
            .into_iter()
            .map(TryFrom::try_from)
            .collect::<Result<_, _>>()?;
        let owned = self.owned_apps(ctx, &items).await?;
        Ok(items
            .into_iter()
            .filter(|r| owned.contains(&r.app_id))
            .collect())
    }

    /// ベルの数え（判断できる申請中の数と、自分の申請の未読の結果の数）。
    pub async fn install_request_counts(
        &self,
        ctx: &AuthContext,
    ) -> Result<InstallRequestCounts, AppPlatformError> {
        let inbox_pending = self.install_request_inbox(ctx).await?.len();
        let (mine_unseen,): (i64,) = sqlx::query_as(
            "SELECT count(*) FROM app_install_request \
             WHERE tenant_id = $1 AND org = $2 AND requested_by = $3 \
               AND status IN ('approved', 'rejected') AND requester_seen_at IS NULL",
        )
        .bind(ctx.tenant_id())
        .bind(ctx.org())
        .bind(&ctx.principal().id)
        .fetch_one(&self.db)
        .await
        .map_err(map_db)?;
        Ok(InstallRequestCounts {
            inbox_pending,
            mine_unseen: usize::try_from(mine_unseen).unwrap_or(0),
        })
    }

    /// 自分の申請の結果を見たことにする（ベルを開いたとき）。変えた数を返す。
    pub async fn mark_install_requests_seen(
        &self,
        ctx: &AuthContext,
    ) -> Result<u64, AppPlatformError> {
        let done = sqlx::query(
            "UPDATE app_install_request SET requester_seen_at = now() \
             WHERE tenant_id = $1 AND org = $2 AND requested_by = $3 \
               AND status IN ('approved', 'rejected') AND requester_seen_at IS NULL",
        )
        .bind(ctx.tenant_id())
        .bind(ctx.org())
        .bind(&ctx.principal().id)
        .execute(&self.db)
        .await
        .map_err(map_db)?;
        Ok(done.rows_affected())
    }

    /// 申請を承認（同意インストール）か却下する（アプリの owner だけ）。
    pub async fn decide_install_request(
        &self,
        ctx: &AuthContext,
        request_id: Uuid,
        decision: InstallDecision,
        comment: &str,
        trace_id: Option<&str>,
    ) -> Result<AppInstallRequest, AppPlatformError> {
        let comment = normalize_request_text(comment)?;
        let request = self
            .request_by_id(ctx, request_id)
            .await?
            .ok_or(AppPlatformError::NotFound)?;
        if request.status != InstallRequestStatus::Pending {
            return Err(AppPlatformError::Conflict(ALREADY_DECIDED.into()));
        }
        if let Err(e) = self.require_artifact_owner(ctx, request.app_id).await {
            if matches!(e, AppPlatformError::Forbidden) {
                self.audit_deny(
                    ctx,
                    request.app_id,
                    AuditAction::AppInstallRequestDecide,
                    trace_id,
                )
                .await;
            }
            return Err(e);
        }
        let status = match decision {
            InstallDecision::Approve {
                granted_scopes,
                viewer_roles,
                editor_roles,
                submitter_roles,
            } => {
                if !self.installed_in_org(ctx, request.app_id).await? {
                    self.install(
                        ctx,
                        InstallRequest {
                            name: request.app_name.clone(),
                            version: request.app_version.clone(),
                            granted_scopes,
                            viewer_roles,
                            editor_roles,
                            submitter_roles,
                        },
                        trace_id,
                    )
                    .await?;
                }
                "approved"
            }
            InstallDecision::Reject => "rejected",
        };
        self.close_request(ctx, &request, status, &comment, trace_id)
            .await?;
        self.request_by_id(ctx, request_id)
            .await?
            .ok_or(AppPlatformError::NotFound)
    }

    /// 自分の申請中の申請を取り下げる（申請した本人だけ）。
    pub async fn withdraw_install_request(
        &self,
        ctx: &AuthContext,
        request_id: Uuid,
    ) -> Result<AppInstallRequest, AppPlatformError> {
        let request = self
            .request_by_id(ctx, request_id)
            .await?
            .ok_or(AppPlatformError::NotFound)?;
        if request.requested_by != ctx.principal().id {
            // 他人の申請は、在ることも明かさない。
            return Err(AppPlatformError::NotFound);
        }
        let changed = sqlx::query(
            "UPDATE app_install_request SET status = 'withdrawn', decided_at = now() \
             WHERE tenant_id = $1 AND org = $2 AND id = $3 AND status = 'pending'",
        )
        .bind(ctx.tenant_id())
        .bind(ctx.org())
        .bind(request_id)
        .execute(&self.db)
        .await
        .map_err(map_db)?
        .rows_affected();
        if changed == 0 {
            return Err(AppPlatformError::Conflict(ALREADY_DECIDED.into()));
        }
        self.request_by_id(ctx, request_id)
            .await?
            .ok_or(AppPlatformError::NotFound)
    }

    /// 申請中の行を 1 回だけ決める（承認・却下）。監査を同じ Tx でチェーンにつなぐ。
    async fn close_request(
        &self,
        ctx: &AuthContext,
        request: &AppInstallRequest,
        status: &str,
        comment: &str,
        trace_id: Option<&str>,
    ) -> Result<(), AppPlatformError> {
        let mut tx = self.db.begin().await.map_err(map_db)?;
        let changed = sqlx::query(
            "UPDATE app_install_request \
             SET status = $4, decided_by = $5, decided_at = now(), decision_comment = $6 \
             WHERE tenant_id = $1 AND org = $2 AND id = $3 AND status = 'pending'",
        )
        .bind(ctx.tenant_id())
        .bind(ctx.org())
        .bind(request.id)
        .bind(status)
        .bind(&ctx.principal().id)
        .bind(comment)
        .execute(&mut *tx)
        .await
        .map_err(map_db)?
        .rows_affected();
        if changed == 0 {
            return Err(AppPlatformError::Conflict(ALREADY_DECIDED.into()));
        }
        record_on(
            &mut tx,
            ctx,
            AuditEntry {
                action: AuditAction::AppInstallRequestDecide,
                object_type: "miniapp",
                object_id: &request.app_id.to_string(),
                decision: Decision::Allow,
                trace_id,
                metadata: serde_json::json!({
                    "request_id": request.id,
                    "name": request.app_name,
                    "version": request.app_version,
                    "requested_by": request.requested_by,
                    "status": status,
                }),
            },
            Chain::Yes,
        )
        .await
        .map_err(|e| AppPlatformError::Internal(format!("audit: {e}")))?;
        tx.commit().await.map_err(map_db)
    }

    /// 呼ぶ人の組織の申請を ID で引く。
    async fn request_by_id(
        &self,
        ctx: &AuthContext,
        id: Uuid,
    ) -> Result<Option<AppInstallRequest>, AppPlatformError> {
        let sql = format!(
            "SELECT {COLS} FROM app_install_request r \
             JOIN registry_entry e ON e.tenant_id = r.tenant_id AND e.id = r.registry_entry_id \
             WHERE r.tenant_id = $1 AND r.org = $2 AND r.id = $3"
        );
        let row: Option<Row> = sqlx::query_as(&sql)
            .bind(ctx.tenant_id())
            .bind(ctx.org())
            .bind(id)
            .fetch_optional(&self.db)
            .await
            .map_err(map_db)?;
        row.map(TryFrom::try_from).transpose()
    }

    /// 呼ぶ人が同じアプリを申請中なら、その申請。
    async fn pending_of_requester(
        &self,
        ctx: &AuthContext,
        name: &str,
    ) -> Result<Option<AppInstallRequest>, AppPlatformError> {
        let sql = format!(
            "SELECT {COLS} FROM app_install_request r \
             JOIN registry_entry e ON e.tenant_id = r.tenant_id AND e.id = r.registry_entry_id \
             WHERE r.tenant_id = $1 AND r.org = $2 AND r.requested_by = $3 AND r.app_name = $4 \
               AND r.status = 'pending'"
        );
        let row: Option<Row> = sqlx::query_as(&sql)
            .bind(ctx.tenant_id())
            .bind(ctx.org())
            .bind(&ctx.principal().id)
            .bind(name)
            .fetch_optional(&self.db)
            .await
            .map_err(map_db)?;
        row.map(TryFrom::try_from).transpose()
    }

    /// 呼ぶ人の組織のレジストリにある、コードアプリの版。
    async fn entry_in_org(
        &self,
        ctx: &AuthContext,
        name: &str,
        version: &str,
    ) -> Result<RegistryEntry, AppPlatformError> {
        sqlx::query_as(
            "SELECT id, artifact_kind, name, version, artifact_id, artifact_version, \
                    manifest_digest, publisher, trust_tier, yanked, created_at \
             FROM registry_entry \
             WHERE tenant_id = $1 AND org = $2 AND artifact_kind = $3 AND name = $4 AND version = $5",
        )
        .bind(ctx.tenant_id())
        .bind(ctx.org())
        .bind(KIND)
        .bind(name)
        .bind(version)
        .fetch_optional(&self.db)
        .await
        .map_err(map_db)?
        .ok_or(AppPlatformError::NotFound)
    }

    /// 呼ぶ人の組織に、そのアプリの有効なインストールがあるか。
    async fn installed_in_org(
        &self,
        ctx: &AuthContext,
        app_id: Uuid,
    ) -> Result<bool, AppPlatformError> {
        let (exists,): (bool,) = sqlx::query_as(
            "SELECT EXISTS (SELECT 1 FROM app_installation \
               WHERE tenant_id = $1 AND org = $2 AND app_id = $3 AND status = 'active')",
        )
        .bind(ctx.tenant_id())
        .bind(ctx.org())
        .bind(app_id)
        .fetch_one(&self.db)
        .await
        .map_err(map_db)?;
        Ok(exists)
    }

    /// 申請のアプリのうち、呼ぶ人が owner のもの。
    async fn owned_apps(
        &self,
        ctx: &AuthContext,
        items: &[AppInstallRequest],
    ) -> Result<std::collections::HashSet<Uuid>, AppPlatformError> {
        let apps = distinct_apps(items);
        if apps.is_empty() {
            return Ok(std::collections::HashSet::new());
        }
        let checks: Vec<CheckTuple> = apps
            .iter()
            .map(|id| CheckTuple {
                subject: ctx.subject(),
                relation: Relation::Owner,
                object: ctx.ns().artifact(&id.to_string()),
            })
            .collect();
        let allowed = self
            .authz
            .batch_check(&checks, Consistency::MinimizeLatency)
            .await
            .map_err(|e| AppPlatformError::Internal(format!("authz: {e}")))?;
        Ok(apps
            .into_iter()
            .zip(allowed)
            .filter_map(|(id, ok)| ok.then_some(id))
            .collect())
    }
}

/// 組織にもう入っているアプリへの申請（409 の文言・利用者に見せる）。
pub const ALREADY_INSTALLED: &str = "このアプリはもう組織に入っています。";
/// 決まった申請をもう一度決めようとした（409 の文言・利用者に見せる）。
pub const ALREADY_DECIDED: &str = "この申請はもう決まっています。";

/// 申請のアプリ（重ねない・順は最初に出た順）。
fn distinct_apps(items: &[AppInstallRequest]) -> Vec<Uuid> {
    let mut seen = std::collections::HashSet::new();
    items
        .iter()
        .filter_map(|r| seen.insert(r.app_id).then_some(r.app_id))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(app_id: Uuid) -> AppInstallRequest {
        AppInstallRequest {
            id: Uuid::new_v4(),
            app_name: "expense".into(),
            app_version: "1.0.0".into(),
            app_id,
            requested_by: "u".into(),
            reason: String::new(),
            status: InstallRequestStatus::Pending,
            decided_by: None,
            decided_at: None,
            decision_comment: String::new(),
            seen: false,
            created_at: Utc::now(),
        }
    }

    #[test]
    fn status_round_trips_and_rejects_unknown() {
        for (s, v) in [
            ("pending", InstallRequestStatus::Pending),
            ("approved", InstallRequestStatus::Approved),
            ("rejected", InstallRequestStatus::Rejected),
            ("withdrawn", InstallRequestStatus::Withdrawn),
        ] {
            assert_eq!(InstallRequestStatus::parse(s).unwrap(), v);
            assert_eq!(serde_json::to_value(v).unwrap(), serde_json::json!(s));
        }
        assert!(matches!(
            InstallRequestStatus::parse("other"),
            Err(AppPlatformError::Internal(_))
        ));
    }

    #[test]
    fn request_text_is_trimmed_and_bounded() {
        assert_eq!(
            normalize_request_text("  経費で使いたい \n").unwrap(),
            "経費で使いたい"
        );
        assert_eq!(normalize_request_text("").unwrap(), "");
        let long = "あ".repeat(MAX_REQUEST_TEXT + 1);
        assert!(matches!(
            normalize_request_text(&long),
            Err(AppPlatformError::Invalid(_))
        ));
        let edge = "あ".repeat(MAX_REQUEST_TEXT);
        assert_eq!(normalize_request_text(&edge).unwrap(), edge);
    }

    #[test]
    fn distinct_apps_keeps_first_order() {
        let a = Uuid::new_v4();
        let b = Uuid::new_v4();
        let items = vec![request(a), request(b), request(a)];
        assert_eq!(distinct_apps(&items), vec![a, b]);
        assert!(distinct_apps(&[]).is_empty());
    }

    #[test]
    fn row_maps_seen_and_status() {
        let row = Row {
            id: Uuid::new_v4(),
            app_name: "n".into(),
            app_version: "1.0.0".into(),
            app_id: Uuid::new_v4(),
            requested_by: "u".into(),
            reason: "r".into(),
            status: "rejected".into(),
            decided_by: Some("o".into()),
            decided_at: Some(Utc::now()),
            decision_comment: "c".into(),
            requester_seen_at: None,
            created_at: Utc::now(),
        };
        let r = AppInstallRequest::try_from(row).unwrap();
        assert_eq!(r.status, InstallRequestStatus::Rejected);
        assert!(!r.seen);
    }
}
