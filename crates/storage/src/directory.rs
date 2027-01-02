//! ユーザーディレクトリ（共有ダイアログの相手検索）。Task 1.10 / #20。
//!
//! 設計上の不変条件:
//! - **テナント分離の pre-filter**: 検索は呼び出し元 [`AuthContext`] の `tenant_id`（＋ `org`）で
//!   必ず絞る。別テナントのユーザーは結果に出さない（SaaS 隔離境界＝`tenant_id`）。
//! - **全件取得の禁止**: keyset カーソル（`email, user_id`）＋ limit クランプで無限スクロール。
//! - これは検索可能なプロフィール（email / 表示名）の最小射影。正本のユーザー provisioning
//!   （Keycloak 同期・部署/ロール）は SAAS.2 / #76。dev では `dev_seed` が投入する。

use authz::AuthContext;
use sqlx::PgPool;

use crate::{error::StorageError, model::ShareTarget};

pub mod admin;
mod membership;
mod share_profiles;

pub use membership::DirectoryEntry;
pub(crate) use share_profiles::resolve_share_profiles;
pub use share_profiles::{PrincipalProfile, ShareProfiles};

/// 1 ページの既定件数（呼び出し側が未指定のとき）。
pub const DEFAULT_SEARCH_LIMIT: usize = 20;
/// 1 ページの最大件数（全件取得を防ぐ上限）。
const MAX_SEARCH_LIMIT: usize = 50;

/// 検索結果の 1 ユーザー（共有相手候補）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirectoryUser {
    /// OIDC `sub`（共有 tuple の `user:<id>` に使う）。
    pub id: String,
    pub email: String,
    pub display_name: String,
}

/// 検索の 1 ページ（テナント＋org スコープ済み）。
#[derive(Debug)]
pub struct DirectoryPage {
    pub items: Vec<DirectoryUser>,
    /// 続きがあれば次回 `cursor` に渡す値（末尾なら `None`）。
    pub next_cursor: Option<String>,
}

#[derive(sqlx::FromRow)]
struct DirectoryRow {
    user_id: String,
    email: String,
    display_name: String,
}

/// 検索結果の 1 ロール/部署（共有相手候補）。#76。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirectoryRole {
    /// role/group id（共有 tuple の `role:<tenant>|<id>#member` に使う）。
    pub id: String,
    pub display_name: String,
}

/// ロール検索の 1 ページ（テナント＋org スコープ済み）。
#[derive(Debug)]
pub struct DirectoryRolePage {
    pub items: Vec<DirectoryRole>,
    pub next_cursor: Option<String>,
}

#[derive(sqlx::FromRow)]
struct DirectoryRoleRow {
    role_id: String,
    display_name: String,
}

/// ユーザーディレクトリのリポジトリ（Postgres backing）。
pub struct DirectoryStore {
    db: PgPool,
}

/// 共有先 id の形の検証。subject 識別子（`user:<tenant>|<id>` / `role:<tenant>|<id>#member`）を壊す・
/// 曖昧にする id を弾く。文字ポリシーの正本は [`authz::validate_local_id`]（`:`/`#`＝型/userset 区切り・
/// `|`＝tenant 名前空間区切り・制御文字・空を拒否。単一定義・#91 M-3）。前後空白の拒否（trim で往復が変わる混乱の
/// 防止）だけは共有 API 固有のルールとしてここで足す。
///
/// 相手が名簿にいるかは見ない（共有は [`DirectoryStore::ensure_shareable`]・解除はこの形の検証だけ）。
pub fn validate_share_id(target: &ShareTarget) -> Result<(), StorageError> {
    let (ShareTarget::User { id } | ShareTarget::Role { id }) = target;
    if id != id.trim() {
        return Err(StorageError::Invalid(
            "共有先 id の前後に空白は使えません".into(),
        ));
    }
    authz::validate_local_id(id)
        .map_err(|violation| StorageError::Invalid(format!("共有先 id が不正です: {violation}")))
}

impl DirectoryStore {
    pub fn new(db: PgPool) -> Self {
        Self { db }
    }

