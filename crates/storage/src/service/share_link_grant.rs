//! StorageService: 共有リンク（#342）— redeem 台帳（grant）の管理。
//!
//! - [`StorageService::revoke_share_link_grant`] — owner による per-user 個別取消（#375・**durable**）。
//! - [`StorageService::reconcile_user_grants_for_link`] — リンク失効/期限失効時の参照カウント剥奪。
//! - [`StorageService::list_share_link_grants`] — redeem 済み user の owner 向け可視化（#369 C-3）。
//!
//! **中核の不変条件（#375）**:
//! ```text
//! node_share_link_grant の行が存在し revoked_at IS NULL  ⇔  その (link,user) の付与が live
//! via_link タプルが存在する                              ⇒  それを参照する live な台帳行が存在する
//! ```
//! 台帳を読むクエリはすべて `revoked_at IS NULL` で絞る（漏らすと剥奪漏れ＝fail-open）。
//!
//! **行を残す（ソフト失効）のは「リンクが active なまま特定 user を止める」個別取消だけ**。
//! これは再 redeem を拒否する deny 台帳として必要。リンク自体が失効/期限失効した場合は再 redeem が
//! 構造的に不可能（token 引きが active 述語を要求し、`extend_share_link` は失効リンクを戻せない）
//! なので deny 行は無意味 —— 行ごと削除して墓石を溜めない（Codex P2）。
//!
//! **deny のスコープは per-(link,user)**（per-(node,user) ではない）。owner がゴミ箱を押した意図は
//! 「このリンクはこの人向けではない」であって「この人をこの文書からブロックせよ」ではない。後者は
//! 否定 ACL であり、OpenFGA に否定が無い以上 redeem 経路でしか効かないため「明示共有では入れるのに
//! ブロックしたつもり」という危険な誤解を生む。#366 B-2（明示共有はリンク機構に触られない）にも反する。
//! 帰結として、あるリンクで取り消されたユーザーは**そのリンクでは二度と解錠できない**（un-revoke は
//! 設けない）。再度渡したければ owner は新しいリンクを発行する。

#[allow(clippy::wildcard_imports)]
use super::*;
use crate::audit::AuditAction;

use super::share_link_util::kind_of;
use crate::model::ShareLinkGrant;

/// grant 1 行（user_id・表示名・付与時刻）。owner 向け可視化に使う（#369 C-3）。
#[derive(sqlx::FromRow)]
struct GrantRow {
    user_id: String,
    display_name: Option<String>,
    granted_at: DateTime<Utc>,
}

/// 一覧の上限。無期限リンクで redeem 済みユーザーが増え続けても DB/メモリ/転送を抑える
/// （真の人数は `ShareLink.redeem_count` が持つ・上限超過分のページングは #369 follow-up）。
const SHARE_LINK_GRANTS_LIMIT: i64 = 500;

