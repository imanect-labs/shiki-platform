//! skill の publish / 同意インストール（#344 Task 10.11・スキルストア）。
//!
//! **Phase 9 レジストリ（[`Registry`]・kind='skill'）を流用する**（新しい配布機構は作らない・
//! miniapp-platform.md §4）。インストールは**ユーザー単位**（human 決定・#344）:
//!
//! - **publish** = skill artifact の owner（human 確定判断）。署名対象は skill body の
//!   正規化 JSON digest（[`crate::value_digest`]・バンドル改竄は digest 不一致で検知）。
//! - **install** = 本人の明示行為（カタログ掲載）。信頼ティアで検証が分岐する:
//!   - `first_party`: 有効な信頼鍵の署名必須（[`crate::sign::verify_digest_signature`]）。
//!     検証成功時に本人へ artifact の viewer タプルを付与する（個別共有なしで読める＝
//!     「first-party 署名により管理者の個別同意なしで利用可能」・10.15）。
//!   - `in_house`: 本人が既に viewer で読める skill のみ（共有＝閲覧可、インストール＝
//!     カタログ掲載、の分離。読めない skill はインストールできない＝fail-closed）。
//!   - `marketplace`/未知: 拒否（審査トラック未実装・fail-closed）。
//!
//! スキルは能力を増やさない: インストールが付与するのは**読取（viewer）とカタログ掲載**のみ。
//! 実行時の実効権限は常に 実行主体 ReBAC ∩ スキル宣言（認可は artifact チョークポイント）。

use std::sync::Arc;
use storage::audit::AuditAction;

use authz::{AuthContext, AuthzClient, Relation, Subject};
use chrono::{DateTime, Utc};
use serde::Serialize;
use serde_json::json;
use sqlx::PgPool;
use storage::audit::{AuditEntry, AuditRecorder, Decision};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::sign::verify_digest_signature;
use crate::store::value_digest;
use crate::trusted_key::TrustedKeyStore;
use crate::{map_db, AppPlatformError, NewRegistryEntry, Registry, RegistryEntry};

/// レジストリ上の skill の artifact_kind（registry_entry.artifact_kind）。
pub(crate) const SKILL_KIND: &str = "skill";

/// インストール済み skill 1 件（カタログ・一覧 API 用）。
#[derive(Debug, Clone, Serialize, ToSchema, sqlx::FromRow)]
pub struct SkillInstallation {
    pub name: String,
    pub registry_version: String,
    pub skill_id: Uuid,
    pub skill_version: i64,
    pub trust_tier: String,
    pub created_at: DateTime<Utc>,
}

/// カタログ用の要約（name + description のみ・本文は載せない）。
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct InstalledSkillSummary {
    pub name: String,
    pub skill_id: Uuid,
    pub skill_version: i64,
    pub description: String,
    pub trust_tier: String,
    /// インストール版 body の `command`（スラッシュコマンド宣言・#387）。
    /// **インストールしたその版**の宣言が正（後から publish された版の宣言は効かない）。
    pub command: Option<serde_json::Value>,
}

/// skill の publish / 同意インストールのチョークポイント。
#[derive(Clone)]
pub struct SkillInstallService {
    pub(crate) db: PgPool,
    pub(crate) registry: Registry,
    pub(crate) keys: TrustedKeyStore,
    pub(crate) artifacts: Arc<artifact::ArtifactStore>,
    pub(crate) authz: Arc<dyn AuthzClient>,
    pub(crate) audit: AuditRecorder,
}

impl SkillInstallService {
    pub fn new(
        db: PgPool,
        registry: Registry,
        keys: TrustedKeyStore,
        artifacts: Arc<artifact::ArtifactStore>,
        authz: Arc<dyn AuthzClient>,
    ) -> Self {
        let audit = AuditRecorder::new(db.clone());
        SkillInstallService {
            db,
            registry,
            keys,
            artifacts,
            authz,
            audit,
        }
    }

    pub fn registry(&self) -> &Registry {
        &self.registry
    }

