//! インデクサ（RAG インジェスト・Task 2.8）専用のストレージ・ファサード。
//!
//! # なぜユーザー `AuthContext` を取らないのか
//!
//! インジェストは outbox イベント駆動のシステム内部処理で、「どのユーザーの権限で
//! 読むか」が存在しない（文書は全可読者のために一度だけ索引される）。認可の実効境界は
//! 検索時の二段 authz（pre-filter ＋ OpenFGA post-filter・Task 2.7）が担い、本ファサードは
//! **tenant_id スコープの読み取りと内部向け presigned GET の発行**だけを行う。
//! presigned URL の発行経路をここ 1 点に閉じ、単一チョークポイント原則との緊張を
//! 監査可能な範囲に留める（発行は短 TTL・内部エンドポイント署名・worker 専用）。

use std::sync::Arc;
use std::time::Duration;

use sqlx::PgPool;
use uuid::Uuid;

use crate::blob_storage::BlobStorage;
use crate::error::StorageError;
use crate::object_store::ObjectStore;
use authz::TenantId;

/// `node` 行（別名 `node`）の**いまの内容のバージョン**を返す SQL の式。
///
/// 内容のバージョンの履歴（`node_version`）のうち、提案でない最新（`node.version` 以下）。履歴が無いノードは
/// `node.version`。名前の変更・移動・ごみ箱への移動と戻しも `node.version` を進めるが、本文は変わらないので、
/// 取り込み（RAG）が「この取り込みは古いか」と「索引の本文はいまの内容か」を決めるときはこの値と比べる
/// （`node.version` と比べると、取り込みより先に名前を変えたファイルが二度と取り込まれない）。
// tenant-sql: allow(外側の node の行に相関する副問い合わせの式。外側の SQL が node を tenant で絞る)
pub const CONTENT_VERSION_SQL: &str = "coalesce((select max(v.version) from node_version v \
     where v.node_id = node.id and not v.is_proposal and v.version <= node.version), node.version)";

/// インジェスト時点のノード状態のスナップショット。
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct NodeSnapshot {
    pub id: Uuid,
    pub org: String,
    pub kind: String,
    pub name: String,
    pub version: i64,
    /// いまの内容のバージョン（[`CONTENT_VERSION_SQL`]）。名前の変更や移動では進まない。
    pub content_version: i64,
    pub blob_sha256: Option<String>,
    pub size_bytes: Option<i64>,
    pub content_type: Option<String>,
    /// 論理削除済みか（削除済みは索引対象外）。
    pub deleted: bool,
}

/// インデクサ専用ファサード。RAG パイプライン以外から使わないこと。
pub struct IndexerStorage {
    pool: PgPool,
    store: Arc<dyn ObjectStore>,
    /// worker が blob を読むための内部 presigned GET の TTL（短命）。
    internal_get_ttl: Duration,
}

impl IndexerStorage {
    pub fn new(pool: PgPool, store: Arc<dyn ObjectStore>) -> Self {
        IndexerStorage {
            pool,
            store,
            internal_get_ttl: Duration::from_mins(1),
        }
    }

    /// ノードの現在状態を読む。存在しなければ `None`（stale イベントの検出に使う）。
    pub async fn node_snapshot(
        &self,
        tenant_id: &str,
        node_id: Uuid,
    ) -> Result<Option<NodeSnapshot>, StorageError> {
        let snapshot = sqlx::query_as::<_, NodeSnapshot>(&format!(
            "select id, org, kind, name, version, {CONTENT_VERSION_SQL} as content_version, \
                    blob_sha256, size_bytes, content_type, (deleted_at is not null) as deleted \
             from node where id = $1 and tenant_id = $2"
        ))
        .bind(node_id)
        .bind(tenant_id)
        .fetch_optional(&self.pool)
        .await?;
        Ok(snapshot)
    }

    /// ノードの祖先フォルダ id 一覧（自身は含まない・ルートまで）。
    ///
    /// authz_tags（PIT-1 (b): `folder:<tenant>|<祖先>` 群）の材料。closure table から
    /// 一回のクエリで引く。
    pub async fn ancestor_folder_ids(
        &self,
        tenant_id: &str,
        node_id: Uuid,
    ) -> Result<Vec<Uuid>, StorageError> {
        let ids: Vec<Uuid> = sqlx::query_scalar(
            "select c.ancestor from node_closure c \
             join node n on n.id = c.ancestor \
             where c.descendant = $1 and c.depth > 0 and n.tenant_id = $2",
        )
        .bind(node_id)
        .bind(tenant_id)
        .fetch_all(&self.pool)
        .await?;
        Ok(ids)
    }

