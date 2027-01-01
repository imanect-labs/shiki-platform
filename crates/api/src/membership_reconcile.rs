//! 組織の member と部署の role#member を、Keycloak の所属グループと定期に照合して外す（D-136）。
//!
//! 付けるのはこれまでどおりログインとセッションの更新（`routes/auth/org_member`・`callback::provision_roles`）だけで、
//! ここは外すだけ。shiki の web にログインしないまま Keycloak からアプリのトークン（B1）だけを取り続ける人も、
//! グループから外せばここで member が外れ、アプリのゲートウェイが 403 で断る。
//!
//! # 何を外すか（ログインの同期と同じ単一定義を使う）
//!
//! - **組織**: 所属グループから決まりうる組織（[`org_member::orgs_kept_by_reconcile`]）のほかの組織の member。
//!   既定の組織の member は所属グループと照らさずにいつも残す（自動では付けず手で書いたものだけなので、外すのは
//!   ログインの同期だけ・BUG-200）。admin・audit_viewer・他テナントのタプルには触れない（[`org_member::revoke_stale`]）。
//! - **ロールと部署**: ログインの同期が記録したロール（`directory_user_role`・所属グループ由来も属性 `roles` 由来も）の
//!   うち、いま直接タプルがあり、member であるべきロールに無いもの（[`role_member::revoke_roles`]）。member であるべき
//!   ロールはログインの同期と同じ決め方（[`role_member::desired_roles`]・所属グループとロールの claim の元の属性
//!   `roles`・D-140）。記録の無いロール（手で書いたタプル）には触れない。
//!
//! 組織の member を外したら、その組織の文書へパスワード付きの共有リンクで得た権限も片付ける
//! （[`release_left`]・#395）。件数に応じて時間がかかるので、照合のページを終えてロックを放した後に、別のタスクで 1 人ずつ
//! 進める（後ろの人の member の剥奪を遅らせない）。失敗しても storage の定期の掃除がやり直す。
//!
//! # 監査
//!
//! 外したものは、主体を `system:membership-reconcile` にした監査に残す（組織は 1 つにつき 1 行、ロールは 1 人 1 回で
//! ロールを持つ組織ごとに 1 行・[`crate::routes::auth::membership_audit`]・GAP-78）。外してから記録し、記録できなくても外したものは戻さない
//! （error のログに残し、[`ReconcileReport::audit_failed`] に数える）。
//!
//! # 外さないとき（fail-safe）
//!
//! - Keycloak を読めない（接続できない・権限が無い・5xx・パスの無いグループ）人は、何も外さない。
//! - Keycloak にいない人（404）も外さない。realm を取り違えた設定で全員を外さないため（消えた人はトークンを取れない）。
//! - OpenFGA の今のタプルを読めないときも外さない。
//! - 読む順は OpenFGA の今のタプル → Keycloak。ログインの同期が付けたばかりの member を、それより前に読んだ所属で
//!   外さない（タプルを読んだ後に Keycloak を読むので、そのタプルの元になった所属は必ず見える）。
//!
//! # 回し方
//!
//! - `membership_reconcile.interval_secs`（既定 60 秒・下限 10 秒）ごとに、続きの位置（migration 0148・0152 の
//!   `membership_reconcile_cursor`）から `batch_size` 人（既定 500・1〜1,000）を照合する。最後まで読んだら頭に戻る。
//!   ディレクトリの N 人を 1 周するのに ceil(N / batch_size) 回かかる（既定では 1,000 人で 2 分、10,000 人で 20 分）。
//! - 1 人につき OpenFGA の読みが 1〜2 回と、Keycloak の読みが 1 回（所属グループで決まらないロールの候補がある人は
//!   2 回）。直接タプルの無い人は Keycloak を読まない。外す部署・ロールがある人は、台帳（`directory_role`）の読みが
//!   1 回増える（監査の行の組織を決める）。Keycloak のトークンは 1 回に 1 つ取る。
//! - サーバーが何台あっても、照合は全体で間隔に 1 回だけ進める。advisory lock を取れた 1 台が、最後に照合を始めた時刻
//!   （`last_run_at`・DB の時刻）を読み、間隔の 9 割（[`INTERVAL_SLACK`]・各サーバーのタイマーのずれで 1 回ずつ飛ばさない
//!   ため）が経っていなければ何もしない。ロックを取れない回も何もしない。Keycloak と OpenFGA への読みは台数で増えない。
//! - Keycloak の失敗が [`MAX_FAILURE_STREAK`] 人続いたら（かページの終わりで失敗したら）、トークンを取り直して Keycloak に
//!   届くか確かめる。届かなければその回を止め、失敗した人から次の回に読み直す。届けば、その人たちは次の 1 周まで
//!   読み直さない（その人だけの失敗で照合が進まなくならない）。
//! - Keycloak が 403 を返したら（provisioner に利用者を読む権限が無い）、1 行の warn でその回を止める（位置は進めない）。
//!   権限の誤りはどの人でも同じなので、人ごとの warn を出し続けない。
//! - provisioner（`auth.provisioner_client_id`・`provisioner_client_secret`）が無ければ動かない（ログインとセッションの
//!   更新でだけ外れる）。