    /// skill をレジストリへ不変 publish する（artifact owner のみ・human 確定判断）。
    ///
    /// `version_label` はレジストリの公開バージョン（IR の `skill:<name>@<version>` 語彙）。
    /// 未指定は artifact の current_version 文字列。`signature` は body digest への
    /// ed25519 署名（first-party ティアのみ必須・検証はインストール時）。
    pub async fn publish(
        &self,
        ctx: &AuthContext,
        skill_id: Uuid,
        version_label: Option<&str>,
        trust_tier: &str,
        signature: Option<&[u8]>,
        trace_id: Option<&str>,
    ) -> Result<RegistryEntry, AppPlatformError> {
        // owner 検査＋kind 検査（artifact チョークポイント経由・監査つき）。
        let meta = self
            .artifacts
            .get(ctx, skill_id, trace_id)
            .await
            .map_err(map_artifact)?;
        if meta.kind != artifact::ArtifactKind::Skill {
            return Err(AppPlatformError::Invalid("skill ではありません".into()));
        }
        if meta.owner != ctx.principal().id {
            self.audit_deny(ctx, skill_id, AuditAction::SkillPublish, trace_id)
                .await;
            return Err(AppPlatformError::Forbidden);
        }
        if !matches!(trust_tier, "first_party" | "in_house") {
            return Err(AppPlatformError::Invalid(format!(
                "信頼ティア '{trust_tier}' は publish できません"
            )));
        }
        let version = self
            .artifacts
            .get_version(ctx, skill_id, meta.current_version, trace_id)
            .await
            .map_err(map_artifact)?;
        // 保存時検証を通っている body か防御的に確認（壊れた行をレジストリへ流さない）。
        let body = gui::validate_skill_body(&version.body)
            .map_err(|e| AppPlatformError::Invalid(format!("skill body が不正です: {e:?}")))?;
        // `.shiki` script は publish 時にコンパイル検証する（skill.invoke が実行するため、
        // 壊れた script を配布してから全 run で落とさない・レビュー指摘）。
        compile_shiki_scripts(&body)?;
        let digest = value_digest(&version.body);
        let label = version_label.map_or_else(|| meta.current_version.to_string(), str::to_string);
        // first-party は **publish 時にも**署名を要求・検証する（レジストリ一覧/ストアが
        // 検証前のエントリを「公式」表示してしまうスプーフィングを防ぐ・レビュー指摘。
        // install 時の再検証は維持＝二重）。署名対象は name/version に束縛する（別名 replay 不可）。
        if trust_tier == "first_party" {
            let Some(sig) = signature else {
                return Err(AppPlatformError::Invalid(
                    "first-party publish には署名が必要です".into(),
                ));
            };
            let signing = crate::registry_signing_digest(&meta.name, &label, &digest);
            let keys = self.keys.active_key_bytes(ctx).await?;
            let ok = keys
                .iter()
                .any(|k| verify_digest_signature(&signing, sig, k).is_ok());
            if !ok {
                self.audit_deny(ctx, skill_id, AuditAction::SkillPublishSignature, trace_id)
                    .await;
                return Err(AppPlatformError::Forbidden);
            }
        }
        let entry = self
            .registry
            .publish(
                ctx,
                NewRegistryEntry {
                    artifact_kind: SKILL_KIND,
                    name: &meta.name,
                    version: &label,
                    artifact_id: skill_id,
                    artifact_version: meta.current_version,
                    manifest_digest: &digest,
                    trust_tier,
                    signature,
                },
            )
            .await?;
        // 署名検証済みの公式スキルは **org 全員が読める**（#387）。これが無いと
        // 「first-party は個別共有・管理者の個別同意なしで利用可能」（sdk/first-party-skills
        // /README.md）が実際には成立せず、カタログへ自動掲載しても実行時に
        // `AppliedSkill::resolve` が fail-closed で落ちる。
        //
        // **publish が成功した後**に張る（レビュー指摘）。同一 name+version の再 publish は 409 で
        // 落ちるので、先に張ると「レジストリに載っていないのに org 全員が読める」状態が残る。
        // 付与は viewer のみ（editor には広げない＝公式部品を org 全員が書き換えられない）。冪等。
        if trust_tier == "first_party" {
            let obj = ctx.ns().artifact(&skill_id.to_string());
            self.authz
                .write_tuple(
                    &Subject::userset(&ctx.ns().organization(ctx.org()), Relation::Member),
                    Relation::Viewer,
                    &obj,
                )
                .await
                .map_err(|e| AppPlatformError::Internal(format!("org viewer tuple: {e}")))?;
        }
        self.record(
            ctx,
            AuditAction::SkillPublish,
            &skill_id.to_string(),
            trace_id,
            json!({ "name": meta.name, "version": label, "trust_tier": trust_tier }),
        )
        .await;
        Ok(entry)
    }