    /// dev seed 用の冪等 upsert（テナント＋ユーザー単位）。
    pub async fn upsert_user(
        &self,
        user_id: &str,
        tenant_id: &str,
        org: &str,
        email: &str,
        display_name: &str,
    ) -> Result<(), StorageError> {
        sqlx::query(
            "INSERT INTO directory_user (user_id, tenant_id, org, email, display_name) \
             VALUES ($1, $2, $3, $4, $5) \
             ON CONFLICT (tenant_id, user_id) DO UPDATE \
               SET org = excluded.org, email = excluded.email, \
                   display_name = excluded.display_name, updated_at = now()",
        )
        .bind(user_id)
        .bind(tenant_id)
        .bind(org)
        .bind(email)
        .bind(display_name)
        .execute(&self.db)
        .await
        .map_err(StorageError::Db)?;
        Ok(())
    }

    /// ログインしたユーザーをディレクトリに載せる（無ければ作る・あれば org と email を最新に）。
    ///
    /// 表示名は既にあれば変えない（管理者の作成や dev seed が入れた名前を、IdP に名前のクレームが
    /// 無いときの仮の名前で上書きしない）。新規は email の @ より前（email も無ければ sub）を仮に使う。
    /// 共有ダイアログの相手検索と、AI 活用分析の対象者（在籍者）の材料になる。
    /// 新しく載せたときだけ `true` を返す。
    pub async fn ensure_user(
        &self,
        user_id: &str,
        tenant_id: &str,
        org: &str,
        email: Option<&str>,
    ) -> Result<bool, StorageError> {
        let email = email.map(str::trim).filter(|e| !e.is_empty());
        let display = email
            .and_then(|e| e.split('@').next())
            .filter(|n| !n.is_empty())
            .unwrap_or(user_id);
        let inserted: Option<bool> = sqlx::query_scalar(
            "INSERT INTO directory_user (user_id, tenant_id, org, email, display_name) \
             VALUES ($1, $2, $3, COALESCE($4, $1), $5) \
             ON CONFLICT (tenant_id, user_id) DO UPDATE \
               SET org = excluded.org, \
                   email = COALESCE($4, directory_user.email), updated_at = now() \
               WHERE directory_user.org IS DISTINCT FROM excluded.org \
                  OR ($4::text IS NOT NULL AND directory_user.email IS DISTINCT FROM $4) \
             RETURNING (xmax = 0)",
        )
        .bind(user_id)
        .bind(tenant_id)
        .bind(org)
        .bind(email)
        .bind(display)
        .fetch_optional(&self.db)
        .await
        .map_err(StorageError::Db)?;
        // 変更が無ければ行は返らない。返ったら xmax = 0 が新規作成。
        Ok(inserted.unwrap_or(false))
    }

    /// テナント（＋ org）スコープのユーザー検索。自分自身は除外。
    ///
    /// `query` は email / 表示名の部分一致（ILIKE）。空文字は同テナントの先頭ページを返す
    /// （初期表示の候補一覧に使える）。keyset `(email, user_id)` 昇順でページングする。
    pub async fn search(
        &self,
        ctx: &AuthContext,
        query: &str,
        cursor: Option<&str>,
        limit: usize,
    ) -> Result<DirectoryPage, StorageError> {
        let limit = limit.clamp(1, MAX_SEARCH_LIMIT);
        let pattern = format!("%{}%", escape_like(query.trim()));
        let (after_email, after_id) = match cursor {
            Some(c) => {
                let (email, id) = decode_cursor(c)?;
                (Some(email), Some(id))
            }
            None => (None, None),
        };

        // limit+1 件引いて「続きがあるか」を判定する（余分な COUNT を避ける）。
        let rows: Vec<DirectoryRow> = sqlx::query_as(
            "SELECT user_id, email, display_name FROM directory_user \
             WHERE tenant_id = $1 AND org = $2 AND user_id <> $3 \
               AND (email ILIKE $4 ESCAPE '\\' OR display_name ILIKE $4 ESCAPE '\\') \
               AND ($5::text IS NULL OR (email, user_id) > ($5, $6)) \
             ORDER BY email, user_id LIMIT $7",
        )
        .bind(ctx.tenant_id())
        .bind(ctx.org())
        .bind(&ctx.principal().id)
        .bind(&pattern)
        .bind(after_email.as_deref())
        .bind(after_id.as_deref())
        .bind(limit as i64 + 1)
        .fetch_all(&self.db)
        .await
        .map_err(StorageError::Db)?;

        let has_more = rows.len() > limit;
        let items: Vec<DirectoryUser> = rows
            .into_iter()
            .take(limit)
            .map(|r| DirectoryUser {
                id: r.user_id,
                email: r.email,
                display_name: r.display_name,
            })
            .collect();
        let next_cursor = if has_more {
            items.last().map(|u| encode_cursor(&u.email, &u.id))
        } else {
            None
        };
        Ok(DirectoryPage { items, next_cursor })
    }

