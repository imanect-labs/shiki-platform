//! node の行を id の昇順に押さえる共通の手順（ロックの順は node（id の昇順）→ blob → 監査のチェーン）。
//!
//! 押さえる集合（祖先・配下）は closure から読むが、読んでから押さえるまでの間に、並行の移動・作成が集合を
//! 変えうる。変わった集合のまま進むと、押さえていない祖先を後の文（closure の挿入の外部キーの検査や UPDATE）が
//! 昇順を外れて取りに行き、昇順に押さえる操作とデッドロックになる（#1205）。そこで押さえた後に集合を読み直し、
//! 変わっていれば savepoint まで戻して（その後に取った行ロックは外れる）最新の集合で取り直す。
//!
//! 押さえた後は集合が変わらない: 祖先の列を変える移動は、移動する部分木（＝押さえた行を含む）を `FOR UPDATE`
//! で押さえ、配下を増やす作成は親と祖先（＝押さえた行）を `FOR SHARE` で押さえるので、どちらも待ち合う。

use std::collections::BTreeSet;

use authz::AuthContext;
use chrono::{DateTime, Utc};
use sqlx::PgConnection;
use uuid::Uuid;

use crate::error::StorageError;

/// 集合が変わり続けたときに取り直す回数の上限。超えたら [`StorageError::Conflict`]。
const MAX_ATTEMPTS: usize = 8;

/// 行ロックの強さ。
#[derive(Debug, Clone, Copy)]
pub(crate) enum LockMode {
    /// 作成: 親と祖先が消えない・動かないことだけを保つ（ほかの作成とは並べる）。
    Share,
    /// 論理削除・復元: 行を書き換えるが、外部キーの `FOR KEY SHARE` とは衝突させない。
    NoKeyUpdate,
    /// 移動: 祖先の列を変える。
    Update,
}

impl LockMode {
    /// 押さえる文（モードごとに固定の文。値はバインド引数で渡す）。
    fn lock_sql(self) -> &'static str {
        match self {
            Self::Share => {
                "SELECT id, kind, deleted_at FROM node \
                 WHERE id = ANY($1) AND org = $2 AND tenant_id = $3 ORDER BY id FOR SHARE"
            }
            Self::NoKeyUpdate => {
                "SELECT id, kind, deleted_at FROM node \
                 WHERE id = ANY($1) AND org = $2 AND tenant_id = $3 ORDER BY id FOR NO KEY UPDATE"
            }
            Self::Update => {
                "SELECT id, kind, deleted_at FROM node \
                 WHERE id = ANY($1) AND org = $2 AND tenant_id = $3 ORDER BY id FOR UPDATE"
            }
        }
    }
}

/// 押さえる集合の決め方。
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct LockSpec {
    /// このノードの祖先（自身を含む）。
    pub ancestors_of: Option<Uuid>,
    /// このノードの配下（自身を含む）。
    pub subtree_of: Option<Uuid>,
    /// closure に依らず押さえるノード（改名だけのときの対象など）。
    pub extra: Option<Uuid>,
}

/// 押さえた行（押さえた後の値）。
#[derive(Debug, sqlx::FromRow)]
pub(crate) struct LockedNode {
    pub id: Uuid,
    pub kind: String,
    pub deleted_at: Option<DateTime<Utc>>,
}

/// 押さえた結果。`ancestors` / `subtree` は押さえた後に読み直した集合（押さえた集合と同じ）。
#[derive(Debug)]
pub(crate) struct LockedSet {
    pub rows: Vec<LockedNode>,
    pub ancestors: BTreeSet<Uuid>,
    pub subtree: BTreeSet<Uuid>,
}

impl LockedSet {
    pub(crate) fn row(&self, id: Uuid) -> Option<&LockedNode> {
        self.rows.iter().find(|r| r.id == id)
    }
}

async fn closure_ids(
    conn: &mut PgConnection,
    ctx: &AuthContext,
    node: Option<Uuid>,
    ancestors: bool,
) -> Result<BTreeSet<Uuid>, StorageError> {
    let Some(node) = node else {
        return Ok(BTreeSet::new());
    };
    let ids: Vec<Uuid> = if ancestors {
        sqlx::query_scalar(
            "SELECT ancestor FROM node_closure WHERE tenant_id = $1 AND org = $2 AND descendant = $3",
        )
        .bind(ctx.tenant_id())
        .bind(ctx.org())
        .bind(node)
        .fetch_all(&mut *conn)
        .await?
    } else {
        sqlx::query_scalar(
            "SELECT descendant FROM node_closure WHERE tenant_id = $1 AND org = $2 AND ancestor = $3",
        )
        .bind(ctx.tenant_id())
        .bind(ctx.org())
        .bind(node)
        .fetch_all(&mut *conn)
        .await?
    };
    let mut set: BTreeSet<Uuid> = ids.into_iter().collect();
    // closure の行が無いノード（壊れた行）でも、自身は押さえる。
    set.insert(node);
    Ok(set)
}

/// `spec` の集合を id の昇順に `mode` で押さえる。押さえた後に集合が変わっていれば取り直す。
///
/// 行は deleted_at に依らず押さえる（生存・削除済みの判定は、押さえた後の値で呼び出し側がする）。
/// 押さえたい行がすでに消えていれば、`rows` に入らない。
pub(crate) async fn lock_nodes(
    conn: &mut PgConnection,
    ctx: &AuthContext,
    spec: LockSpec,
    mode: LockMode,
) -> Result<LockedSet, StorageError> {
    for _ in 0..MAX_ATTEMPTS {
        sqlx::query("SAVEPOINT shiki_lock_nodes")
            .execute(&mut *conn)
            .await?;
        let ancestors = closure_ids(conn, ctx, spec.ancestors_of, true).await?;
        let subtree = closure_ids(conn, ctx, spec.subtree_of, false).await?;
        let mut ids: BTreeSet<Uuid> = ancestors.union(&subtree).copied().collect();
        ids.extend(spec.extra);
        let id_list: Vec<Uuid> = ids.into_iter().collect();
        let rows: Vec<LockedNode> = sqlx::query_as(mode.lock_sql())
            .bind(&id_list)
            .bind(ctx.org())
            .bind(ctx.tenant_id())
            .fetch_all(&mut *conn)
            .await?;
        let ancestors_now = closure_ids(conn, ctx, spec.ancestors_of, true).await?;
        let subtree_now = closure_ids(conn, ctx, spec.subtree_of, false).await?;
        if ancestors_now == ancestors && subtree_now == subtree {
            sqlx::query("RELEASE SAVEPOINT shiki_lock_nodes")
                .execute(&mut *conn)
                .await?;
            return Ok(LockedSet {
                rows,
                ancestors,
                subtree,
            });
        }
        // 押さえている間に集合が変わった（並行の移動・作成が先に commit した）。押さえた行を外して取り直す。
        sqlx::query("ROLLBACK TO SAVEPOINT shiki_lock_nodes")
            .execute(&mut *conn)
            .await?;
        sqlx::query("RELEASE SAVEPOINT shiki_lock_nodes")
            .execute(&mut *conn)
            .await?;
    }
    Err(StorageError::Conflict)
}