impl StorageService {
    /// 特定 user の redeem を個別に取り消す（owner 権限・#375）。当該 `(link,user)` の台帳行を
    /// **ソフト失効**させ、同 `(node,user,role)` を保持する他の live な grant が無ければ via_link
    /// タプルを剥奪する（参照カウント）。
    ///
    /// ソフト失効なので取消は **durable**: 対象ユーザーが同じ URL＋パスワードで再 redeem しても、
    /// redeem 側の条件付き upsert が revoked 行を復活させないため一律 `Forbidden` になる（#375）。
    /// 明示共有（viewer/editor）は別 relation なので決して剥奪されない（#366 B-2）。
    ///
    /// 組織を離れた人の片付けが行を消した user にも、有効なリンクなら取消済みの行を残す（以後は解錠できない）。
    /// 存在しない／既に取消済みの grant は冪等成功。リンクが無い／別テナントは存在秘匿の `Forbidden`。
    #[tracing::instrument(
        name = "storage.revoke_share_link_grant",
        skip_all,
        fields(tenant_id = ctx.tenant_id(), link_id = %link_id),
    )]
    pub async fn revoke_share_link_grant(
        &self,
        ctx: &AuthContext,
        link_id: Uuid,
        user_id: &str,
        trace_id: Option<&str>,
    ) -> Result<(), StorageError> {
        crate::span_err::storage(
            async {
                let Some((node_id, obj)) = self
                    .authorize_link_owner(
                        ctx,
                        link_id,
                        AuditAction::NodeShareLinkGrantRevoke,
                        trace_id,
                    )
                    .await?
                else {
                    return Err(StorageError::Forbidden);
                };
                let ns = ctx.ns();
                let now = Utc::now();

                let mut tx = self.db.begin().await?;
                self.lock_node(&mut tx, node_id).await?;

                // live な行だけをソフト失効し、剥奪対象の role を同時に取り出す（1 文・冪等）。
                // 2 度目以降は 0 行 → `None` → そのまま冪等成功。
                let grole: Option<String> = sqlx::query_scalar(
                    "UPDATE node_share_link_grant SET revoked_at = now() \
             WHERE link_id = $1 AND user_id = $2 AND tenant_id = $3 AND revoked_at IS NULL \
             RETURNING role",
                )
                .bind(link_id)
                .bind(user_id)
                .bind(ctx.tenant_id())
                .fetch_optional(&mut *tx)
                .await?;
                // live な行が無くても、組織を離れた人の片付け（`share_link_departed`）が先に行を消していることがある。その
                // ときは取消済みの行を作る（取消は片付けとの順に依らず durable）。解錠していない人・取消済みの人は 0 行で、
                // そのまま冪等成功。
                let grole = if let Some(role) = grole {
                    role
                } else if let Some(role) =
                    insert_denied_grant(&mut tx, ctx, link_id, user_id).await?
                {
                    role
                } else {
                    tx.rollback().await?;
                    return Ok(());
                };
                let Some(role) = ShareRole::parse(&grole) else {
                    return Err(StorageError::Integrity(format!(
                        "共有リンク grant の role が不正: {grole}"
                    )));
                };

                // 同 (node,user,role) を保持する **live な grant × active リンク** が残っていればタプルは
                // 消さない（参照カウント）。⚠️ 上の UPDATE を**同一 tx で先に**実行しているので、自分の行は
                // g.revoked_at IS NULL に引っ掛からず自然に除外される（だから link_id <> は要らない）。
                // 順序を入れ替えると自分を数えて remaining = 1 になり、タプルが永久に残る。
                let remaining: i64 = sqlx::query_scalar(
                    "SELECT COUNT(*) FROM node_share_link_grant g \
             JOIN node_share_link l ON l.link_id = g.link_id \
             WHERE g.node_id = $1 AND g.user_id = $2 AND g.role = $3 AND g.tenant_id = $4 \
               AND g.revoked_at IS NULL \
               AND l.revoked_at IS NULL AND (l.expires_at IS NULL OR l.expires_at > $5)",
                )
                .bind(node_id)
                .bind(user_id)
                .bind(&grole)
                .bind(ctx.tenant_id())
                .bind(now)
                .fetch_one(&mut *tx)
                .await?;
                if remaining == 0 {
                    // 最後の live grant → via_link を剥奪（失敗は ? 伝播で tx 巻き戻し＝fail-closed）。
                    // 剥奪は台帳 UPDATE の後・commit の前・ロック保持下で行う。commit 失敗時に補償が
                    // 要らないのは付与と非対称な点: 剥奪の失敗は「アクセスを失ったが台帳は live」＝
                    // fail-closed 方向で、本人が再 redeem すればタプルが張り直されて自己修復する。
                    self.authz
                        .delete_tuple(&ns.user(user_id), role.relation_via_link(), &obj)
                        .await?;
                }
                self.finalize_share_link_tx(
                    tx,
                    ctx,
                    node_id,
                    kind_of(&obj),
                    AuditAction::NodeShareLinkGrantRevoke,
                    json!({ "link_id": link_id, "user_id": user_id, "role": role,
                    "tuple_revoked": remaining == 0 }),
                    trace_id,
                )
                .await
            }
            .await,
        )
    }

    /// あるリンクの redeem 済み per-user タプルを参照カウントして剥奪する（失効/期限失効時）。
    ///
    /// (node,user,role) について**他に live な grant × active リンクが残っていれば FGA タプルは
    /// 消さず**、最後の 1 本なら剥奪する。FGA 剥奪に失敗したら `?` 伝播で tx を巻き戻す
    /// （fail-closed・失効を確定しない）。tx 内・`lock_node` 保持下で呼ぶこと。
    ///
    /// **このリンクの grant 行は（deny 行も含めて）削除する**。呼び出し規約として、呼び出し側は
    /// **同一 tx でリンクの `revoked_at` を確定させた後**に呼ぶ（`revoke_share_link` /
    /// `expire_node_links`）。失効したリンクは `extend_share_link` が `revoked_at IS NULL` しか
    /// 更新しないため二度と active に戻れず、token 引きも active 述語を要求するので**再 redeem が
    /// 構造的に不可能**。よって deny 台帳を残す意味が無く、残すと墓石が purge まで溜まる（Codex P2）。
    /// deny 台帳が要るのは「**リンクは active なまま**特定 user だけを止める」
    /// [`Self::revoke_share_link_grant`] の経路だけ。**例外は role が壊れてタプルを剥奪できなかった
    /// 行**で、これだけは削除せず残す（消すと孤児タプルが追跡不能になる・下記コメント参照）。
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn reconcile_user_grants_for_link(
        &self,
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
        ns: &Namespace<'_>,
        obj: &FgaObject,
        link_id: Uuid,
        node_id: Uuid,
        tenant_id: &str,
        now: DateTime<Utc>,
    ) -> Result<(), StorageError> {
        // 剥奪候補: このリンクの live grant（既に個別取消済みの行はタプルを手放しているので対象外）。
        let targets: Vec<(String, String)> = sqlx::query_as(
            "SELECT user_id, role FROM node_share_link_grant \
             WHERE link_id = $1 AND tenant_id = $2 AND revoked_at IS NULL",
        )
        .bind(link_id)
        .bind(tenant_id)
        .fetch_all(&mut **tx)
        .await?;
        if targets.is_empty() {
            return Ok(());
        }

        // 他 active リンクがまだ保持している (user, role) の集合を **1 クエリで**引く
        // （旧実装は候補ごとに COUNT を撃つ N+1 で、advisory lock 保持時間が解錠者数に比例した）。
        // ⚠️ `g.revoked_at IS NULL` は必須。落とすと他リンクで個別取消済みの行を「保持している」と
        // 数えてしまい、全リンク失効後も via_link タプルが残る（fail-open・#375 で最も危険な取り違え）。
        let held: Vec<(String, String)> = sqlx::query_as(
            "SELECT g.user_id, g.role FROM node_share_link_grant g \
             JOIN node_share_link l ON l.link_id = g.link_id \
             WHERE g.node_id = $1 AND g.tenant_id = $2 AND g.link_id <> $3 \
               AND g.revoked_at IS NULL \
               AND l.revoked_at IS NULL AND (l.expires_at IS NULL OR l.expires_at > $4) \
             GROUP BY g.user_id, g.role",
        )
        .bind(node_id)
        .bind(tenant_id)
        .bind(link_id)
        .bind(now)
        .fetch_all(&mut **tx)
        .await?;
        let held: std::collections::HashSet<(&str, &str)> =
            held.iter().map(|(u, r)| (u.as_str(), r.as_str())).collect();

        // role が壊れていてタプルを剥奪できなかった行（下の一括 DELETE から除外する）。
        let mut kept: Vec<&str> = Vec::new();
        for (user_id, grole) in &targets {
            let Some(role) = ShareRole::parse(grole) else {
                // 破損行は台帳に残す。消すと「剥奪されていない via_link タプル」を指す行が
                // 失われ、どこからも参照できない孤児タプル＝恒久 fail-open になる（このリンクは
                // 二度と active に戻らないので再 redeem による自己修復も起きない・CodeRabbit）。
                // ここで Integrity にして tx を巻き戻さないのは、1 行の破損でリンク失効そのものが
                // 永久に失敗し、他の解錠者のアクセスを剥奪できなくなる方が危険なため。
                kept.push(user_id.as_str());
                continue;
            };
            if held.contains(&(user_id.as_str(), grole.as_str())) {
                continue; // 他 active リンクが保持 → タプルは消さない（参照カウント）。
            }
            // 最後の live grant → via_link タプルを剥奪（#366・失敗は ? 伝播で tx 巻き戻し＝
            // fail-closed）。明示共有の viewer/editor は別 relation なので決して触れない。
            // FGA 呼び出しはタプル単位のまま（AuthzClient は単発 delete のみ公開）。
            self.authz
                .delete_tuple(&ns.user(user_id), role.relation_via_link(), obj)
                .await?;
        }

        // このリンクの台帳行を一括削除（上記の呼び出し規約によりリンクは恒久失効済み）。
        // 破損行だけは残す（`<> ALL` は空配列に対して真なので、通常系は全削除のまま）。
        sqlx::query(
            "DELETE FROM node_share_link_grant \
             WHERE link_id = $1 AND tenant_id = $2 AND user_id <> ALL($3)",
        )
        .bind(link_id)
        .bind(tenant_id)
        .bind(&kept)
        .execute(&mut **tx)
        .await?;
        Ok(())
    }

    /// リンクを redeem した user 一覧を返す（owner 権限・#369 C-3）。表示名は **同一 org** の
    /// `directory_user` から解決する（無ければ `None`）。broad リンクは台帳を持たないため常に空。
    /// 個別取消済み（`revoked_at IS NOT NULL`）は live でないので含めない —— 含めると owner が
    /// 取消に失敗したと誤認する。
    #[tracing::instrument(
        name = "storage.list_share_link_grants",
        skip_all,
        fields(tenant_id = ctx.tenant_id(), link_id = %link_id, count = tracing::field::Empty),
    )]
    pub async fn list_share_link_grants(
        &self,
        ctx: &AuthContext,
        link_id: Uuid,
        trace_id: Option<&str>,
    ) -> Result<Vec<ShareLinkGrant>, StorageError> {
        crate::span_err::storage(
            async {
                if self
                    .authorize_link_owner(
                        ctx,
                        link_id,
                        AuditAction::NodeShareLinkGrantsList,
                        trace_id,
                    )
                    .await?
                    .is_none()
                {
                    return Err(StorageError::Forbidden);
                }
                // 表示名解決は同一 org の directory_user に限定する（テナント内 org 越境で別 org の表示名を
                // 返さない・org は隔離境界・#371）。LEFT JOIN なので該当なしは user_id 表示へフォールバック。
                let rows: Vec<GrantRow> = sqlx::query_as(
                    "SELECT g.user_id, d.display_name, g.granted_at \
             FROM node_share_link_grant g \
             LEFT JOIN directory_user d \
               ON d.user_id = g.user_id AND d.tenant_id = g.tenant_id AND d.org = $3 \
             WHERE g.link_id = $1 AND g.tenant_id = $2 AND g.revoked_at IS NULL \
             ORDER BY g.granted_at DESC \
             LIMIT $4",
                )
                .bind(link_id)
                .bind(ctx.tenant_id())
                .bind(ctx.org())
                .bind(SHARE_LINK_GRANTS_LIMIT)
                .fetch_all(&self.db)
                .await?;
                tracing::Span::current().record("count", rows.len());
                Ok(rows
                    .into_iter()
                    .map(|r| ShareLinkGrant {
                        user_id: r.user_id,
                        display_name: r.display_name,
                        granted_at: r.granted_at,
                    })
                    .collect())
            }
            .await,
        )
    }
}