    /// ユーザー id 群 → 表示名の一括解決（更新者/作成者/版 author の表出用・Task 11P.10）。
    ///
    /// テナント（＋ org）で必ず絞る（別テナントの表示名を漏らさない）。ディレクトリに
    /// 無い id（AI エージェント主体など）は結果に含めない＝呼び出し側でフォールバックする。
    /// N+1 を避けるため `= ANY($ids)` の 1 クエリで引く。
    pub async fn resolve_display_names(
        &self,
        ctx: &AuthContext,
        ids: &[String],
    ) -> Result<std::collections::HashMap<String, String>, StorageError> {
        if ids.is_empty() {
            return Ok(std::collections::HashMap::new());
        }
        let mut tx = crate::db_tenant::begin_tenant_tx(&self.db, ctx.tenant()).await?;
        let rows: Vec<(String, String)> = sqlx::query_as(
            "SELECT user_id, display_name FROM directory_user \
             WHERE tenant_id = $1 AND org = $2 AND user_id = ANY($3)",
        )
        .bind(ctx.tenant_id())
        .bind(ctx.org())
        .bind(ids)
        .fetch_all(&mut *tx)
        .await
        .map_err(StorageError::Db)?;
        tx.commit().await?;
        Ok(rows.into_iter().collect())
    }