use std::panic::AssertUnwindSafe;
use std::{sync::Arc, time::Duration};

use authz::{AuthContext, AuthzClient, GroupLayout, Namespace, Principal, PrincipalKind, TenantId};
use futures::FutureExt as _;
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use storage::audit::AuditRecorder;
use storage::{DirectoryEntry, DirectoryStore, StorageError};

use crate::{
    config::AuthConfig,
    extract::{group_layout, org_of_groups},
    keycloak_admin::{AdminSession, KeycloakAdmin, KeycloakAdminError},
    routes::auth::{
        membership_audit::{AuditSink, MembershipAudit, MembershipSource},
        org_member, role_member,
    },
};

/// advisory lock の鍵（この照合専用の固定値）。
const LOCK_KEY: i64 = 136_000_136;
/// 間隔の下限。
const MIN_INTERVAL: Duration = Duration::from_secs(10);
/// 1 回に照合する人数の上限。
const MAX_BATCH: usize = 1_000;
/// 前の回から間隔のこの割合が経っていれば、その回を進める（各サーバーのタイマーは前の回の始まりより少し遅れて
/// 鳴るので、間隔ちょうどで比べると 1 台のサーバーでも 1 回おきに飛ばしてしまう）。
pub const INTERVAL_SLACK: f64 = 0.9;
/// 片付けを待つ回の数の上限（あふれた回の分は、storage の定期の掃除が台帳から見つける）。
const LEFT_QUEUE: usize = 4;
/// Keycloak に届くかを確かめ直す、続いた失敗の人数。
pub const MAX_FAILURE_STREAK: usize = 3;
/// ロールの claim の元になる利用者の属性（`deploy/keycloak/README.md` の User Profile・shiki-web のマッパー）。
const ROLES_ATTRIBUTE: &str = "roles";

/// 定期の照合の設定（`[membership_reconcile]`・`SHIKI__MEMBERSHIP_RECONCILE__*`）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MembershipReconcileConfig {
    /// 照合を動かすか（既定 true。provisioner が無ければ true でも動かない）。
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// 間隔（秒）。既定 60（下限 10）。
    #[serde(default = "default_interval_secs")]
    pub interval_secs: u64,
    /// 1 回に照合する人数。既定 500（1〜1,000 に収める）。
    #[serde(default = "default_batch_size")]
    pub batch_size: usize,
}

impl Default for MembershipReconcileConfig {
    fn default() -> Self {
        MembershipReconcileConfig {
            enabled: true,
            interval_secs: default_interval_secs(),
            batch_size: default_batch_size(),
        }
    }
}

fn default_true() -> bool {
    true
}

fn default_interval_secs() -> u64 {
    60
}

fn default_batch_size() -> usize {
    500
}

/// 照合が使うもの。
#[derive(Clone)]
pub struct ReconcileDeps {
    /// advisory lock と続きの位置。
    pub db: PgPool,
    pub authz: Arc<dyn AuthzClient>,
    pub directory: Arc<DirectoryStore>,
    /// 部署を外したら構造化データの購読へ知らせる（ログインの同期と同じ）。
    pub data: Arc<data::DataStore>,
    /// 組織の member を外したら、その組織の文書にリンクで得た権限を片付ける（#395・ログインの同期と同じ）。
    pub storage: Arc<storage::StorageService>,
    /// Keycloak の管理 API（上限時間つきのクライアント）。
    pub http: reqwest::Client,
    pub auth: AuthConfig,
    /// 1 回に照合する人数（1〜1,000）。
    pub batch_size: usize,
    /// 照合の間隔（サーバーが何台あっても、全体でこの間隔に 1 回だけ進める・[`spawn`] が設定で上書きする）。
    pub interval: Duration,
}