    /// skill を本人のカタログへインストールする（ユーザー単位・同意＝明示行為）。
    pub async fn install(
        &self,
        ctx: &AuthContext,
        name: &str,
        version: Option<&str>,
        trace_id: Option<&str>,
    ) -> Result<SkillInstallation, AppPlatformError> {
        // ① レジストリ解決（yank 済みは新規インストール不可）。
        let entry = match version {
            Some(v) => self.registry.get(ctx, SKILL_KIND, name, v).await?,
            None => self.registry.latest(ctx, SKILL_KIND, name).await?,
        }
        .ok_or(AppPlatformError::NotFound)?;
        if entry.yanked {
            return Err(AppPlatformError::Conflict(crate::YANKED_VERSION.into()));
        }
        // 掲載と同じく、入れられるのは呼ぶ人の組織のスキルだけ（viewer を付ける前に確かめる・PIT-45）。
        if !self
            .artifacts
            .in_org(ctx, entry.artifact_id)
            .await
            .map_err(map_artifact)?
        {
            return Err(AppPlatformError::NotFound);
        }

        // ② 信頼ティア検証（first-party=署名必須／in-house=viewer 必須／その他=拒否）。
        match entry.trust_tier.as_str() {
            "first_party" => {
                let sig = self
                    .registry
                    .signature_of(ctx, SKILL_KIND, &entry.name, &entry.version)
                    .await?
                    .ok_or_else(|| {
                        AppPlatformError::Invalid(
                            "first-party skill は署名付き publish が必要です".into(),
                        )
                    })?;
                // entry の name/version/body-digest から署名対象を**再計算**して検証する
                // （stored digest をそのまま信用せず、別名でのなりすましを弾く・レビュー指摘）。
                let signing = crate::registry_signing_digest(
                    &entry.name,
                    &entry.version,
                    &entry.manifest_digest,
                );
                let keys = self.keys.active_key_bytes(ctx).await?;
                let ok = keys
                    .iter()
                    .any(|k| verify_digest_signature(&signing, &sig, k).is_ok());
                if !ok {
                    self.audit_deny(
                        ctx,
                        entry.artifact_id,
                        AuditAction::SkillInstallSignature,
                        trace_id,
                    )
                    .await;
                    return Err(AppPlatformError::Forbidden);
                }
                // 署名検証済み: 本人へ viewer を付与（個別共有なしで読める・冪等）。
                let obj = ctx.ns().artifact(&entry.artifact_id.to_string());
                self.authz
                    .write_tuple(&ctx.subject(), Relation::Viewer, &obj)
                    .await
                    .map_err(|e| AppPlatformError::Internal(format!("viewer tuple: {e}")))?;
            }
            "in_house" => {
                // 本人が読める（viewer）ことを artifact チョークポイントで確認（fail-closed）。
                self.artifacts
                    .get(ctx, entry.artifact_id, trace_id)
                    .await
                    .map_err(map_artifact)?;
            }
            other => {
                return Err(AppPlatformError::Invalid(format!(
                    "信頼ティア '{other}' はインストールできません"
                )));
            }
        }

        // ③ installation 行（同名は置換＝バージョン更新・ユーザー単位）。
        // querylint: allow(scope/column-write, scope/conflict-target) 行は本人のカタログで 1 人 1 名前。org を移った人が入れ直したら、確かめ済みの今の org の行にする。
        let row: SkillInstallation = sqlx::query_as(
            "INSERT INTO skill_installation \
             (tenant_id, org, user_id, name, registry_entry_id, registry_version, \
              skill_id, skill_version, trust_tier) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9) \
             ON CONFLICT (tenant_id, user_id, name) DO UPDATE SET \
               org = excluded.org, \
               registry_entry_id = excluded.registry_entry_id, \
               registry_version = excluded.registry_version, \
               skill_id = excluded.skill_id, \
               skill_version = excluded.skill_version, \
               trust_tier = excluded.trust_tier, \
               created_at = now() \
             RETURNING name, registry_version, skill_id, skill_version, trust_tier, created_at",
        )
        .bind(ctx.tenant_id())
        .bind(ctx.org())
        .bind(&ctx.principal().id)
        .bind(&entry.name)
        .bind(entry.id)
        .bind(&entry.version)
        .bind(entry.artifact_id)
        .bind(entry.artifact_version)
        .bind(&entry.trust_tier)
        .fetch_one(&self.db)
        .await
        .map_err(map_db)?;

        self.record(
            ctx,
            AuditAction::SkillInstall,
            &entry.artifact_id.to_string(),
            trace_id,
            json!({ "name": entry.name, "version": entry.version, "trust_tier": entry.trust_tier }),
        )
        .await;
        Ok(row)
    }