    /// テナントが書き込み可能な状態か（fail-closed・SAAS.2）。
    ///
    /// テナント登録簿で `deleting`/`deleted` なら false（purge と並行して claim 済み
    /// ジョブが索引へ書き戻すのを防ぐ）。登録簿に行が無い場合（オンプレ/dev の
    /// 非プロビジョニング運用）は active とみなす。
    pub async fn tenant_is_active(&self, tenant_id: &str) -> Result<bool, StorageError> {
        let status: Option<String> =
            sqlx::query_scalar("select status from tenant where tenant_id = $1")
                .bind(tenant_id)
                .fetch_optional(&self.pool)
                .await?;
        Ok(!matches!(status.as_deref(), Some("deleting" | "deleted")))
    }

    /// フォルダ配下の**子孫ファイル** (id, 現行 version) 一覧（自身は含まない・深さ不問）。
    ///
    /// フォルダの move/delete/restore イベントを子孫ファイルへ展開する材料
    /// （storage はフォルダ 1 件のイベントしか発行しないため）。`only_deleted` なら、ゴミ箱に入っているものだけ
    /// （delete の展開用。遅れて届いた delete が、復元した後のフォルダの生きているファイルを索引から消さない）。
    pub async fn descendant_files(
        &self,
        tenant_id: &str,
        org: &str,
        folder_id: Uuid,
        only_deleted: bool,
    ) -> Result<Vec<(Uuid, i64)>, StorageError> {
        let files: Vec<(Uuid, i64)> = sqlx::query_as(
            "select c.descendant, n.version from node_closure c \
             join node n on n.id = c.descendant \
             where c.ancestor = $1 and c.depth > 0 and n.kind = 'file' \
               and c.tenant_id = $2 and c.org = $4 and n.tenant_id = $2 and n.org = $4 \
               and (not $3 or n.deleted_at is not null)",
        )
        .bind(folder_id)
        .bind(tenant_id)
        .bind(only_deleted)
        .bind(org)
        .fetch_all(&self.pool)
        .await?;
        Ok(files)
    }

    /// 文章のファイルの blob を読む（取り込みが文字コードを決めて UTF-8 にしてから worker へ渡す・D-118）。
    ///
    /// 発行する presigned GET と同じ blob を、同じ tenant/org の鍵で読むだけ（読む範囲は変わらない）。大きさは
    /// 呼び出し側が取り込みの上限（`max_parse_bytes`）で先に確かめる。
    pub async fn read_blob(
        &self,
        tenant_id: &str,
        org: &str,
        blob_sha256: &str,
    ) -> Result<Vec<u8>, StorageError> {
        // 本体（raw）は版の最適化で片付けられていることがある。物理表現から復元して読む（main の #1299）。
        let tenant =
            TenantId::parse(tenant_id).map_err(|e| StorageError::Invalid(e.to_string()))?;
        let mut tx = crate::db_tenant::begin_tenant_tx(&self.pool, &tenant).await?;
        let bytes = BlobStorage::new(self.pool.clone(), self.store.clone())
            .read_on(&mut tx, &tenant, org, blob_sha256)
            .await?;
        tx.commit().await?;
        Ok(bytes)
    }

    /// worker が blob を読むための**内部向け**短 TTL presigned GET URL を発行する。
    pub async fn presign_internal_get(
        &self,
        tenant_id: &str,
        org: &str,
        blob_sha256: &str,
    ) -> Result<String, StorageError> {
        let tenant =
            TenantId::parse(tenant_id).map_err(|e| StorageError::Invalid(e.to_string()))?;
        let url = BlobStorage::new(self.pool.clone(), self.store.clone())
            .presign(
                &tenant,
                org,
                blob_sha256,
                crate::blob_storage::DownloadSpec {
                    ttl: self.internal_get_ttl,
                    filename: None,
                    content_type: None,
                    internal: true,
                },
            )
            .await?;
        Ok(url)
    }
}