/// 1 回の照合の結果（ログ・テスト用）。
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ReconcileReport {
    /// ディレクトリから読んだ人。
    pub read: usize,
    /// Keycloak と照合した人（直接タプルの無い人は数えない）。
    pub checked: usize,
    /// Keycloak にいなかった人（外さない）。
    pub not_found: usize,
    /// Keycloak を読めなかった人（外さない）。
    pub failed: usize,
    /// member を外した組織の数。
    pub revoked_orgs: usize,
    /// member を外した部署の数。
    pub revoked_roles: usize,
    /// 外したことを監査に残せなかった行の数（外したものは戻さない・GAP-78）。
    pub audit_failed: usize,
    /// id（sub か tenant_id）が識別子に使えず、照合しなかった人（D-205・GAP-77）。入口で断っているので新しくは
    /// 増えない。この変更より前にログインした人で、OpenFGA に残るタプルは手で外す。
    pub skipped_invalid_id: usize,
    /// 最後まで読んで頭に戻った。
    pub wrapped: bool,
    /// 組織の member を外した人（リンクで得た権限を、照合を終えてロックを放した後に片付ける・[`release_left`]）。
    pub left: Vec<LeftOrgs>,
}

/// 組織の member を外した人と、その組織。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LeftOrgs {
    pub tenant: TenantId,
    pub user_id: String,
    pub orgs: Vec<String>,
}