    /// 共有相手群（user / role）の表示名（user は email も）を 1 クエリで一括解決する（#741）。
    ///
    /// テナント（＋ org）で必ず絞る。別テナント・未登録の相手は [`ShareProfiles::get`] が空を返す。
    pub async fn resolve_share_profiles<'a>(
        &self,
        ctx: &AuthContext,
        targets: impl IntoIterator<Item = &'a ShareTarget>,
    ) -> Result<ShareProfiles, StorageError> {
        resolve_share_profiles(&self.db, ctx, targets).await
    }

    /// 共有の相手（人・部署）が、呼ぶ人の組織の名簿にいるかを確かめる（いなければ [`StorageError::Invalid`]）。
    ///
    /// 共有は同じ組織の中だけ（PIT-45）。会話・アーティファクト・ファイルとフォルダの共有が、権限を書く前に呼ぶ。
    /// 共有の解除では呼ばない（名簿から消えた相手の権限も外せるように）。id の形も確かめる（[`validate_share_id`]）。
    pub async fn ensure_shareable(
        &self,
        ctx: &AuthContext,
        target: &ShareTarget,
    ) -> Result<(), StorageError> {
        validate_share_id(target)?;
        let (exists, missing) = match target {
            ShareTarget::User { id } => (
                self.user_exists(ctx, id).await?,
                "共有先のユーザーが見つかりません",
            ),
            ShareTarget::Role { id } => (
                self.role_exists(ctx, id).await?,
                "共有先の部署（ロール）が見つかりません",
            ),
        };
        if exists {
            Ok(())
        } else {
            Err(StorageError::Invalid(missing.into()))
        }
    }

    /// ユーザーがテナント（＋ org）内に存在するか（Task 9.2 の user 参照整合検証）。
    pub async fn user_exists(
        &self,
        ctx: &AuthContext,
        user_id: &str,
    ) -> Result<bool, StorageError> {
        let exists: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM directory_user \
             WHERE tenant_id = $1 AND org = $2 AND user_id = $3)",
        )
        .bind(ctx.tenant_id())
        .bind(ctx.org())
        .bind(user_id)
        .fetch_one(&self.db)
        .await
        .map_err(StorageError::Db)?;
        Ok(exists)
    }

    /// ロール/部署がテナント（＋ org）内に存在するか（Task 9.2 の role 参照整合検証）。
    pub async fn role_exists(
        &self,
        ctx: &AuthContext,
        role_id: &str,
    ) -> Result<bool, StorageError> {
        let exists: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM directory_role \
             WHERE tenant_id = $1 AND org = $2 AND role_id = $3)",
        )
        .bind(ctx.tenant_id())
        .bind(ctx.org())
        .bind(role_id)
        .fetch_one(&self.db)
        .await
        .map_err(StorageError::Db)?;
        Ok(exists)
    }

    /// role/部署の冪等 upsert（テナント＋role 単位）。ログイン時 claim 同期・dev_seed 用。
    pub async fn upsert_role(
        &self,
        role_id: &str,
        tenant_id: &str,
        org: &str,
        display_name: &str,
    ) -> Result<(), StorageError> {
        // querylint: allow(scope/column-write, scope/conflict-target) 検証済みIdP claimsが同一tenant内ロールの所属orgを更新する既存仕様。管理ロールのorg移動は予約行のFKで拒否する。
        sqlx::query(
            "INSERT INTO directory_role (role_id, tenant_id, org, display_name) \
             VALUES ($1, $2, $3, $4) \
             ON CONFLICT (tenant_id, role_id) DO UPDATE \
               SET org = excluded.org, display_name = CASE WHEN EXISTS( \
               SELECT 1 FROM directory_managed_role m WHERE m.tenant_id = $2 \
                AND m.org = $3 AND m.role_id = $1) THEN directory_role.display_name \
                ELSE excluded.display_name END, updated_at = now()",
        )
        .bind(role_id)
        .bind(tenant_id)
        .bind(org)
        .bind(display_name)
        .execute(&self.db)
        .await
        .map_err(StorageError::Db)?;
        Ok(())
    }

    /// role/部署の台帳の行が無ければ足す（あれば何も変えない・表示名と作成日時を保つ）。足した行の数を返す。
    ///
    /// ログイン時の claim 同期が、メンバーのタプルが既にあるロールの欠けた行を戻すのに使う（BUG-270）。表示名は
    /// [`Self::upsert_role`] と同じくロール ID にする。1 回の文でまとめて足す（ロールの数だけ往復しない）。
    pub async fn ensure_roles(
        &self,
        tenant_id: &str,
        org: &str,
        role_ids: &[String],
    ) -> Result<u64, StorageError> {
        if role_ids.is_empty() {
            return Ok(0);
        }
        let done = sqlx::query(
            "INSERT INTO directory_role (role_id, tenant_id, org, display_name) \
             SELECT r, $2, $3, r FROM unnest($1::text[]) AS r \
             ON CONFLICT (tenant_id, role_id) DO NOTHING",
        )
        .bind(role_ids)
        .bind(tenant_id)
        .bind(org)
        .execute(&self.db)
        .await
        .map_err(StorageError::Db)?;
        Ok(done.rows_affected())
    }

    /// 持ち主の組織が決まっているロール（所属グループから来た部署）の台帳の行を、無ければ足し、組織が `org` と違えば
    /// `org` に直す（表示名と作成日時は変えない）。足したか直した行の数を返す。
    ///
    /// ログイン時の claim 同期が、メンバーのタプルが既にある部署に使う（[`Self::ensure_roles`] の部署の版）。前は
    /// [`Self::upsert_role`] が付けた人の組織で行を書き換えていたので、ほかの組織の部署がその組織の検索と
    /// [`Self::role_exists`] に出ていた。その行を、部署の人の次のログインで直す。
    pub async fn ensure_group_roles(
        &self,
        tenant_id: &str,
        org: &str,
        role_ids: &[String],
    ) -> Result<u64, StorageError> {
        if role_ids.is_empty() {
            return Ok(0);
        }
        let done = sqlx::query(
            "INSERT INTO directory_role (role_id, tenant_id, org, display_name) \
             SELECT r, $2, $3, r FROM unnest($1::text[]) AS r \
             ON CONFLICT (tenant_id, role_id) DO UPDATE \
               SET org = excluded.org, updated_at = now() \
               WHERE directory_role.org <> excluded.org",
        )
        .bind(role_ids)
        .bind(tenant_id)
        .bind(org)
        .execute(&self.db)
        .await
        .map_err(StorageError::Db)?;
        Ok(done.rows_affected())
    }

    /// テナントのロールの台帳の組織（`(role_id, org)`・行の無いロールは入らない）。
    pub async fn role_orgs(
        &self,
        tenant_id: &str,
        role_ids: &[String],
    ) -> Result<Vec<(String, String)>, StorageError> {
        if role_ids.is_empty() {
            return Ok(Vec::new());
        }
        sqlx::query_as(
            "SELECT role_id, org FROM directory_role \
             WHERE tenant_id = $1 AND role_id = ANY($2)",
        )
        .bind(tenant_id)
        .bind(role_ids)
        .fetch_all(&self.db)
        .await
        .map_err(StorageError::Db)
    }

    /// 利用者の部署（ロール）の写しを、claims から作ったあるべき集合で置き換える（#751）。
    ///
    /// 正本は IdP claims → OpenFGA の role タプル（ログイン時の同期）。AI 活用分析の集計が
    /// 集計のたびに OpenFGA を引かないよう（PIT-18）、同期と同じ集合を DB にも持つ。
    /// `roles` は `(role_id, groups 由来か)`。1 トランザクションで消して入れ直す。
    pub async fn replace_user_roles(
        &self,
        tenant_id: &str,
        org: &str,
        user_id: &str,
        roles: &[(String, bool)],
    ) -> Result<(), StorageError> {
        let mut tx = self.db.begin().await.map_err(StorageError::Db)?;
        sqlx::query("DELETE FROM directory_user_role WHERE tenant_id = $1 AND user_id = $2")
            .bind(tenant_id)
            .bind(user_id)
            .execute(&mut *tx)
            .await
            .map_err(StorageError::Db)?;
        let role_ids: Vec<&str> = roles.iter().map(|(id, _)| id.as_str()).collect();
        let sources: Vec<&str> = roles
            .iter()
            .map(|(_, group)| if *group { "group" } else { "role" })
            .collect();
        sqlx::query(
            "INSERT INTO directory_user_role (tenant_id, org, user_id, role_id, source) \
             SELECT $1, $2, $3, r.role_id, r.source \
             FROM unnest($4::text[], $5::text[]) AS r(role_id, source) \
             ON CONFLICT (tenant_id, user_id, role_id) DO NOTHING",
        )
        .bind(tenant_id)
        .bind(org)
        .bind(user_id)
        .bind(role_ids)
        .bind(sources)
        .execute(&mut *tx)
        .await
        .map_err(StorageError::Db)?;
        tx.commit().await.map_err(StorageError::Db)
    }

    /// テナント（＋ org）スコープのロール/部署検索（共有ダイアログのオートコンプリート）。
    ///
    /// `query` は role_id / 表示名の部分一致（ILIKE）。空文字は先頭ページを返す。
    /// keyset `(display_name, role_id)` 昇順でページングする。
    pub async fn search_roles(
        &self,
        ctx: &AuthContext,
        query: &str,
        cursor: Option<&str>,
        limit: usize,
    ) -> Result<DirectoryRolePage, StorageError> {
        let limit = limit.clamp(1, MAX_SEARCH_LIMIT);
        let pattern = format!("%{}%", escape_like(query.trim()));
        let (after_name, after_id) = match cursor {
            Some(c) => {
                let (name, id) = decode_cursor(c)?;
                (Some(name), Some(id))
            }
            None => (None, None),
        };

        let rows: Vec<DirectoryRoleRow> = sqlx::query_as(
            "SELECT role_id, display_name FROM directory_role \
             WHERE tenant_id = $1 AND org = $2 \
               AND (role_id ILIKE $3 ESCAPE '\\' OR display_name ILIKE $3 ESCAPE '\\') \
               AND ($4::text IS NULL OR (display_name, role_id) > ($4, $5)) \
             ORDER BY display_name, role_id LIMIT $6",
        )
        .bind(ctx.tenant_id())
        .bind(ctx.org())
        .bind(&pattern)
        .bind(after_name.as_deref())
        .bind(after_id.as_deref())
        .bind(limit as i64 + 1)
        .fetch_all(&self.db)
        .await
        .map_err(StorageError::Db)?;

        let has_more = rows.len() > limit;
        let items: Vec<DirectoryRole> = rows
            .into_iter()
            .take(limit)
            .map(|r| DirectoryRole {
                id: r.role_id,
                display_name: r.display_name,
            })
            .collect();
        let next_cursor = if has_more {
            items.last().map(|r| encode_cursor(&r.display_name, &r.id))
        } else {
            None
        };
        Ok(DirectoryRolePage { items, next_cursor })
    }
}

