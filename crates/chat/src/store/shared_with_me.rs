//! `ChatStore`: 自分に共有された会話の一覧（shiki-platform#649）。
//!
//! ドライブの「共有されたもの」（`storage` の `service/shared_list.rs`）と同じ決まりで引く。
//!
//! 1. OpenFGA の ListObjects（thread の viewer の実効集合・ロールへの共有込み）で id を引く。
//! 2. DB で組織・テナントの生きている会話のうち自分が持ち主でないものに絞り、`(updated_at, id)` の降順で 1 ページ解決する。
//! 3. 返す直前に、ページの会話の viewer・commenter・editor をまとめて問う（BatchCheck・強整合）。見られない会話は落とし、
//!    自分の権限（[`SharedThread::my_role`]）もこの答えで決める。会話ごとの問い合わせはしない。
//!
//! ListObjects の応答が上限に届いたら（[`authz::visible::list_may_be_cut`]）集合を正にせず、DB の候補を並びの順に
//! [`SHARED_SCAN_CHUNK`] 件ずつ引いて BatchCheck で絞る。問うた数が [`SHARED_SCAN_MAX_CHECKS`] に
//! 届いた塊で止め（上の 3 の確かめは数えない）、見つけた分と続きの位置を返す（ページが `limit` より少なくても、空でも続きがある）。続きの位置は見えない会話を
//! 指しうるので、API がテナントに束縛して暗号化する。

use std::collections::HashSet;

use authz::{visible, AuthContext, Consistency, FgaObject, ObjectType, Relation};
use chrono::{DateTime, Utc};
use serde_json::json;
use storage::audit::{AuditAction, AuditEntry, Decision};
use storage::{SharedPosition, SHARED_SCAN_CHUNK, SHARED_SCAN_MAX_CHECKS};
use uuid::Uuid;

use super::threads::{map_db, map_storage};
use super::ChatStore;
use crate::model::ThreadRole;
use crate::ChatError;

/// DB の候補を並びの順に引く文（ListObjects が上限に届いた経路）。
///
/// 引数は `$1` = tenant_id・`$2` = org・`$3` = 自分・`$4`・`$5` = 続きの位置（無ければ NULL）・`$6` = 件数。並びの索引
/// （migration 0182 の `thread_shared_scan_idx`）を逆にたどって打ち切る前提で、計画の回帰テストが EXPLAIN する。
pub const SHARED_THREAD_SCAN_SQL: &str = "SELECT id, title, owner, updated_at FROM thread \
     WHERE tenant_id = $1 AND org = $2 AND owner <> $3 AND deleted_at IS NULL \
       AND ($4::timestamptz IS NULL OR (updated_at, id) < ($4::timestamptz, $5)) \
     ORDER BY updated_at DESC, id DESC LIMIT $6";

/// 自分に共有された会話 1 件（一覧に出す分だけ。由来の文書の名前や生成の状態は持たない）。
#[derive(Debug, Clone)]
pub struct SharedThread {
    pub id: Uuid,
    pub title: String,
    /// 持ち主の principal id（表示名は API がディレクトリから引く）。
    pub owner: String,
    /// 自分の実効の権限（直接の共有とロールへの共有のうち、いちばん強いもの）。
    pub my_role: ThreadRole,
    pub updated_at: DateTime<Utc>,
}

/// [`ChatStore::list_shared_with_me`] の 1 ページ。
#[derive(Debug, Clone)]
pub struct SharedThreadPage {
    pub items: Vec<SharedThread>,
    /// 続きの位置（`None` は終わり）。見えない会話を指しうるので、そのまま外へ出さない。
    pub next: Option<SharedPosition>,
}

#[derive(sqlx::FromRow)]
struct SharedRow {
    id: Uuid,
    title: String,
    owner: String,
    updated_at: DateTime<Utc>,
}

impl SharedRow {
    fn position(&self) -> SharedPosition {
        SharedPosition {
            updated_at: self.updated_at,
            id: self.id,
        }
    }
}

type Found = (Vec<SharedRow>, Option<SharedPosition>);

impl ChatStore {
    /// 自分に共有された会話の一覧（自分が持ち主の会話を除く・更新の新しい順・[モジュール文書](self)）。
    ///
    /// `after` は前のページの [`SharedThreadPage::next`]。
    pub async fn list_shared_with_me(
        &self,
        ctx: &AuthContext,
        after: Option<SharedPosition>,
        limit: usize,
        trace_id: Option<&str>,
    ) -> Result<SharedThreadPage, ChatError> {
        let limit = limit.clamp(1, 100);
        let objects = self
            .authz
            .list_objects(&ctx.subject(), Relation::Viewer, ObjectType::Thread)
            .await
            .map_err(|e| map_authz(&e))?;
        // 別テナントの id は strip_object_id が弾く（DB の tenant_id・org の条件と二重の防御）。
        let ns = ctx.ns();
        let known: Vec<Uuid> = objects
            .iter()
            .filter_map(|o| o.split_once(':'))
            .filter_map(|(_, id)| ns.strip_object_id(id))
            .filter_map(|id| Uuid::parse_str(id).ok())
            .collect();
        let (rows, next) = if visible::list_may_be_cut(objects.len()) {
            self.scan_shared_threads(ctx, after, limit, known).await?
        } else {
            self.shared_threads_in_set(ctx, after, limit, &known)
                .await?
        };
        let items = self.with_my_role(ctx, rows).await?;
        self.audit
            .record(
                ctx,
                AuditEntry {
                    action: AuditAction::ThreadSharedWithMeList,
                    object_type: "organization",
                    object_id: ctx.org(),
                    decision: Decision::Allow,
                    trace_id,
                    metadata: json!({ "count": items.len() }),
                },
            )
            .await
            .map_err(map_storage)?;
        Ok(SharedThreadPage { items, next })
    }