    /// インストールを解除する（本人のカタログから外す・artifact 本体には触れない）。
    pub async fn uninstall(
        &self,
        ctx: &AuthContext,
        name: &str,
        trace_id: Option<&str>,
    ) -> Result<(), AppPlatformError> {
        let deleted = sqlx::query(
            "DELETE FROM skill_installation \
             WHERE tenant_id = $1 AND user_id = $2 AND name = $3",
        )
        .bind(ctx.tenant_id())
        .bind(&ctx.principal().id)
        .bind(name)
        .execute(&self.db)
        .await
        .map_err(map_db)?;
        if deleted.rows_affected() == 0 {
            return Err(AppPlatformError::NotFound);
        }
        self.record(
            ctx,
            AuditAction::SkillUninstall,
            name,
            trace_id,
            json!({ "name": name }),
        )
        .await;
        Ok(())
    }

    /// 本人のインストール済み一覧（一覧 API 用）。
    pub async fn list_installed(
        &self,
        ctx: &AuthContext,
    ) -> Result<Vec<SkillInstallation>, AppPlatformError> {
        let rows: Vec<SkillInstallation> = sqlx::query_as(
            "SELECT name, registry_version, skill_id, skill_version, trust_tier, created_at \
             FROM skill_installation \
             WHERE tenant_id = $1 AND user_id = $2 \
             ORDER BY created_at DESC LIMIT 200",
        )
        .bind(ctx.tenant_id())
        .bind(&ctx.principal().id)
        .fetch_all(&self.db)
        .await
        .map_err(map_db)?;
        Ok(rows)
    }

    /// V4 skill 照合用: 保存ユーザーのインストール集合（name → レジストリ version 集合・10.1b）。
    pub async fn installed_versions(
        &self,
        ctx: &AuthContext,
    ) -> Result<
        std::collections::BTreeMap<String, std::collections::BTreeSet<String>>,
        AppPlatformError,
    > {
        // 削除済み skill artifact は除外する（保存できても実行時に必ず fail-closed になる
        // IR を保存時に green-light しない・レビュー指摘）。
        let rows: Vec<(String, String)> = sqlx::query_as(
            "SELECT i.name, i.registry_version FROM skill_installation i \
             JOIN artifact a \
               ON a.tenant_id = i.tenant_id AND a.org = $3 AND a.id = i.skill_id \
              AND a.deleted_at IS NULL \
             WHERE i.tenant_id = $1 AND i.org = $3 AND i.user_id = $2",
        )
        .bind(ctx.tenant_id())
        .bind(&ctx.principal().id)
        .bind(ctx.org())
        .fetch_all(&self.db)
        .await
        .map_err(map_db)?;
        let mut out: std::collections::BTreeMap<String, std::collections::BTreeSet<String>> =
            std::collections::BTreeMap::new();
        for (name, version) in rows {
            out.entry(name).or_default().insert(version);
        }
        Ok(out)
    }

