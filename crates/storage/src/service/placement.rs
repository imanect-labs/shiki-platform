//! 認可した時の配置（自身と祖先の並び）を、行を押さえた後の配置と突き合わせる。
//!
//! 移動・改名・論理削除は、認可を済ませてから行を押さえる。その間に対象や祖先の移動が確定すると、旧い親から継承した
//! 権限での認可のまま、新しい親の下の行を書き換えたり、その版や中の有無を返したりする。そこで認可の前に配置を読み、
//! 行を押さえた後に読み直して、変わっていれば何も変えずに認可からやり直す（[`until_settled`]）。
//!
//! 版も比べるのは、移動して元の場所へ戻った場合にも気づくため（移動は版を進める）。祖先の行は押さえないので、
//! 読み直した後に祖先が動く短い競合は残る。

use std::future::Future;
use std::time::Duration;

use authz::{AuthContext, Consistency};
use sqlx::PgConnection;
use uuid::Uuid;

use crate::error::StorageError;

/// 配置が変わり続けたときに認可からやり直す回数の上限。超えたら [`StorageError::Conflict`]。
const MAX_ATTEMPTS: usize = 8;

/// やり直す前の待ち。先に確定した移動が、新しい親の権限を付け終えるのを待つ（すぐに認可を取り直すと、新しい親からも
/// 継承している人を断ってしまう）。
const RETRY_WAIT: Duration = Duration::from_millis(50);

/// 認可した時の配置。
pub(super) struct Placement {
    nodes: Vec<Uuid>,
    /// (ノード, 自身を含む祖先, 祖先の版)。
    rows: Vec<(Uuid, Uuid, i64)>,
}

impl Placement {
    /// `nodes` の配置を読む（認可の前に呼ぶ）。
    pub(super) async fn read(
        conn: &mut PgConnection,
        ctx: &AuthContext,
        nodes: Vec<Uuid>,
    ) -> Result<Self, StorageError> {
        let rows = placement_rows(conn, ctx, &nodes).await?;
        Ok(Placement { nodes, rows })
    }

    /// 行を押さえた後の結果 `r` を、認可した配置のままなら返す。変わっていれば `None`（認可からやり直す）。
    ///
    /// 版の違い・空でないという答えも対象の中身を教えるので、返す前に比べる。ほかの誤りはそのまま返す。
    pub(super) async fn settle<T>(
        &self,
        conn: &mut PgConnection,
        ctx: &AuthContext,
        r: Result<T, StorageError>,
    ) -> Result<Option<T>, StorageError> {
        match r {
            Ok(_) | Err(StorageError::VersionConflict { .. } | StorageError::FolderNotEmpty) => {
                if placement_rows(conn, ctx, &self.nodes).await? == self.rows {
                    r.map(Some)
                } else {
                    Ok(None)
                }
            }
            Err(e) => Err(e),
        }
    }
}

async fn placement_rows(
    conn: &mut PgConnection,
    ctx: &AuthContext,
    nodes: &[Uuid],
) -> Result<Vec<(Uuid, Uuid, i64)>, StorageError> {
    let rows = sqlx::query_as(
        "SELECT c.descendant, c.ancestor, n.version FROM node_closure c \
         JOIN node n ON n.id = c.ancestor AND n.tenant_id = $1 AND n.org = $2 \
         WHERE c.tenant_id = $1 AND c.org = $2 AND c.descendant = ANY($3) \
         ORDER BY c.descendant, c.ancestor",
    )
    .bind(ctx.tenant_id())
    .bind(ctx.org())
    .bind(nodes)
    .fetch_all(conn)
    .await?;
    Ok(rows)
}

/// `attempt` が `None`（認可した後に配置が変わった）を返す間、間を空けて認可からやり直す。
///
/// やり直しの認可は強い整合で問う（いま外れたばかりの継承を、古い答えで通さない）。
pub(super) async fn until_settled<T, F, Fut>(mut attempt: F) -> Result<T, StorageError>
where
    F: FnMut(Consistency) -> Fut,
    Fut: Future<Output = Result<Option<T>, StorageError>>,
{
    let mut consistency = Consistency::MinimizeLatency;
    for _ in 0..MAX_ATTEMPTS {
        if let Some(done) = attempt(consistency).await? {
            return Ok(done);
        }
        consistency = Consistency::HigherConsistency;
        tokio::time::sleep(RETRY_WAIT).await;
    }
    Err(StorageError::Conflict)
}