/// ILIKE のワイルドカード（`%` `_`）とエスケープ文字（`\`）を無害化する。
/// `ESCAPE '\'` と併用し、ユーザー入力がパターンメタ文字として効かないようにする。
pub fn escape_like(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        if matches!(ch, '\\' | '%' | '_') {
            out.push('\\');
        }
        out.push(ch);
    }
    out
}

/// keyset カーソルを `(email, user_id)` から組み立てる。
/// email / user_id は改行を含まないため `\n` 区切りで一意に復元できる。
fn encode_cursor(email: &str, user_id: &str) -> String {
    hex::encode(format!("{email}\n{user_id}").as_bytes())
}

/// [`encode_cursor`] の逆。壊れたカーソルは `Invalid`（panic しない）。
fn decode_cursor(cursor: &str) -> Result<(String, String), StorageError> {
    let invalid = || StorageError::Invalid("カーソルが不正です".into());
    let bytes = hex::decode(cursor).map_err(|_| invalid())?;
    let text = String::from_utf8(bytes).map_err(|_| invalid())?;
    let (email, user_id) = text.split_once('\n').ok_or_else(invalid)?;
    Ok((email.to_string(), user_id.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cursor_round_trips() {
        let c = encode_cursor(
            "alice@a-corp.example.com",
            "00000000-0000-0000-0000-000000000001",
        );
        let (email, id) = decode_cursor(&c).unwrap();
        assert_eq!(email, "alice@a-corp.example.com");
        assert_eq!(id, "00000000-0000-0000-0000-000000000001");
    }

    #[test]
    fn cursor_rejects_garbage() {
        assert!(decode_cursor("zzzz").is_err());
        assert!(decode_cursor(&hex::encode("no-newline")).is_err());
    }

    #[test]
    fn escape_like_neutralizes_wildcards() {
        assert_eq!(escape_like("a%b_c\\d"), "a\\%b\\_c\\\\d");
        assert_eq!(escape_like("plain"), "plain");
    }

    #[test]
    fn validate_share_id_rejects_bad_ids() {
        // user / role とも同一ルール。正常系（role は AD group 由来の `/` を含んでも可）。
        assert!(validate_share_id(&ShareTarget::User { id: "alice".into() }).is_ok());
        assert!(validate_share_id(&ShareTarget::Role { id: "sales".into() }).is_ok());
        assert!(validate_share_id(&ShareTarget::Role {
            id: "sales/team-1".into()
        })
        .is_ok());
        // 異常系（`|`＝tenant 区切りも拒否）。
        for bad in ["", " alice", "alice ", "a:b", "a#member", "a|b", "bad\nid"] {
            assert!(
                validate_share_id(&ShareTarget::User { id: bad.into() }).is_err(),
                "user should reject {bad:?}"
            );
            assert!(
                validate_share_id(&ShareTarget::Role { id: bad.into() }).is_err(),
                "role should reject {bad:?}"
            );
        }
    }
}
