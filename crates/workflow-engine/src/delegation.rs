//! 実行主体・委譲モデル（Task 10.4a・engine.md §6/§10・FR-12 最重要・confused-deputy 防御）。
//!
//! 委譲 = 対象オブジェクトへの通常 relation タプル（subject = workflow プリンシパル）＋
//! `workflow_delegation` 行での台帳管理（human 承認済み・engine.md §6.6）。
//!
//! - 有効化（[`enable`](DelegationStore::enable)）: 有効化者が自分の権限範囲内から (object, relation) を
//!   明示委譲する。範囲外が 1 つでも混じれば**全体拒否**（fail-closed・部分委譲しない）。
//! - run 開始時チェック（[`check_run_start`](DelegationStore::check_run_start)）: 3 条件を満たさなければ
//!   run を開始せず registration を `suspended_reconsent` へ（黙って動き続けない）。
//! - 棚卸し（[`inventory`](DelegationStore::inventory)）: 委譲者の失権を検知しタプル撤去＋停止（二段目）。

use std::sync::Arc;

use authz::{AuthContext, AuthzClient, Consistency, FgaObject, Namespace, Relation};
use sqlx::{PgConnection, PgPool};
use storage::audit::{actor_ctx, record_on, AuditAction, AuditEntry, Chain, Decision};
use uuid::Uuid;

/// 自動停止の主体（監査の actor・人が止めたときは `workflow.disable` がその人で残る）。
pub const SUSPEND_ACTOR: &str = "system:workflow-delegation";

/// 自動で止めた理由（監査に残す種類）。
#[derive(Debug, Clone, Copy)]
enum SuspendReason {
    /// 宣言したスコープに、同意していないものがある。
    ScopeNotConsented,
    /// 委譲の記録が壊れていて、確かめられない。
    BrokenDelegation,
    /// 委譲した人が、対象への権限を失った。
    DelegatorLostAccess,
}

impl SuspendReason {
    fn as_str(self) -> &'static str {
        match self {
            SuspendReason::ScopeNotConsented => "scope_not_consented",
            SuspendReason::BrokenDelegation => "broken_delegation",
            SuspendReason::DelegatorLostAccess => "delegator_lost_access",
        }
    }
}

/// 委譲 1 件の付与要求（有効化者が選んだ (object, relation)）。
#[derive(Debug, Clone)]
pub struct GrantRequest {
    /// 委譲する declared_scope（例: `storage.read`）。
    pub scope: String,
    /// 対象 FGA オブジェクト（`Namespace` 由来・例: `folder:<tenant>|<id>`）。
    pub object: FgaObject,
    /// 付与する relation（viewer/editor/can_use 等）。
    pub relation: Relation,
}

/// run 開始可否の判定結果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RunAdmission {
    /// 開始可。
    Ok,
    /// 委譲不成立で開始不可（registration は suspended_reconsent 済み）。
    DelegationInvalid(String),
}

/// 委譲操作のエラー。
#[derive(Debug, thiserror::Error)]
pub enum DelegationError {
    #[error("有効化者の権限範囲外の委譲が含まれます: {0}")]
    OutOfScope(String),
    /// 同じ (scope, 対象) に relation の違う委譲が並んでいる（[`DelegationStore::enable`] が全体を断る）。
    #[error("同じ操作と対象に違う relation の委譲が並んでいます: {0}")]
    ConflictingGrants(String),
    #[error("registration が見つかりません")]
    NotRegistered,
    #[error("認可エラー: {0}")]
    Authz(String),
    #[error("内部エラー: {0}")]
    Internal(String),
}

#[allow(clippy::needless_pass_by_value)]
fn map_db(e: sqlx::Error) -> DelegationError {
    DelegationError::Internal(format!("db: {e}"))
}

