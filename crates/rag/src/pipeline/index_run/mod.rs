//! 検索の索引（ベクタ・全文）の作り直しと突き合わせ。
//!
//! 索引は Postgres の `rag_chunk` から作れる派生データで、バックアップの対象にしない（PIT-38）。索引が空になっても
//! 取り込みの状態は `rag_chunk` だけで決まるので「取り込み済み」のままで、ふつうの取り込み直しでは戻らない。
//!
//! 運用者が `shiki-admin search-index` で `rag_index_run` に行を作り（[`admin`]）、リーダーの取り込みが進める
//! （[`step_once`]）。全文索引の書き手はプロセスをまたいで 1 つなので、コマンドは索引に直接触らない。
//!
//! - **作り直し**（[`rebuild`]）: 1 回に 1 文書。本文の解析はやり直さない。
//! - **突き合わせ**（[`verify`]）: 1 回に 1 ページ。作り直しの後に続けて動き、単独でも動く。
//!
//! テナントは `next_at` の順に 1 回ずつ進めるので、大きなテナントがほかのテナントを待たせない。

pub mod admin;
mod rebuild;
mod verify;

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use authz::{AuthContext, Principal, PrincipalKind, TenantId};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::PipelineDeps;
use crate::error::RagError;

/// 進めるものが無いときの間隔。
pub(super) const IDLE: Duration = Duration::from_secs(2);

/// 1 つの索引の突き合わせの結果（チャンクの件数）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct IndexDiff {
    /// 索引に見つかった件数。
    pub found: u64,
    /// Postgres にあって索引に無い。
    pub missing: u64,
    /// 索引にあって Postgres に無い（消した文書・二重の文書・システム領域のものを含む）。
    pub surplus: u64,
}

/// 突き合わせの結果。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct VerifyReport {
    /// 索引にあるはずのチャンクの件数（Postgres）。
    pub expected: u64,
    /// 突き合わせの間に取り込み・削除が動いていたため判定しなかった件数。
    pub unsettled: u64,
    /// 索引の名前（[`VECTOR`]・[`FULLTEXT`]）ごとの結果。
    pub indexes: BTreeMap<String, IndexDiff>,
    /// 食い違いのあった文書の例（最大 [`MAX_EXAMPLES`] 件）。
    pub examples: Vec<DiffExample>,
}

impl VerifyReport {
    /// 足りないものも余っているものも無いか。
    #[must_use]
    pub fn is_clean(&self) -> bool {
        self.indexes
            .values()
            .all(|d| d.missing == 0 && d.surplus == 0)
    }
}

/// 食い違いの例。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiffExample {
    pub index: String,
    /// 索引に足りない（`true`）か、余っている（`false`）か。
    pub missing: bool,
    pub node_id: Uuid,
}

/// ベクタの索引の名前。
pub const VECTOR: &str = "vector";
/// 全文の索引の名前。
pub const FULLTEXT: &str = "fulltext";
/// [`VerifyReport::examples`] の上限。
pub const MAX_EXAMPLES: usize = 20;

/// 同じ所で続けて失敗してよい回数。
const MAX_ATTEMPTS: i32 = 5;

/// 進める対象（`rag_index_run` の行）。
#[derive(Debug, sqlx::FromRow)]
struct Run {
    id: i64,
    tenant_id: String,
    batch_id: Uuid,
    whole: bool,
    requested_by: String,
    phase: String,
    only_nodes: Option<Vec<Uuid>>,
    after_node: Option<Uuid>,
    attempts: i32,
    after_chunk: Option<Uuid>,
    report: sqlx::types::Json<VerifyReport>,
}

/// 1 回の手順の結果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StepOutcome {
    /// 進めるものが無い（失敗のやり直しを待っている間を含む）。
    Idle,
    /// 進めた。
    Advanced,
}

/// 作り直しか突き合わせを 1 回進める（全テナントのうち、いちばん長く進めていないもの）。
pub async fn step_once(deps: &Arc<PipelineDeps>) -> Result<StepOutcome, RagError> {
    step(deps, None).await
}

/// [`step_once`] を 1 テナントに絞る（共有のデータベースで動かす結合テストが、ほかのテストの行に触れないため）。
pub async fn step_tenant_once(
    deps: &Arc<PipelineDeps>,
    tenant_id: &str,
) -> Result<StepOutcome, RagError> {
    step(deps, Some(tenant_id)).await
}

async fn step(deps: &Arc<PipelineDeps>, only: Option<&str>) -> Result<StepOutcome, RagError> {
    // querylint: allow(scope/missing-predicate) 全テナントの実行を古い順に 1 件ずつ進める常駐の処理
    let run: Option<Run> = sqlx::query_as(
        "select id, tenant_id, batch_id, whole, requested_by, phase, only_nodes, after_node, \
                attempts, after_chunk, report \
         from rag_index_run \
         where phase in ('rebuild', 'verify') and next_at <= now() \
           and ($1::text is null or tenant_id = $1) \
         order by next_at, id limit 1",
    )
    .bind(only)
    .fetch_optional(&deps.pool)
    .await?;
    let Some(run) = run else {
        return Ok(StepOutcome::Idle);
    };
    // DB の値も信頼しない。文字ポリシーに反する行は止める（残すと同じ行が先頭に戻り続ける）。
    let tenant = match TenantId::parse(run.tenant_id.as_str()) {
        Ok(tenant) => tenant,
        Err(e) => {
            admin::cancel_run(&deps.pool, &run.tenant_id, run.id).await?;
            return Err(RagError::InvalidTenant(e.to_string()));
        }
    };
    if run.phase == "rebuild" {
        rebuild::step(deps, &run, &tenant).await?;
    } else {
        verify::step(deps, &run, &tenant).await?;
    }
    Ok(StepOutcome::Advanced)
}

/// 運用の処理の認可コンテキスト（索引のテナント境界の選択に使う。利用者の権限は持たない）。
fn run_context(run: &Run, tenant: &TenantId, org: &str) -> AuthContext {
    AuthContext::new(
        Principal {
            kind: PrincipalKind::User,
            id: run.requested_by.clone(),
            email: None,
            groups: vec![],
            roles: vec![],
            tenant_id: Some(run.tenant_id.clone()),
        },
        org.to_string(),
        tenant.clone(),
    )
}

/// 同じ所を、間をあけてやり直す（5・20・80・320 秒）。待つ間はほかのテナントを先に進める。
async fn postpone(deps: &PipelineDeps, run: &Run, error: &RagError) -> Result<(), RagError> {
    let attempts = u32::try_from(run.attempts).unwrap_or(0);
    let wait = Duration::from_secs(5 * 4_u64.pow(attempts.min(4)));
    sqlx::query(
        "update rag_index_run set attempts = attempts + 1, last_error = $6, \
             next_at = now() + make_interval(secs => $7), updated_at = now() \
         where tenant_id = $1 and id = $2 and phase = $3 \
           and after_node is not distinct from $4 and after_chunk is not distinct from $5",
    )
    .bind(&run.tenant_id)
    .bind(run.id)
    .bind(&run.phase)
    .bind(run.after_node)
    .bind(run.after_chunk)
    .bind(error.kind())
    .bind(wait.as_secs_f64())
    .execute(&deps.pool)
    .await?;
    Ok(())
}