#[derive(Debug, thiserror::Error)]
pub enum ReconcileError {
    #[error("照合の位置を読み書きできません: {0}")]
    Db(#[from] sqlx::Error),
    #[error("ディレクトリを読めません: {0}")]
    Storage(#[from] StorageError),
    #[error("Keycloak を読めません: {0}")]
    Keycloak(#[from] KeycloakAdminError),
}

/// 定期の照合を起動する（止めてある・provisioner が無いなら何もしない）。
pub fn spawn(mut deps: ReconcileDeps, config: &MembershipReconcileConfig) {
    if !config.enabled {
        tracing::info!(
            "membership_reconcile.enabled=false: 組織の member の定期の照合は動きません"
        );
        return;
    }
    if let Err(e) = KeycloakAdmin::from_config(&deps.http, &deps.auth) {
        tracing::info!(reason = %e, "Keycloak の管理 API が無いため、組織の member の定期の照合は動きません（ログインとセッションの更新でだけ外れます）");
        return;
    }
    deps.batch_size = config.batch_size.clamp(1, MAX_BATCH);
    let interval = Duration::from_secs(config.interval_secs).max(MIN_INTERVAL);
    deps.interval = interval;
    // 片付けは 1 本のタスクで順に進める（照合を待たせない・回が重なっても並列に増えない）。
    let (left_tx, mut left_rx) = tokio::sync::mpsc::channel::<Vec<LeftOrgs>>(LEFT_QUEUE);
    let storage = Arc::clone(&deps.storage);
    tokio::spawn(async move {
        while let Some(left) = left_rx.recv().await {
            release_left(&storage, &left).await;
        }
    });
    tokio::spawn(async move {
        // 起動直後の負荷を避けて少し待つ。
        tokio::time::sleep(Duration::from_secs(30)).await;
        let mut tick = tokio::time::interval(interval);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tick.tick().await;
            let mut result = run_once(&deps).await;
            if let Ok(Some(r)) = &mut result {
                let left = std::mem::take(&mut r.left);
                if !left.is_empty() && left_tx.try_send(left).is_err() {
                    tracing::warn!(
                        "照合: リンクの権限の片付けが追いつかないか止まっているので、この回の分は定期の掃除に任せます"
                    );
                }
            }
            match result {
                Ok(Some(r)) if r.revoked_orgs + r.revoked_roles + r.failed > 0 => tracing::info!(
                    read = r.read,
                    checked = r.checked,
                    not_found = r.not_found,
                    failed = r.failed,
                    revoked_orgs = r.revoked_orgs,
                    revoked_roles = r.revoked_roles,
                    audit_failed = r.audit_failed,
                    skipped_invalid_id = r.skipped_invalid_id,
                    "組織の member と部署を Keycloak の所属グループと照合しました"
                ),
                Ok(Some(r)) => tracing::debug!(
                    read = r.read,
                    checked = r.checked,
                    "照合: 外すものはありません"
                ),
                Ok(None) => {
                    tracing::debug!("照合: 他のサーバーが照合中か、前の回から間隔が経っていない");
                }
                Err(e) => {
                    tracing::warn!(error = %e, "組織の member の照合に失敗（次の回に読み直す）");
                }
            }
        }
    });
}

/// 組織の member を外した人の、リンクで得た権限を片付ける（照合のロックの外で呼ぶ）。
pub(crate) async fn release_left(storage: &storage::StorageService, left: &[LeftOrgs]) {
    for l in left {
        org_member::release_link_grants(
            storage,
            MembershipSource::Reconcile,
            &l.tenant,
            &l.user_id,
            &l.orgs,
        )
        .await;
    }
}

/// 1 回分を照合する（ほかのサーバーが照合中か、前の回（どのサーバーの回でも）から間隔が経っていなければ `Ok(None)`）。
pub async fn run_once(deps: &ReconcileDeps) -> Result<Option<ReconcileReport>, ReconcileError> {
    // ロックとアンロックを同じ接続で行う（セッションロックは接続に紐づく）。
    let mut conn = deps.db.acquire().await?;
    let locked: bool = sqlx::query_scalar("SELECT pg_try_advisory_lock($1)")
        .bind(LOCK_KEY)
        .fetch_one(&mut *conn)
        .await?;
    if !locked {
        return Ok(None);
    }
    // パニックしても必ず解放する（解放せずにプールへ戻すと、その接続の寿命まで誰も照合できない）。
    let result = AssertUnwindSafe(run_locked(deps)).catch_unwind().await;
    let _ = sqlx::query("SELECT pg_advisory_unlock($1)")
        .bind(LOCK_KEY)
        .execute(&mut *conn)
        .await;
    match result {
        Ok(r) => r,
        Err(panic) => std::panic::resume_unwind(panic),
    }
}

async fn run_locked(deps: &ReconcileDeps) -> Result<Option<ReconcileReport>, ReconcileError> {
    let batch = deps.batch_size.clamp(1, MAX_BATCH);
    let Turn::Go { after } = claim_turn(&deps.db, deps.interval).await? else {
        return Ok(None);
    };
    let page = deps.directory.users_after(after.as_ref(), batch).await?;
    let mut report = ReconcileReport {
        read: page.len(),
        ..ReconcileReport::default()
    };
    let mut done = 0;
    if !page.is_empty() {
        let admin = KeycloakAdmin::from_config(&deps.http, &deps.auth)?;
        // トークンを取れない（Keycloak に届かない）ときは、位置を進めずに止める。
        let mut kc = admin.session().await?;
        done = reconcile_page(deps, &mut kc, &page, &mut report).await?;
    }
    if report.skipped_invalid_id > 0 {
        // 回ごとに 1 行（人ごとには出さない）。入口で断っているので、この人たちはログインもアプリのゲートウェイも
        // 使えない。残ったタプルは運用者が外す（D-205）。
        tracing::warn!(
            skipped = report.skipped_invalid_id,
            "照合: id が識別子に使えない人を飛ばしました（入口で断っている人・OpenFGA に残るタプルは手で外す）"
        );
    }
    match cursor_move(page.len(), batch, done) {
        CursorMove::Rewind => {
            // 行は消さない（最後に照合を始めた時刻を残す）。位置だけを外す。
            // tenant-sql: allow(全テナントを順に照合する保守ジョブの 1 行だけの位置の表・id = 1)
            sqlx::query(
                "UPDATE membership_reconcile_cursor SET cursor_tenant_id = NULL, \
                   cursor_user_id = NULL, updated_at = now() WHERE id = 1",
            )
            .execute(&deps.db)
            .await?;
            report.wrapped = true;
        }
        CursorMove::After(i) => {
            if let Some(last) = page.get(i) {
                save_cursor(&deps.db, last).await?;
            }
        }
        CursorMove::Stay => {}
    }
    Ok(Some(report))
}

/// 次の回の続きの位置の動かし方。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CursorMove {
    /// 最後まで読んだ。次の回は頭から。
    Rewind,
    /// ページの `i` 番目の人の次から。
    After(usize),
    /// 動かさない（1 人も終えていない）。
    Stay,
}

/// `batch` 人を頼んで `page_len` 人が返り、頭から `done` 人を終えたときの続きの位置（純粋関数）。
fn cursor_move(page_len: usize, batch: usize, done: usize) -> CursorMove {
    if done == page_len && page_len < batch {
        CursorMove::Rewind
    } else if done == 0 {
        CursorMove::Stay
    } else {
        CursorMove::After(done.min(page_len) - 1)
    }
}

/// 1 ページを照合し、頭から何人を終えたかを返す（Keycloak に届かなくなったら、そこで止める）。
pub(crate) async fn reconcile_page(
    deps: &ReconcileDeps,
    kc: &mut AdminSession<'_>,
    page: &[DirectoryEntry],
    report: &mut ReconcileReport,
) -> Result<usize, ReconcileError> {
    // id が識別子に使えない人（[`usable_tenant`]・入口で断る人）は、ロールの記録も OpenFGA も Keycloak も読まない。
    let usable: Vec<DirectoryEntry> = page
        .iter()
        .filter(|entry| usable_tenant(entry).is_some())
        .cloned()
        .collect();
    let recorded = deps.directory.recorded_roles_of(&usable).await?;
    let layout = group_layout(&deps.auth);
    // 外したものの監査（ハッシュチェーンにつなぐ・GAP-78）。
    let sink = AuditRecorder::new(deps.db.clone());
    let mut done = 0;
    let mut streak = 0;
    for (i, entry) in page.iter().enumerate() {
        let roles = recorded.get(entry).map_or(&[][..], Vec::as_slice);
        match reconcile_user(deps, &sink, kc, entry, roles, layout).await {
            UserOutcome::Untouched => {}
            UserOutcome::InvalidId => report.skipped_invalid_id += 1,
            UserOutcome::Checked {
                orgs,
                roles,
                audit_failed,
            } => {
                report.checked += 1;
                report.revoked_orgs += orgs.len();
                if let (false, Some(tenant)) = (orgs.is_empty(), usable_tenant(entry)) {
                    report.left.push(LeftOrgs {
                        tenant,
                        user_id: entry.user_id.clone(),
                        orgs,
                    });
                }
                report.revoked_roles += roles;
                report.audit_failed += audit_failed;
            }
            UserOutcome::NotFound => report.not_found += 1,
            UserOutcome::DirectoryFailed(e) => {
                report.failed += 1;
                tracing::warn!(error = %e, "照合: AD対応表を読めません（この回を止め、所属は外さない）");
                return Ok(done);
            }
            UserOutcome::Failed(e) => {
                report.failed += 1;
                if matches!(e, KeycloakAdminError::Status { status: 403, .. }) {
                    // 権限の誤り（provisioner に利用者を読む権限が無い）は、どの人でも同じに断られる。1 人ずつ warn を
                    // 出し続けずに、1 行で言ってこの回を止める（位置は進めない・誰も外さない）。
                    tracing::warn!(error = %e,
                        "照合: provisioner に利用者を読む権限がありません（realm-management の view-users を付けてください）。この回を止めます");
                    return Ok(done);
                }
                streak += 1;
                tracing::warn!(tenant_id = %entry.tenant_id, user = %entry.user_id, error = %e,
                    "照合: Keycloak から所属を読めません（この人は外さない）");
                if streak < MAX_FAILURE_STREAK && i + 1 < page.len() {
                    continue;
                }
                // 続けて失敗した（かページの終わり）。Keycloak に届くかを、トークンを取り直して確かめる。届けばこの人たちの
                // 失敗はこの人たちだけのものなので先へ進む（同じ人で毎回止まらない）。
                if let Err(e) = kc.refresh_token().await {
                    tracing::warn!(error = %e, "照合: Keycloak に届きません（この回を止め、次の回に読み直す）");
                    return Ok(done);
                }
            }
        }
        streak = 0;
        done = i + 1;
    }
    Ok(done)
}

/// 1 人の照合の結果。
enum UserOutcome {
    /// 照合するタプルが無い（Keycloak を読んでいない）。
    Untouched,
    /// id が識別子に使えない（[`usable_tenant`]・OpenFGA も Keycloak も読んでいない）。
    InvalidId,
    /// 照合した（外した組織と、外した部署の数・監査に残せなかった行の数）。
    Checked {
        orgs: Vec<String>,
        roles: usize,
        audit_failed: usize,
    },
    /// Keycloak にいない（外さない）。
    NotFound,
    /// AD対応表を読めない（外さず、その回を止める）。
    DirectoryFailed(StorageError),
    /// Keycloak を読めない（外さない）。
    Failed(KeycloakAdminError),
}

/// 1 人を照合する（本文はモジュールの説明）。
async fn reconcile_user(
    deps: &ReconcileDeps,
    sink: &dyn AuditSink,
    kc: &mut AdminSession<'_>,
    entry: &DirectoryEntry,
    recorded_roles: &[String],
    layout: GroupLayout,
) -> UserOutcome {
    let Some(tenant) = usable_tenant(entry) else {
        return UserOutcome::InvalidId;
    };
    let tenant_id = tenant.as_str();
    let authz = &*deps.authz;
    let ns = Namespace::for_tenant(tenant_id);
    let subject = ns.user(&entry.user_id);

    // 1. OpenFGA の今のタプル（Keycloak より先に読む）。読めなければその種類は外さない。
    let orgs = org_member::current_orgs(authz, &subject, &ns)
        .await
        .unwrap_or_default();
    let candidates: Vec<String> = if recorded_roles.is_empty() {
        Vec::new()
    } else {
        role_member::current_roles(authz, &subject, &ns)
            .await
            .unwrap_or_default()
            .into_iter()
            .filter(|role| recorded_roles.contains(role))
            .collect()
    };
    if orgs.is_empty() && candidates.is_empty() {
        return UserOutcome::Untouched;
    }

    // 2. Keycloak の所属。外す前にすべて読む。member であるべきロールはログインの同期と同じ決め方
    //    （role_member::desired_roles・D-140）。まず所属グループだけで決め、それで残らない候補があるときだけ属性 roles を
    //    読んで決め直す（属性 roles を足して決めた集合は、所属グループだけで決めた集合を含む）。
    let groups = match kc.user_group_paths(&entry.user_id).await {
        Ok(Some(groups)) => groups,
        Ok(None) => return UserOutcome::NotFound,
        Err(e) => return UserOutcome::Failed(e),
    };
    let by_groups = role_member::desired_roles(&[], &groups, tenant_id, layout);
    let ctx = AuthContext::new(
        Principal {
            kind: PrincipalKind::User,
            id: entry.user_id.clone(),
            email: None,
            groups: groups.clone(),
            roles: vec![],
            tenant_id: Some(entry.tenant_id.clone()),
        },
        by_groups.org.clone(),
        tenant.clone(),
    );
    let mapped = match deps.directory.admin().mapped_roles(&ctx, &groups).await {
        Ok(mapped) => mapped,
        Err(error) => return UserOutcome::DirectoryFailed(error),
    };
    let mut stale_roles: Vec<String> = candidates
        .into_iter()
        .filter(|role| !by_groups.contains(role) && !mapped.contains(role))
        .collect();
    if !stale_roles.is_empty() {
        let roles = match kc.user_attribute(&entry.user_id, ROLES_ATTRIBUTE).await {
            Ok(Some(roles)) => roles,
            Ok(None) => return UserOutcome::NotFound,
            Err(e) => return UserOutcome::Failed(e),
        };
        let desired = role_member::desired_roles(&roles, &groups, tenant_id, layout);
        stale_roles.retain(|role| !desired.contains(role));
    }

    // 3. 外す（ログインの同期と同じ手順）。外したものは監査に残す（ロールの行の組織はログインの同期と同じく、ロールを
    //    持つ組織。台帳がその部署の組織のロールとしている部署はその組織、ほかは `AuthContext` と同じ規則の利用者の組織・
    //    role_member::role_owner_org・role_member::with_ledger_sources）。
    let audit = MembershipAudit::new(sink, MembershipSource::Reconcile, &tenant, &entry.user_id);
    let user_org = org_of_groups(&groups, tenant_id, layout);
    let keep = org_member::orgs_kept_by_reconcile(&groups, tenant_id, layout);
    let revoked_orgs = org_member::revoke_stale(authz, &audit, &subject, &ns, &orgs, &keep).await;
    let stale_roles = if stale_roles.is_empty() {
        Vec::new()
    } else {
        role_member::with_ledger_sources(&deps.directory, tenant_id, &stale_roles).await
    };
    let revoked_roles =
        role_member::revoke_roles(authz, &audit, &user_org, &subject, &ns, &stale_roles).await;
    if !revoked_orgs.is_empty() || !revoked_roles.is_empty() {
        tracing::info!(%tenant_id, user = %entry.user_id, orgs = ?revoked_orgs, roles = ?revoked_roles,
            "照合: 所属グループ・属性 roles から外れた人の member を外した");
    }
    if !revoked_roles.is_empty() {
        after_roles_revoked(deps, entry, &tenant, &groups, user_org, &revoked_roles).await;
    }
    UserOutcome::Checked {
        orgs: revoked_orgs,
        roles: revoked_roles.len(),
        audit_failed: audit.failed(),
    }
}

/// ディレクトリの 1 人の tenant_id と id が識別子に使えれば、そのテナントを返す（使えなければ `None`）。
///
/// id はログインとセッションの更新の入口と同じ [`authz::validate_user_id`] で確かめる（D-205）。入口で断る人を
/// ここで照合すると、`|` を含む人（OpenFGA は受け付ける）の `<tenant>|` の後ろを local id として扱えない。
fn usable_tenant(entry: &DirectoryEntry) -> Option<TenantId> {
    let tenant = TenantId::parse(entry.tenant_id.as_str()).ok()?;
    authz::validate_user_id(&entry.user_id).ok()?;
    Some(tenant)
}

/// ロールを外した後: 写し（AI 活用分析の部署集計）から消し、構造化データの購読へ知らせる（ログインの同期と同じ）。
///
/// `org` はログインの同期と同じ組織（`AuthContext` と同じ規則）。
async fn after_roles_revoked(
    deps: &ReconcileDeps,
    entry: &DirectoryEntry,
    tenant: &TenantId,
    groups: &[String],
    org: String,
    revoked: &[String],
) {
    if let Err(e) = deps
        .directory
        .remove_user_roles(&entry.tenant_id, &entry.user_id, revoked)
        .await
    {
        tracing::warn!(error = %e, "照合: directory_user_role から外せません（次のログインで置き換わる）");
    }
    let ctx = AuthContext::new(
        Principal {
            kind: PrincipalKind::User,
            id: entry.user_id.clone(),
            email: None,
            groups: groups.to_vec(),
            roles: vec![],
            tenant_id: Some(entry.tenant_id.clone()),
        },
        org,
        tenant.clone(),
    );
    if let Err(e) = deps.data.notify_authz_changed(&ctx, None).await {
        tracing::warn!(error = %e, "照合: SSE へのロール変更の通知に失敗（購読は TTL で引き直す）");
    }
}

/// この回を進めるか（[`claim_turn`]）。
enum Turn {
    /// 前の回（どのサーバーの回でも）から間隔の [`INTERVAL_SLACK`] が経っていない。
    TooSoon,
    /// 進める。`after` は続きの位置（最後に照合を終えた人・無ければ頭から）。
    Go { after: Option<DirectoryEntry> },
}

/// この回を進めてよいかを決め、進めるなら最後に照合を始めた時刻を今にして、続きの位置を返す。
///
/// ロックを持って呼ぶ（読むのと始めた時刻を書くのが、ほかのサーバーと重ならない）。時刻は DB の時刻で比べる
/// （サーバーの時計のずれに左右されない）。
async fn claim_turn(db: &PgPool, interval: Duration) -> Result<Turn, sqlx::Error> {
    // tenant-sql: allow(全テナントを順に照合する保守ジョブの 1 行だけの位置の表・id = 1)
    let row: Option<(Option<String>, Option<String>, bool)> = sqlx::query_as(
        "SELECT cursor_tenant_id, cursor_user_id, \
                coalesce(last_run_at > now() - make_interval(secs => $1), false) \
         FROM membership_reconcile_cursor WHERE id = 1",
    )
    .bind(interval.as_secs_f64() * INTERVAL_SLACK)
    .fetch_optional(db)
    .await?;
    let (tenant_id, user_id, too_soon) = row.unwrap_or((None, None, false));
    if too_soon {
        return Ok(Turn::TooSoon);
    }
    // tenant-sql: allow(全テナントを順に照合する保守ジョブの 1 行だけの位置の表・id = 1)
    sqlx::query(
        "INSERT INTO membership_reconcile_cursor (id, last_run_at) VALUES (1, now()) \
         ON CONFLICT (id) DO UPDATE SET last_run_at = now()",
    )
    .execute(db)
    .await?;
    let after = match (tenant_id, user_id) {
        (Some(tenant_id), Some(user_id)) => Some(DirectoryEntry { tenant_id, user_id }),
        _ => None,
    };
    Ok(Turn::Go { after })
}

async fn save_cursor(db: &PgPool, last: &DirectoryEntry) -> Result<(), sqlx::Error> {
    // tenant-sql: allow(全テナントを順に照合する保守ジョブの 1 行だけの位置の表・id = 1)
    sqlx::query(
        "INSERT INTO membership_reconcile_cursor (id, cursor_tenant_id, cursor_user_id) \
         VALUES (1, $1, $2) \
         ON CONFLICT (id) DO UPDATE SET cursor_tenant_id = excluded.cursor_tenant_id, \
           cursor_user_id = excluded.cursor_user_id, updated_at = now()",
    )
    .bind(&last.tenant_id)
    .bind(&last.user_id)
    .execute(db)
    .await?;
    Ok(())
}

// 識別子に使えない id の人を数えて飛ばす試し（OpenFGA・Keycloak・DB に触れないことを含む・D-205）。
#[cfg(test)]
#[path = "membership_reconcile_skip_tests.rs"]
mod skip_tests;

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::{cursor_move, usable_tenant, CursorMove, MembershipReconcileConfig};
    use storage::DirectoryEntry;