/// 対象をワークフローへ委譲している**現在有効な**委譲元のうち、`required` を満たす relation で委譲した
/// 者（最後に付与したユーザーの subject local id）。
///
/// 構造化データの schedule / event run は、ワークフロー主体に委譲されたテーブルを**委譲元ユーザーの
/// 権限で**読み書きする（行述語・フィールドマスクを委譲元で評価する・Task 15.7）。
///
/// 委譲元は**その操作に足る relation を自ら委譲した者**からだけ選ぶ（書込なら editor / owner・読取なら
/// viewer 以上）。台帳の一意キーは (delegator, scope, object_ref) なので、委譲元の違う行が同じ対象に並びうる
/// （再同意は委譲を組の単位で置き換えるようになったが〔BUG-130〕、それより前に B が editor・A が viewer で
/// 委譲した保存済みの台帳には両方の行が残っている）。relation を見ずに最新の委譲元を選ぶと、B のタプルで
/// 入口の検査を通った書込が、書込を委譲していない A の権限で走る（confused-deputy・R3-2）。
/// 該当が無ければ `None`（呼び出し側は拒否する・fail-closed）。委譲元が今も権限を持つかは呼び出し側の
/// 読み書き自体（委譲元の AuthContext で OpenFGA に問う）が確かめる。
pub async fn active_delegator(
    db: &PgPool,
    tenant_id: &str,
    workflow_id: Uuid,
    object: &FgaObject,
    required: Relation,
) -> Result<Option<String>, DelegationError> {
    let satisfying = relations_satisfying(required);
    sqlx::query_scalar(
        "SELECT delegator FROM workflow_delegation \
         WHERE tenant_id = $1 AND workflow_id = $2 AND object_ref = $3 AND revoked_at IS NULL \
           AND relation = ANY($4) \
         ORDER BY granted_at DESC, delegator LIMIT 1",
    )
    .bind(tenant_id)
    .bind(workflow_id)
    .bind(object.as_str())
    .bind(satisfying)
    .fetch_optional(db)
    .await
    .map_err(map_db)
}

/// 委譲元 `delegator` が `required` を満たす relation でワークフローへ委譲している、**現在有効な**
/// 対象（`object_ref` が `prefix` で始まるもの・例 `data_table:`）。上限 `limit` 件（超過分は返さない
/// ＝到達できる対象が減る方向・fail-closed）。
///
/// 構造化データの schedule / event run が、入口のテーブルから結合・リンクで辿ってよいテーブルの天井を
/// 組むのに使う（engine.md §6.8「委譲していないテーブルは、委譲元が読めても読めない」）。委譲元本人が
/// 委譲したものだけを数える（他の委譲元が委譲したテーブルを、この委譲元の権限で読まない）。
pub async fn delegated_objects(
    db: &PgPool,
    tenant_id: &str,
    workflow_id: Uuid,
    delegator: &str,
    prefix: &str,
    required: Relation,
    limit: i64,
) -> Result<Vec<String>, DelegationError> {
    let satisfying = relations_satisfying(required);
    sqlx::query_scalar(
        "SELECT DISTINCT object_ref FROM workflow_delegation \
         WHERE tenant_id = $1 AND workflow_id = $2 AND delegator = $3 AND revoked_at IS NULL \
           AND relation = ANY($4) AND starts_with(object_ref, $5) \
         ORDER BY object_ref LIMIT $6",
    )
    .bind(tenant_id)
    .bind(workflow_id)
    .bind(delegator)
    .bind(satisfying)
    .bind(prefix)
    .bind(limit)
    .fetch_all(db)
    .await
    .map_err(map_db)
}

/// `required` を含意する委譲の relation（`data_table` の `owner ⊇ editor ⊇ viewer`・
/// `crates/authz/model/authorization-model.fga` の定義に従う）。それ以外の relation は自身だけ。
fn relations_satisfying(required: Relation) -> Vec<&'static str> {
    match required {
        Relation::Viewer => vec!["viewer", "editor", "owner"],
        Relation::Editor => vec!["editor", "owner"],
        other => vec![other.as_str()],
    }
}

/// 委譲・登録の管理（authz クライアント＋DB）。
#[derive(Clone)]
pub struct DelegationStore {
    db: PgPool,
    authz: Arc<dyn AuthzClient>,
    /// テーブルの委譲タプルを撤去したときに data へ知らせる先（Task 15.7・任意）。
    data: Option<data::DataStore>,
}

impl DelegationStore {
    pub fn new(db: PgPool, authz: Arc<dyn AuthzClient>) -> Self {
        DelegationStore {
            db,
            authz,
            data: None,
        }
    }

    /// 棚卸しで `data_table` の委譲タプルを撤去したとき、data に ReBAC の変更を知らせる
    /// （配信の認可の世代・材料化の前提を引き直させる・[`data::DataStore::after_table_rebac_changed`]）。
    #[must_use]
    pub fn with_data(mut self, data: data::DataStore) -> Self {
        self.data = Some(data);
        self
    }