    /// V4 skill 照合用: 保存ユーザーのインストール済み skill のうち、shiki script を持つもの（`name@version`・D-185）。
    ///
    /// skill.invoke は shiki script があれば script-runtime で動き（LLM を呼ばない）、無ければ組織の既定のモデルで
    /// 動く（workflow-engine の `nodes/skill.rs`）。インストールした版の本文の `scripts` に `kind = "shiki"` があるかで
    /// 分ける（実行時はレジストリの同じ版を引く・版は不変）。
    pub async fn installed_script_skills(
        &self,
        ctx: &AuthContext,
    ) -> Result<std::collections::BTreeSet<String>, AppPlatformError> {
        let rows: Vec<(String, String)> = sqlx::query_as(
            "SELECT i.name, i.registry_version FROM skill_installation i \
             JOIN artifact a \
               ON a.tenant_id = i.tenant_id AND a.org = $3 AND a.id = i.skill_id \
              AND a.deleted_at IS NULL \
             JOIN artifact_version v \
               ON v.tenant_id = i.tenant_id AND v.artifact_id = i.skill_id \
              AND v.version = i.skill_version \
             WHERE i.tenant_id = $1 AND i.org = $3 AND i.user_id = $2 \
               AND jsonb_path_exists(v.body, '$.scripts[*] ? (@.kind == \"shiki\")')",
        )
        .bind(ctx.tenant_id())
        .bind(&ctx.principal().id)
        .bind(ctx.org())
        .fetch_all(&self.db)
        .await
        .map_err(map_db)?;
        Ok(rows
            .into_iter()
            .map(|(name, version)| format!("{name}@{version}"))
            .collect())
    }

    pub(crate) async fn record(
        &self,
        ctx: &AuthContext,
        action: AuditAction,
        object_id: &str,
        trace_id: Option<&str>,
        metadata: serde_json::Value,
    ) {
        let entry = AuditEntry {
            action,
            object_type: "artifact",
            object_id,
            decision: Decision::Allow,
            trace_id,
            metadata,
        };
        if let Err(e) = self.audit.record(ctx, entry).await {
            tracing::warn!(error = %e, action = %action, "skill レジストリの監査記録に失敗");
        }
    }

    pub(crate) async fn audit_deny(
        &self,
        ctx: &AuthContext,
        skill_id: Uuid,
        action: AuditAction,
        trace_id: Option<&str>,
    ) {
        let entry = AuditEntry {
            action,
            object_type: "artifact",
            object_id: &skill_id.to_string(),
            decision: Decision::Deny,
            trace_id,
            metadata: json!({}),
        };
        if let Err(e) = self.audit.record(ctx, entry).await {
            tracing::warn!(error = %e, action = %action, "skill レジストリの監査記録に失敗");
        }
    }
}

/// `.shiki` script のコンパイル検証（publish/import 時・skill.invoke の実行前提・#344）。
pub(crate) fn compile_shiki_scripts(body: &gui::SkillBody) -> Result<(), AppPlatformError> {
    let scripts: Vec<_> = body
        .scripts
        .iter()
        .filter(|script| script.kind == gui::ScriptKind::Shiki)
        .collect();
    let sources: Vec<&str> = scripts
        .iter()
        .map(|script| script.source.as_str())
        .collect();
    for (script, result) in scripts.iter().zip(script_runtime::compile_batch(&sources)) {
        result.map_err(|e| {
            crate::map_compile(
                &format!("shiki script '{}' がコンパイルできません", script.path),
                &e,
            )
        })?;
    }
    Ok(())
}

/// artifact 層のエラーを写す（NotFound/Forbidden は秘匿せずそのまま・fail-closed）。
#[allow(clippy::needless_pass_by_value)]
pub(crate) fn map_artifact(e: artifact::ArtifactError) -> AppPlatformError {
    match e {
        artifact::ArtifactError::Forbidden => AppPlatformError::Forbidden,
        artifact::ArtifactError::NotFound => AppPlatformError::NotFound,
        other => AppPlatformError::Internal(format!("artifact: {other}")),
    }
}