    #[test]
    fn config_defaults_to_every_minute_500_users() {
        // 設定を書かない構成（既存のデプロイ）でも、既定で動く。
        let c: MembershipReconcileConfig = serde_json::from_value(serde_json::json!({})).unwrap();
        assert!(c.enabled);
        assert_eq!((c.interval_secs, c.batch_size), (60, 500));
        let c: MembershipReconcileConfig =
            serde_json::from_value(serde_json::json!({ "enabled": false, "batch_size": 50 }))
                .unwrap();
        assert!(!c.enabled);
        assert_eq!((c.interval_secs, c.batch_size), (60, 50));
    }

    #[test]
    fn users_whose_ids_cannot_be_identifiers_are_not_reconciled() {
        let entry = |tenant_id: &str, user_id: &str| DirectoryEntry {
            tenant_id: tenant_id.into(),
            user_id: user_id.into(),
        };
        assert_eq!(
            usable_tenant(&entry("acme", "0b6f3a52-8f1e-4c1a-9d1e-2f7a2c1b9e10"))
                .map(|t| t.to_string()),
            Some("acme".to_string())
        );
        // 入口（ログイン・セッションの更新・アプリのゲートウェイ）が断る sub と、使えない tenant_id は照合しない（D-205）。
        for (tenant_id, user_id) in [
            ("acme", "f:ldap:bob"),
            ("acme", "a#b"),
            ("acme", "a|b"),
            ("acme", "a b"),
            ("ac|me", "alice"),
        ] {
            assert!(
                usable_tenant(&entry(tenant_id, user_id)).is_none(),
                "{tenant_id:?} {user_id:?}"
            );
        }
    }

    #[test]
    fn cursor_moves_past_finished_users_and_rewinds_at_the_end() {
        // 頼んだ数より少なく返り、すべて終えた: 最後まで読んだので頭から。空のページも同じ。
        assert_eq!(cursor_move(3, 500, 3), CursorMove::Rewind);
        assert_eq!(cursor_move(0, 500, 0), CursorMove::Rewind);
        // 頼んだ数だけ返った: 続きがあるかもしれないので、最後の人の次から（次の回が空なら頭へ）。
        assert_eq!(cursor_move(500, 500, 500), CursorMove::After(499));
        // 途中で止めた（Keycloak に届かない）: 終えた人の次から。1 人も終えていなければ動かさない。
        assert_eq!(cursor_move(3, 500, 1), CursorMove::After(0));
        assert_eq!(cursor_move(3, 500, 0), CursorMove::Stay);
    }
}