    /// ワークフローを有効化し委譲を付与する（engine.md §10.1・全体 fail-closed）。
    ///
    /// 手順: ①各 grant について有効化者が当該 relation を**現に持つか**を check（1 つでも欠ければ
    /// 全体拒否）→ ②workflow プリンシパルへ FGA タプル書込＋delegation 行記録＋registration 更新。
    ///
    /// [`crate::enable_blockers`] と、有効化する人のアカウントの制限でのモデルの照合（[`crate::user_model_blockers`]・
    /// D-196）を通らない。本番の入口（`POST /workflows/{id}/enable` → [`RegistrationService`](crate::RegistrationService)
    /// の `enable_with`）からは呼ばず、テスト（`api/tests/workflow_http_it.rs`・`workflow-engine/tests/delegation_it.rs`
    /// など）だけが使う。結合テストが外のクレートから呼ぶため `pub` のままにする。
    pub async fn enable(
        &self,
        enabler: &AuthContext,
        workflow_id: Uuid,
        version: i64,
        declared_scopes: &[String],
        grants: &[GrantRequest],
    ) -> Result<(), DelegationError> {
        let mut tx = self.db.begin().await.map_err(map_db)?;
        self.enable_within(
            &mut tx,
            enabler,
            workflow_id,
            version,
            declared_scopes,
            grants,
        )
        .await?;
        tx.commit().await.map_err(map_db)?;
        Ok(())
    }

    /// [`enable`](Self::enable) の本体（呼び出し側 TX に同居させる版）。
    ///
    /// [`RegistrationService`](crate::registration::RegistrationService) がトリガ実体化と
    /// **単一 TX** で有効化するために分離（enable コミット済みなのにトリガ未実体化、の中間状態を作らない）。
    /// FGA タプルは TX 外で先に書く（失敗時は未コミットで戻る＝all-or-nothing・従来と同じ）。
    ///
    /// 返すのは、同意から外れて取り消した委譲（ほかの委譲元の行も含む・呼び出し側が監査に残す）。
    pub(crate) async fn enable_within(
        &self,
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
        enabler: &AuthContext,
        workflow_id: Uuid,
        version: i64,
        declared_scopes: &[String],
        grants: &[GrantRequest],
    ) -> Result<Vec<RevokedDelegation>, DelegationError> {
        let tenant = enabler.tenant_id();
        // ⓪ 同じ (scope, 対象) に relation の違う grant を断る（タプルを書く前に・全体拒否）。台帳の一意キーは
        //    (委譲元, scope, 対象) なので、両方のタプルを書くと台帳には後の relation の 1 行しか残らない。もう一方の
        //    タプルは台帳に載らないまま残り、その後の取り消し・再同意・削除で外れない。画面は scope ごとに relation を
        //    1 つに決めて送るので、API を直接呼んだときだけ起きる。同じ組の重なり（relation も同じ）はそのまま通す。
        let mut relation_of: std::collections::BTreeMap<(&str, &str), &str> =
            std::collections::BTreeMap::new();
        for g in grants {
            let key = (g.scope.as_str(), g.object.as_str());
            match relation_of.insert(key, g.relation.as_str()) {
                Some(prev) if prev != g.relation.as_str() => {
                    return Err(DelegationError::ConflictingGrants(format!(
                        "{} on {}（{prev} と {}）",
                        g.scope,
                        g.object.as_str(),
                        g.relation.as_str()
                    )));
                }
                _ => {}
            }
        }
        // ① 範囲検証: 有効化者が全 grant の relation を持つか（1 つでも欠ければ全体拒否）。
        for g in grants {
            let ok = self
                .authz
                .check(
                    &enabler.subject(),
                    g.relation,
                    &g.object,
                    Consistency::HigherConsistency,
                )
                .await
                .map_err(|e| DelegationError::Authz(e.to_string()))?;
            if !ok {
                return Err(DelegationError::OutOfScope(format!(
                    "{} on {}",
                    g.relation.as_str(),
                    g.object.as_str()
                )));
            }
        }

        // ② 付与。FGA タプルを**先に**書き（失敗したら DB は未コミットのまま return＝all-or-nothing）、
        //    その後 DB を単一 TX でコミットする。コミット済み registration は必ずタプルを伴う。
        let wf_subject = enabler.ns().workflow_principal(&workflow_id.to_string());
        for g in grants {
            self.authz
                .write_tuple(&wf_subject, g.relation, &g.object)
                .await
                .map_err(|e| DelegationError::Authz(e.to_string()))?;
        }

        // 再有効化で外れた委譲（新 grant 集合に無い既存 active 行）を撤去する。旧タプルを残すと
        // ユーザーが同意から外したオブジェクトへワークフローが到達し続ける（P1）。外れたかは (scope, 対象, relation)
        // の組で見る: 同じ対象の relation を狭めた（editor → viewer）ときも、前の広い委譲を撤去する（BUG-130）。
        let keep: Vec<KeptGrant<'_>> = grants
            .iter()
            .map(|g| KeptGrant {
                scope: &g.scope,
                object_ref: g.object.as_str(),
                relation: g.relation.as_str(),
            })
            .collect();
        lock_registration(tx, tenant, workflow_id).await?;
        let revoked = self
            .revoke_except_within(tx, tenant, workflow_id, &keep)
            .await?;

        sqlx::query(
            "INSERT INTO workflow_registration \
             (tenant_id, workflow_id, org, status, enabled_version, consented_scopes, enabled_by) \
             VALUES ($1, $2, $3, 'enabled', $4, $5, $6) \
             ON CONFLICT (tenant_id, workflow_id) DO UPDATE SET \
               status = 'enabled', enabled_version = $4, consented_scopes = $5, \
               enabled_by = $6, updated_at = now()",
        )
        .bind(tenant)
        .bind(workflow_id)
        .bind(enabler.org())
        .bind(version)
        .bind(declared_scopes)
        .bind(&enabler.principal().id)
        .execute(&mut **tx)
        .await
        .map_err(map_db)?;

        for g in grants {
            sqlx::query(
                "INSERT INTO workflow_delegation \
                 (tenant_id, workflow_id, delegator, scope, object_ref, relation) \
                 VALUES ($1, $2, $3, $4, $5, $6) \
                 ON CONFLICT (tenant_id, workflow_id, delegator, scope, object_ref) \
                 DO UPDATE SET relation = $6, revoked_at = NULL, granted_at = now()",
            )
            .bind(tenant)
            .bind(workflow_id)
            .bind(&enabler.principal().id)
            .bind(&g.scope)
            .bind(g.object.as_str())
            .bind(g.relation.as_str())
            .execute(&mut **tx)
            .await
            .map_err(map_db)?;
        }

        // workflow プリンシパルが**自身の定義（artifact:workflow_id）**を読めるようにする
        // （schedule/event run が IR を workflow 権限で取得する・engine.md §6.2）。**コミット前**に書き、
        // 失敗時は enabled にしない（DB は enabled なのに IR を読めず launch が落ちる状態を防ぐ・all-or-nothing）。
        let wf_artifact = enabler.ns().artifact(&workflow_id.to_string());
        self.authz
            .write_tuple(&wf_subject, authz::Relation::Viewer, &wf_artifact)
            .await
            .map_err(|e| DelegationError::Authz(e.to_string()))?;

        Ok(revoked.into_iter().map(RevokedDelegation::from).collect())
    }