    /// ListObjects が上限より少なく返したときの経路: 見られる会話の id を DB で 1 ページ解決する。
    async fn shared_threads_in_set(
        &self,
        ctx: &AuthContext,
        after: Option<SharedPosition>,
        limit: usize,
        ids: &[Uuid],
    ) -> Result<Found, ChatError> {
        if ids.is_empty() {
            return Ok((Vec::new(), None));
        }
        let rows: Vec<SharedRow> = sqlx::query_as(
            "SELECT id, title, owner, updated_at FROM thread \
             WHERE id = ANY($7) AND tenant_id = $1 AND org = $2 AND owner <> $3 AND deleted_at IS NULL \
               AND ($4::timestamptz IS NULL OR (updated_at, id) < ($4::timestamptz, $5)) \
             ORDER BY updated_at DESC, id DESC LIMIT $6",
        )
        .bind(ctx.tenant_id())
        .bind(ctx.org())
        .bind(&ctx.principal().id)
        .bind(after.map(|p| p.updated_at))
        .bind(after.map(|p| p.id))
        .bind(i64::try_from(limit).unwrap_or(100))
        .bind(ids)
        .fetch_all(&self.db)
        .await
        .map_err(map_db)?;
        let next = if rows.len() == limit {
            rows.last().map(SharedRow::position)
        } else {
            None
        };
        Ok((rows, next))
    }

    /// ListObjects が上限に届いたときの経路。`known` は ListObjects が返した分で、ここでは問わない
    /// （返す直前に [`Self::with_my_role`] が確かめる）。
    async fn scan_shared_threads(
        &self,
        ctx: &AuthContext,
        after: Option<SharedPosition>,
        limit: usize,
        known: Vec<Uuid>,
    ) -> Result<Found, ChatError> {
        let known: HashSet<Uuid> = known.into_iter().collect();
        let mut picked: Vec<SharedRow> = Vec::new();
        let mut at = after;
        let mut checks = 0usize;
        loop {
            let chunk: Vec<SharedRow> = sqlx::query_as(SHARED_THREAD_SCAN_SQL)
                .bind(ctx.tenant_id())
                .bind(ctx.org())
                .bind(&ctx.principal().id)
                .bind(at.map(|p| p.updated_at))
                .bind(at.map(|p| p.id))
                .bind(SHARED_SCAN_CHUNK)
                .fetch_all(&self.db)
                .await
                .map_err(map_db)?;
            let exhausted = chunk.len() < usize::try_from(SHARED_SCAN_CHUNK).unwrap_or(200);
            let ask: Vec<FgaObject> = chunk
                .iter()
                .filter(|r| !known.contains(&r.id))
                .map(|r| ctx.ns().thread(&r.id.to_string()))
                .collect();
            checks += ask.len();
            let mut held = visible::holds_any(
                self.authz.as_ref(),
                &ctx.subject(),
                &[Relation::Viewer],
                &ask,
                Consistency::HigherConsistency,
            )
            .await
            .map_err(|e| map_authz(&e))?
            .into_iter();
            at = chunk.last().map(SharedRow::position).or(at);
            for r in chunk {
                if !(known.contains(&r.id) || held.next().unwrap_or(false)) {
                    continue;
                }
                picked.push(r);
                if picked.len() >= limit {
                    // 最後に選んだものの後ろから続ける（その後ろの候補は次のページで問い直す）。
                    let next = picked.last().map(SharedRow::position);
                    return Ok((picked, next));
                }
            }
            if exhausted {
                return Ok((picked, None));
            }
            if checks >= SHARED_SCAN_MAX_CHECKS {
                tracing::warn!(
                    checks,
                    found = picked.len(),
                    "共有された会話: OpenFGA に問う数の上限に届いたので、見つけた分と続きの位置を返す"
                );
                return Ok((picked, at));
            }
        }
    }

    /// 返す直前の確かめ（強整合）。見られない会話を落とし、残りに自分の権限を付ける。
    async fn with_my_role(
        &self,
        ctx: &AuthContext,
        rows: Vec<SharedRow>,
    ) -> Result<Vec<SharedThread>, ChatError> {
        // 強い順（最初に持っていたものが自分の権限）。
        const ROLES: [ThreadRole; 3] = [
            ThreadRole::Editor,
            ThreadRole::Commenter,
            ThreadRole::Viewer,
        ];
        let subject = ctx.subject();
        // (会話, 権限) の組を 1 つの並びにして 1 回で問う。
        let items: Vec<authz::CheckTuple> = rows
            .iter()
            .flat_map(|r| {
                let object = ctx.ns().thread(&r.id.to_string());
                let subject = &subject;
                ROLES.map(|role| authz::CheckTuple {
                    subject: subject.clone(),
                    relation: role.relation(),
                    object: object.clone(),
                })
            })
            .collect();
        if items.is_empty() {
            return Ok(Vec::new());
        }
        let held = self
            .authz
            .batch_check(&items, Consistency::HigherConsistency)
            .await
            .map_err(|e| map_authz(&e))?;
        if held.len() != items.len() {
            return Err(ChatError::Internal(
                "batch_check の応答数が問い数と一致しません".into(),
            ));
        }
        Ok(rows
            .into_iter()
            .zip(held.chunks(ROLES.len()))
            .filter_map(|(r, held)| {
                let my_role = ROLES.into_iter().zip(held).find(|(_, h)| **h)?.0;
                Some(SharedThread {
                    id: r.id,
                    title: r.title,
                    owner: r.owner,
                    my_role,
                    updated_at: r.updated_at,
                })
            })
            .collect())
    }
}

fn map_authz(e: &authz::AuthzError) -> ChatError {
    ChatError::Internal(e.to_string())
}