/// 片付け（`share_link_departed`）が行を消した人に、取消済みの台帳の行を作る（作ったら、その role）。
///
/// 片付けが消したかは、同じトランザクションで残した監査の行で確かめる（解錠したことの無い人には作らない）。行が
/// すでにあるか、リンクが有効でなければ `None`。
async fn insert_denied_grant(
    conn: &mut sqlx::PgConnection,
    ctx: &AuthContext,
    link_id: Uuid,
    user_id: &str,
) -> Result<Option<String>, StorageError> {
    authz::validate_user_id(user_id)
        .map_err(|e| StorageError::Invalid(format!("user_id が不正です: {e}")))?;
    Ok(sqlx::query_scalar(
        "INSERT INTO node_share_link_grant \
           (link_id, node_id, user_id, tenant_id, kind, role, revoked_at) \
         SELECT link_id, node_id, $2, tenant_id, kind, role, now() FROM node_share_link \
         WHERE link_id = $1 AND tenant_id = $3 AND org = $4 \
           AND password_hash IS NOT NULL \
           AND revoked_at IS NULL AND (expires_at IS NULL OR expires_at > now()) \
           AND EXISTS (SELECT 1 FROM audit_log a \
             WHERE a.tenant_id = $3 AND a.org = $4 \
               AND a.object_type = node_share_link.kind \
               AND a.object_id = node_share_link.node_id::text \
               AND a.action = $5 AND a.metadata ->> 'reason' = $6 \
               AND a.metadata ->> 'user_id' = $2 \
               AND a.metadata -> 'link_ids' @> to_jsonb($1::text)) \
         ON CONFLICT (link_id, user_id) DO NOTHING \
         RETURNING role",
    )
    .bind(link_id)
    .bind(user_id)
    .bind(ctx.tenant_id())
    .bind(ctx.org())
    .bind(AuditAction::NodeShareLinkGrantRevoke.as_str())
    .bind(super::share_link_departed::REASON)
    .fetch_optional(conn)
    .await?)
}