    /// `keep` に無い委譲（(scope, 対象, relation) の組）を取り消す（呼び出し側 TX）。FGA のタプルを先に撤去し、
    /// 撤去できたら台帳の行を revoke する（撤去に失敗したら Err で戻り、TX はコミットされない＝台帳は有効のまま
    /// 残り、次の取り消しでもう一度撤去する）。
    ///
    /// 組で見るので、同じ対象の relation を狭めた再同意（editor → viewer）でも前の広い委譲が外れる（BUG-130。以前は
    /// 対象の単位で見ていたので、editor のタプルと台帳の行が残った）。タプルは (relation, 対象) ごとに 1 つで、委譲元・
    /// scope が違う行で共有するので、残す組のどれかが同じ (relation, 対象) を使っていれば撤去しない（台帳の行だけ revoke
    /// する）。委譲元は見ない（ほかの委譲元の同じ組の行は残す・従来どおり）。
    ///
    /// 再同意で外れた委譲の撤去（[`Self::enable_within`]）と「権限も取り消す」（[`Self::revoke_all_within`]・
    /// BUG-102・D-90）が同じ経路を通る。台帳の行は `FOR UPDATE` で取り、同時の有効化と取り違えない。
    /// 返すのは取り消した行。
    async fn revoke_except_within(
        &self,
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
        tenant: &str,
        workflow_id: Uuid,
        keep: &[KeptGrant<'_>],
    ) -> Result<Vec<DelegationRow>, DelegationError> {
        let active: Vec<DelegationRow> = sqlx::query_as(
            "SELECT workflow_id, delegator, scope, object_ref, relation FROM workflow_delegation \
             WHERE tenant_id = $1 AND workflow_id = $2 AND revoked_at IS NULL \
             ORDER BY scope, object_ref, delegator FOR UPDATE",
        )
        .bind(tenant)
        .bind(workflow_id)
        .fetch_all(&mut **tx)
        .await
        .map_err(map_db)?;
        let stale: Vec<DelegationRow> = active
            .into_iter()
            .filter(|d| {
                !keep.iter().any(|k| {
                    k.scope == d.scope && k.object_ref == d.object_ref && k.relation == d.relation
                })
            })
            .collect();
        let wf_subject = Namespace::for_tenant(tenant).workflow_principal(&workflow_id.to_string());
        let mut removed: std::collections::BTreeSet<(&str, &str)> =
            std::collections::BTreeSet::new();
        for d in &stale {
            let tuple = (d.relation.as_str(), d.object_ref.as_str());
            // 残す組が同じタプルを使っている・もう撤去した。
            if keep.iter().any(|k| (k.relation, k.object_ref) == tuple) || !removed.insert(tuple) {
                continue;
            }
            if let Some(relation) = Relation::parse(&d.relation) {
                // 行は tenant_id = tenant で絞り込み済み。tenant 部の不一致（台帳破損・改竄）も None。
                let Some(obj) = FgaObject::from_qualified(&d.object_ref, tenant) else {
                    tracing::error!(object_ref = %d.object_ref, tenant = %tenant, "委譲台帳の object_ref が不正形式またはテナント不一致（撤去スキップ）");
                    continue;
                };
                self.authz
                    .delete_tuple(&wf_subject, relation, &obj)
                    .await
                    .map_err(|e| DelegationError::Authz(e.to_string()))?;
            }
        }
        for d in &stale {
            sqlx::query(
                "UPDATE workflow_delegation SET revoked_at = now() \
                 WHERE tenant_id = $1 AND workflow_id = $2 AND delegator = $3 \
                   AND scope = $4 AND object_ref = $5 AND revoked_at IS NULL",
            )
            .bind(tenant)
            .bind(workflow_id)
            .bind(&d.delegator)
            .bind(&d.scope)
            .bind(&d.object_ref)
            .execute(&mut **tx)
            .await
            .map_err(map_db)?;
        }
        Ok(stale)
    }

    /// ワークフローの有効な委譲をすべて取り消す（「権限も取り消す」・呼び出し側 TX・BUG-102・D-90）。
    ///
    /// 経路は再同意で外れた委譲の撤去と同じ（[`Self::revoke_except_within`]）。ワークフローが自身の定義を
    /// 読むタプル（`artifact#viewer`）は委譲ではないので残す（有効化しない限り run は始まらない）。
    pub(crate) async fn revoke_all_within(
        &self,
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
        tenant: &str,
        workflow_id: Uuid,
    ) -> Result<Vec<RevokedDelegation>, DelegationError> {
        let rows = self
            .revoke_except_within(tx, tenant, workflow_id, &[])
            .await?;
        Ok(rows.into_iter().map(RevokedDelegation::from).collect())
    }

    /// 有効化者が (relation, object) を現に持つかを検査する（イベントトリガ束縛の原資確認等）。
    pub async fn enabler_holds(
        &self,
        enabler: &AuthContext,
        relation: Relation,
        object: &FgaObject,
    ) -> Result<bool, DelegationError> {
        self.authz
            .check(
                &enabler.subject(),
                relation,
                object,
                Consistency::HigherConsistency,
            )
            .await
            .map_err(|e| DelegationError::Authz(e.to_string()))
    }

    /// enabled な registration の (org, enabled_version) を返す（enabled でなければ None）。
    ///
    /// schedule/event run は**有効化した版と org** で実行する（最新版や既定 org でなく）。
    pub async fn registration_info(
        &self,
        tenant_id: &str,
        workflow_id: Uuid,
    ) -> Result<Option<(String, i64)>, DelegationError> {
        let row: Option<(String, Option<i64>)> = sqlx::query_as(
            "SELECT org, enabled_version FROM workflow_registration \
             WHERE tenant_id = $1 AND workflow_id = $2 AND status = 'enabled'",
        )
        .bind(tenant_id)
        .bind(workflow_id)
        .fetch_optional(&self.db)
        .await
        .map_err(map_db)?;
        Ok(row.and_then(|(org, ver)| ver.map(|v| (org, v))))
    }

    /// run 開始時の委譲チェック（engine.md §6.2・fail-closed）。
    ///
    /// 3 条件（registration enabled・委譲有効・declared ⊆ consented）を満たさなければ
    /// registration を `suspended_reconsent` にして `DelegationInvalid` を返す。
    pub async fn check_run_start(
        &self,
        tenant_id: &str,
        workflow_id: Uuid,
        declared_scopes: &[String],
    ) -> Result<RunAdmission, DelegationError> {
        // 1. registration が enabled か＋consented_scopes を得る。
        let row: Option<(String, Vec<String>)> = sqlx::query_as(
            "SELECT status, consented_scopes FROM workflow_registration \
             WHERE tenant_id = $1 AND workflow_id = $2",
        )
        .bind(tenant_id)
        .bind(workflow_id)
        .fetch_optional(&self.db)
        .await
        .map_err(map_db)?;
        let Some((status, consented)) = row else {
            return Ok(RunAdmission::DelegationInvalid("未登録".into()));
        };
        if status != "enabled" {
            return Ok(RunAdmission::DelegationInvalid(format!("status={status}")));
        }
        // 3. declared_scopes ⊆ consented_scopes。
        if let Some(missing) = declared_scopes.iter().find(|s| !consented.contains(s)) {
            let reason = SuspendReason::ScopeNotConsented;
            self.suspend(tenant_id, workflow_id, reason, None).await?;
            return Ok(RunAdmission::DelegationInvalid(format!(
                "scope {missing} が未同意"
            )));
        }
        // 2. 委譲有効: 各委譲について委譲者が今も relation を持つか（PIT-34 の最低線）。
        let delegations = self.active_delegations(tenant_id, workflow_id).await?;
        for d in &delegations {
            let subject = Namespace::for_tenant(tenant_id).user(&d.delegator);
            let Some(obj) = FgaObject::from_qualified(&d.object_ref, tenant_id) else {
                // 台帳が壊れている（形式崩れ・他テナントの object）＝委譲を検証できない
                // → fail-closed で不許可（再同意要求）。
                let reason = SuspendReason::BrokenDelegation;
                self.suspend(tenant_id, workflow_id, reason, Some(&d.delegator))
                    .await?;
                return Ok(RunAdmission::DelegationInvalid(format!(
                    "委譲台帳の object_ref が不正形式またはテナント不一致: {}",
                    d.object_ref
                )));
            };
            let relation = Relation::parse(&d.relation)
                .ok_or_else(|| DelegationError::Internal(format!("bad relation {}", d.relation)))?;
            let ok = self
                .authz
                .check(&subject, relation, &obj, Consistency::HigherConsistency)
                .await
                .map_err(|e| DelegationError::Authz(e.to_string()))?;
            if !ok {
                // 失権を検知 → 停止（次回実行は開始されず再同意要求）。
                let reason = SuspendReason::DelegatorLostAccess;
                self.suspend(tenant_id, workflow_id, reason, Some(&d.delegator))
                    .await?;
                return Ok(RunAdmission::DelegationInvalid(format!(
                    "委譲者 {} が {} on {} を失権",
                    d.delegator,
                    relation.as_str(),
                    d.object_ref
                )));
            }
        }
        Ok(RunAdmission::Ok)
    }

    /// 棚卸しジョブ（engine.md §6.3・二段目）: 委譲者失権を検知しタプル撤去＋停止。
    ///
    /// 失権を検出したワークフロー id を返す（呼び出し側が実行中 run のキャンセルを起動する）。
    pub async fn inventory(&self, tenant_id: &str) -> Result<Vec<Uuid>, DelegationError> {
        let delegations = self.all_active_delegations(tenant_id).await?;
        let mut revoked_workflows: Vec<Uuid> = Vec::new();
        for d in &delegations {
            let subject = Namespace::for_tenant(tenant_id).user(&d.delegator);
            let Some(obj) = FgaObject::from_qualified(&d.object_ref, tenant_id) else {
                tracing::error!(object_ref = %d.object_ref, tenant = %tenant_id, "委譲台帳の object_ref が不正形式またはテナント不一致（棚卸しスキップ）");
                continue;
            };
            let Some(relation) = Relation::parse(&d.relation) else {
                continue;
            };
            let ok = self
                .authz
                .check(&subject, relation, &obj, Consistency::HigherConsistency)
                .await
                .map_err(|e| DelegationError::Authz(e.to_string()))?;
            if !ok {
                let reason = SuspendReason::DelegatorLostAccess;
                // 失権: workflow プリンシパルの FGA タプルを撤去。
                let wf_subject =
                    Namespace::for_tenant(tenant_id).workflow_principal(&d.workflow_id.to_string());
                // タプル撤去が失敗したら**行を revoke しない**（次回 inventory で再試行）。ここで
                // 握り潰して revoke すると、live なままのタプルが以後の inventory から漏れ、
                // fail-closed 撤去が破れる（P1）。撤去成功まで suspend だけは先に効かせる。
                if let Err(e) = self.authz.delete_tuple(&wf_subject, relation, &obj).await {
                    self.suspend(tenant_id, d.workflow_id, reason, Some(&d.delegator))
                        .await?;
                    tracing::warn!(error = %e, workflow = %d.workflow_id, "委譲タプル撤去に失敗（次回再試行）");
                    if !revoked_workflows.contains(&d.workflow_id) {
                        revoked_workflows.push(d.workflow_id);
                    }
                    continue;
                }
                // delegation 行の revoke・registration の suspend・監査を 1 つの Tx で確定する。分けると、監査を書けなかった
                // ときに revoke だけが残り、次の棚卸しの対象から外れて登録が有効なままになる。失敗したら行が
                // 残るので、次の棚卸しがやり直す（タプルの撤去は、無くても成功する）。
                let mut tx = self.db.begin().await.map_err(map_db)?;
                lock_registration(&mut tx, tenant_id, d.workflow_id).await?;
                sqlx::query(
                    "UPDATE workflow_delegation SET revoked_at = now() \
                     WHERE tenant_id = $1 AND workflow_id = $2 AND delegator = $3 \
                       AND scope = $4 AND object_ref = $5",
                )
                .bind(tenant_id)
                .bind(d.workflow_id)
                .bind(&d.delegator)
                .bind(&d.scope)
                .bind(&d.object_ref)
                .execute(&mut *tx)
                .await
                .map_err(map_db)?;
                suspend_on(
                    &mut tx,
                    tenant_id,
                    d.workflow_id,
                    reason,
                    Some(&d.delegator),
                )
                .await?;
                tx.commit().await.map_err(map_db)?;
                if !revoked_workflows.contains(&d.workflow_id) {
                    revoked_workflows.push(d.workflow_id);
                }
                self.notify_table_rebac_changed(tenant_id, d.workflow_id, &d.object_ref)
                    .await;
            }
        }
        Ok(revoked_workflows)
    }

    /// 撤去したタプルが `data_table` なら data に知らせる（best-effort・失敗は data 側がログに残す）。
    ///
    /// 知らせないと、ワークフロー主体の SSE 購読が最大 TTL まで旧権限で配信を受け続け、材料化の
    /// 前提（テーブル viewer の範囲）も次の読取まで検査し直されない（PIT-70）。
    pub(crate) async fn notify_table_rebac_changed(
        &self,
        tenant_id: &str,
        workflow_id: Uuid,
        object_ref: &str,
    ) {
        let Some(data) = &self.data else {
            return;
        };
        let Some(table_id) = object_ref
            .split_once(':')
            .filter(|(ty, _)| *ty == "data_table")
            .and_then(|(_, rest)| Namespace::for_tenant(tenant_id).strip_object_id(rest))
            .and_then(|local| Uuid::parse_str(local).ok())
        else {
            return;
        };
        // 主体は撤去されたワークフロー（org は registration のもの・無ければ空で tenant だけ効く）。
        let org: Option<(String,)> = sqlx::query_as(
            "SELECT org FROM workflow_registration WHERE tenant_id = $1 AND workflow_id = $2",
        )
        .bind(tenant_id)
        .bind(workflow_id)
        .fetch_optional(&self.db)
        .await
        .unwrap_or_else(|e| {
            tracing::warn!(error = %e, %workflow_id, "棚卸しの通知で registration の org を読めない");
            None
        });
        let Ok(tenant) = authz::TenantId::parse(tenant_id) else {
            tracing::warn!(%workflow_id, "棚卸しの通知で tenant_id が文字ポリシーに反する（通知しない）");
            return;
        };
        let ctx = AuthContext::for_workflow(
            tenant,
            org.map(|(o,)| o).unwrap_or_default(),
            &workflow_id.to_string(),
        );
        data.after_table_rebac_changed(&ctx, table_id).await;
    }

    /// registration を `suspended_reconsent` にする（失権検知時）。
    ///
    /// 監査は、止めたときだけ同じ Tx で残す（もう止まっていれば何も変えず、残さない）。
    async fn suspend(
        &self,
        tenant_id: &str,
        workflow_id: Uuid,
        reason: SuspendReason,
        delegator: Option<&str>,
    ) -> Result<(), DelegationError> {
        let mut tx = self.db.begin().await.map_err(map_db)?;
        suspend_on(&mut tx, tenant_id, workflow_id, reason, delegator).await?;
        tx.commit().await.map_err(map_db)
    }

    async fn active_delegations(
        &self,
        tenant_id: &str,
        workflow_id: Uuid,
    ) -> Result<Vec<DelegationRow>, DelegationError> {
        sqlx::query_as::<_, DelegationRow>(
            "SELECT workflow_id, delegator, scope, object_ref, relation FROM workflow_delegation \
             WHERE tenant_id = $1 AND workflow_id = $2 AND revoked_at IS NULL",
        )
        .bind(tenant_id)
        .bind(workflow_id)
        .fetch_all(&self.db)
        .await
        .map_err(map_db)
    }

    async fn all_active_delegations(
        &self,
        tenant_id: &str,
    ) -> Result<Vec<DelegationRow>, DelegationError> {
        sqlx::query_as::<_, DelegationRow>(
            "SELECT workflow_id, delegator, scope, object_ref, relation FROM workflow_delegation \
             WHERE tenant_id = $1 AND revoked_at IS NULL",
        )
        .bind(tenant_id)
        .fetch_all(&self.db)
        .await
        .map_err(map_db)
    }
}

/// 登録の行を先に押さえる（まだ無ければ何もしない）。
///
/// 登録と委譲の両方を変える Tx は、どれも**登録 → 委譲**の順にロックする（「権限も取り消す」・ワークフローの削除の
/// 後始末と同じ順）。逆にすると、棚卸しと手動の取り消しが重なったときにデッドロックする。
async fn lock_registration(
    conn: &mut PgConnection,
    tenant_id: &str,
    workflow_id: Uuid,
) -> Result<(), DelegationError> {
    // org-sql: allow((tenant_id, workflow_id) が主キーの 1 行を押さえるだけで、値は読まない)
    sqlx::query(
        "SELECT 1 FROM workflow_registration \
         WHERE tenant_id = $1 AND workflow_id = $2 FOR UPDATE",
    )
    .bind(tenant_id)
    .bind(workflow_id)
    .execute(conn)
    .await
    .map_err(map_db)?;
    Ok(())
}

/// [`DelegationStore::suspend`] の本体（呼び出し側の Tx で止めて、監査も残す）。
async fn suspend_on(
    conn: &mut PgConnection,
    tenant_id: &str,
    workflow_id: Uuid,
    reason: SuspendReason,
    delegator: Option<&str>,
) -> Result<(), DelegationError> {
    // org-sql: allow(主体のいない自動停止。(tenant_id, workflow_id) が主キーで、行の org を監査に使う)
    let stopped: Option<(String, Option<i64>)> = sqlx::query_as(
        "UPDATE workflow_registration SET status = 'suspended_reconsent', updated_at = now() \
         WHERE tenant_id = $1 AND workflow_id = $2 AND status <> 'suspended_reconsent' \
         RETURNING org, enabled_version",
    )
    .bind(tenant_id)
    .bind(workflow_id)
    .fetch_optional(&mut *conn)
    .await
    .map_err(map_db)?;
    let Some((org, version)) = stopped else {
        return Ok(());
    };
    let map_audit = |e: storage::StorageError| DelegationError::Internal(format!("audit: {e}"));
    let ctx = actor_ctx(tenant_id, &org, SUSPEND_ACTOR).map_err(map_audit)?;
    record_on(
        conn,
        &ctx,
        AuditEntry {
            action: AuditAction::WorkflowSuspend,
            object_type: "workflow",
            object_id: &workflow_id.to_string(),
            decision: Decision::Allow,
            trace_id: None,
            metadata: serde_json::json!({
                "reason": reason.as_str(),
                "delegator": delegator,
                "version": version,
            }),
        },
        Chain::Yes,
    )
    .await
    .map_err(map_audit)
}

/// 取り消した委譲 1 件（「権限も取り消す」の結果・監査に残す）。
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct RevokedDelegation {
    /// 委譲元（オンにした人の subject local id）。
    pub delegator: String,
    pub scope: String,
    /// FGA オブジェクト参照（例: `data_table:<tenant>|<id>`）。
    pub object_ref: String,
    pub relation: String,
}

impl From<DelegationRow> for RevokedDelegation {
    fn from(d: DelegationRow) -> Self {
        RevokedDelegation {
            delegator: d.delegator,
            scope: d.scope,
            object_ref: d.object_ref,
            relation: d.relation,
        }
    }
}

/// 再同意で残す委譲の組（[`DelegationStore::revoke_except_within`]）。
struct KeptGrant<'a> {
    scope: &'a str,
    object_ref: &'a str,
    relation: &'a str,
}

#[derive(Debug, Clone, sqlx::FromRow)]
struct DelegationRow {
    workflow_id: Uuid,
    delegator: String,
    scope: String,
    object_ref: String,
    relation: String,
}

#[cfg(test)]
mod tests {
    use super::relations_satisfying;
    use authz::Relation;

    /// 書込（editor）は viewer の委譲では満たされない（R3-2）。
    #[test]
    fn editor_is_not_satisfied_by_viewer_delegation() {
        let w = relations_satisfying(Relation::Editor);
        assert!(w.contains(&"editor") && w.contains(&"owner"));
        assert!(!w.contains(&"viewer"));
        let r = relations_satisfying(Relation::Viewer);
        assert!(r.contains(&"viewer") && r.contains(&"editor") && r.contains(&"owner"));
        assert_eq!(relations_satisfying(Relation::Owner), vec!["owner"]);
    }

    /// 階層の外の relation は自身だけで満たされる。
    #[test]
    fn other_relations_are_satisfied_only_by_themselves() {
        assert_eq!(relations_satisfying(Relation::CanUse), vec!["can_use"]);
    }
}
