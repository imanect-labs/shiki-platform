//! StorageService: 一覧に出す共有の状態（直接の共有・フォルダから受け継いだ共有）。

use std::collections::HashMap;

use authz::AuthContext;
use uuid::Uuid;

use super::StorageService;
use crate::error::StorageError;
use crate::model::ShareState;

/// ページのノードごとに、共有のある祖先（自分は depth 0）までの最短の深さ。共有が無いノードは行が無い。
///
/// - ノードの作成者（＝持ち主）本人への共有は数えない。書く側（`share_change`・`direct_share_backfill`）も行に
///   しないが、0181 のすぐ後の版が、ドライブで自分自身に共有したときに書いた行がありうる。
///   作成者は主キーで 1 件ずつ引く。`node` を JOIN にすると、ノードの多いテナントで全件の走査が選ばれる。
/// - 有効な共有リンクは、失効・期限切れでなく、`restricted`（付与ゼロの純ポインタ）でもないもの。
const SHARED_DEPTH_SQL: &str = "\
    SELECT c.descendant, min(c.depth) \
    FROM node_closure c \
    WHERE c.tenant_id = $1 AND c.org = $2 AND c.descendant = ANY($3) \
      AND (EXISTS (SELECT 1 FROM node_direct_share s \
                   WHERE s.tenant_id = $1 AND s.org = $2 AND s.node_id = c.ancestor \
                     AND s.subject <> 'user:' || \
                         (SELECT a.created_by FROM node a \
                          WHERE a.id = c.ancestor AND a.tenant_id = $1 AND a.org = $2)) \
        OR EXISTS (SELECT 1 FROM node_share_link l \
                   WHERE l.tenant_id = $1 AND l.org = $2 AND l.node_id = c.ancestor \
                     AND l.revoked_at IS NULL AND (l.expires_at IS NULL OR l.expires_at > now()) \
                     AND l.audience <> 'restricted')) \
    GROUP BY c.descendant";

impl StorageService {
    /// ノードの共有の状態を、まとめて 1 クエリで返す（渡した id は必ず入る）。
    ///
    /// **表示用。認可の判定に使わない**（直接の共有は写しの `node_direct_share` から読む。正本は OpenFGA）。
    /// 見てよいノードかは確かめないので、権限で絞り終えた一覧の id だけを渡す。
    #[tracing::instrument(
        name = "storage.share_states",
        skip_all,
        fields(tenant_id = ctx.tenant_id(), count = node_ids.len()),
    )]
    pub async fn share_states(
        &self,
        ctx: &AuthContext,
        node_ids: &[Uuid],
    ) -> Result<HashMap<Uuid, ShareState>, StorageError> {
        if node_ids.is_empty() {
            return Ok(HashMap::new());
        }
        let shared = async {
            let mut tx = crate::db_tenant::begin_tenant_tx(&self.db, ctx.tenant()).await?;
            let shared: Vec<(Uuid, i32)> = sqlx::query_as(SHARED_DEPTH_SQL)
                .bind(ctx.tenant_id())
                .bind(ctx.org())
                .bind(node_ids)
                .fetch_all(&mut *tx)
                .await?;
            tx.commit().await?;
            Ok::<_, StorageError>(shared)
        };
        let shared = crate::span_err::storage(shared.await)?;
        let mut states: HashMap<Uuid, ShareState> =
            node_ids.iter().map(|id| (*id, ShareState::None)).collect();
        for (id, depth) in shared {
            let state = if depth == 0 {
                ShareState::Direct
            } else {
                ShareState::Inherited
            };
            states.insert(id, state);
        }
        Ok(states)
    }
}
