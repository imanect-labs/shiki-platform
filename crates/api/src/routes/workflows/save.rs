//! IR の保存（V1〜V7 検証）・取得・検証のみ（Task 10.1a）。
//!
//! 検証エラーは全件を 400 で返す（dnd 表示用）。バージョニング・権限・監査は artifact 層が担う。

use axum::{
    extract::{Path, State},
    http::StatusCode,
    Json,
};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;
use workflow_engine::{Catalog, ValidationError, WorkflowStoreError};

use crate::{
    error::ApiError,
    extract::{AuthContextExt, TraceIdExt},
    state::AppState,
};

#[derive(Debug, Deserialize, ToSchema)]
pub struct SaveWorkflowRequest {
    /// ワークフロー IR（JSON DAG）。
    #[schema(value_type = Object)]
    pub ir: serde_json::Value,
    /// 更新時の楽観ロック（省略時は無条件追記）。
    #[serde(default)]
    pub expected_version: Option<i64>,
}

/// 保存レスポンス。
#[derive(Debug, Serialize, ToSchema)]
pub struct SaveWorkflowResponse {
    pub id: Uuid,
    pub version: i64,
    pub name: String,
    /// 保存した宣言スコープ（ノードが要するスコープを保存の入口で補完したもの・検証 C-P1-2）。
    pub declared_scopes: Vec<String>,
    /// 保存は止めない警告（条件の意味論の切替で分岐の結果が変わり得る条件など・Task 15.7）。
    pub warnings: Vec<ValidationError>,
}

/// 保存した IR の警告（`ir.condition_semantics_changed`・`ir.template_escaped_var` など）。
/// 条件の意味論の切替に当たるものは、運用が気付けるようログにも残す。
fn save_warnings(
    ir: &workflow_engine::WorkflowIr,
    catalog: &Catalog,
    id: Uuid,
) -> Vec<ValidationError> {
    let warnings = workflow_engine::save_warnings(ir, catalog);
    let semantics = warnings
        .iter()
        .filter(|w| w.code == workflow_engine::SEMANTICS_CHANGED)
        .count();
    if semantics > 0 {
        tracing::warn!(
            workflow = %id,
            count = semantics,
            "条件の意味論の切替（2026-10）で振る舞いが変わり得る条件を含むワークフローを保存しました"
        );
    }
    warnings
}

/// バージョン取得レスポンス（IR 本文付き）。
#[derive(Debug, Serialize, ToSchema)]
pub struct WorkflowVersionResponse {
    pub id: Uuid,
    pub version: i64,
    #[schema(value_type = Object)]
    pub ir: serde_json::Value,
}

/// 検証エラーレスポンス（全件・dnd がノード/エッジに表示）。
#[derive(Debug, Serialize, ToSchema)]
pub struct ValidationErrorResponse {
    pub errors: Vec<ValidationError>,
}

/// API 層でカタログを組む（Stage A: 登録済み secret の名前→許可ホスト・使えるモデル）。
///
/// 実装は [`crate::workflow_catalog::build_catalog_from`]（emit_workflow と共有・乖離禁止）。
/// モデルは gateway があれば呼び出し主体から見た組織の許可リスト（BUG-11）、無ければデプロイ設定。
///
/// IR の承認・状態を進める・状態のきっかけが束縛するテーブル（保存者の見え方・V4・GAP-08・BUG-105）と、
/// workflow.start の相手（BUG-107）と、名指しするテーブル・フォルダーの実在（GAP-35）も引いて足す。
pub(crate) async fn build_catalog_for(
    state: &AppState,
    ctx: &authz::AuthContext,
    ir: &serde_json::Value,
) -> Result<Catalog, ApiError> {
    let mut catalog = build_catalog_base(state, ctx).await?;
    catalog.tables = crate::workflow_catalog::fsm_tables(&state.data, ctx, ir)
        .await
        .map_err(ApiError::Internal)?;
    // 別のワークフローを実行の相手が保存者に見えるか（無いと見えないは同じ誤り・BUG-107）。
    catalog.workflows = crate::workflow_catalog::workflow_start_targets(&state.artifacts, ctx, ir)
        .await
        .map_err(ApiError::Internal)?;
    // 名指しするテーブル・フォルダーが保存者に見えるか（無いと見えないは同じ誤り・GAP-35）。
    crate::workflow_catalog::visible_refs(Some(&state.data), Some(&state.storage), ctx, ir)
        .await
        .map_err(ApiError::Internal)?
        .fill(&mut catalog);
    Ok(catalog)
}

/// モデルの照合の材料（gateway があればそれ、無ければデプロイ設定のモデル）。保存と有効化（D-196）が共有する。
pub(crate) fn workflow_models(state: &AppState) -> crate::workflow_catalog::WorkflowModels {
    crate::workflow_catalog::WorkflowModels::new(
        state.llm.as_deref().cloned(),
        state
            .config
            .llm
            .models
            .iter()
            .map(|m| (m.id.clone(), m.modality))
            .collect(),
    )
}

async fn build_catalog_base(
    state: &AppState,
    ctx: &authz::AuthContext,
) -> Result<Catalog, ApiError> {
    let models = workflow_models(state);
    let mut catalog = crate::workflow_catalog::build_catalog_from(
        state.secrets.as_deref(),
        Some(&state.skill_installs),
        &models,
        ctx,
    )
    .await
    .map_err(ApiError::Internal)?;
    // AI エージェントの web.fetch の宛先は管理者の天井の部分集合だけ（BUG-6・D-29）。
    catalog.web_ceiling = Some(state.config.workflow.agent_web_ceiling());
    Ok(catalog)
}

/// 検証のみのリクエスト（保存しない・dnd のライブ検証用）。
#[derive(Debug, Deserialize, ToSchema)]
pub struct ValidateWorkflowRequest {
    /// ワークフロー IR（JSON DAG）。
    #[schema(value_type = Object)]
    pub ir: serde_json::Value,
}

/// 検証のみのレスポンス（errors 空 = 保存可能）。
#[derive(Debug, Serialize, ToSchema)]
pub struct ValidateWorkflowResponse {
    pub errors: Vec<ValidationError>,
    /// 保存したときの宣言スコープ（ノードが要するスコープを補完した後・検証 C-P1-2）。IR が読めないか、入口の上限（ブロック・線の数・大きさ・id の長さ）を超えれば空。
    pub declared_scopes: Vec<String>,
    /// 保存は止めない警告（`ir.condition_semantics_changed` など・Task 15.7）。
    pub warnings: Vec<ValidationError>,
    /// ノードの出口（ノード id → 出口の名前・表示の順）。保存時検証 V2 と同じ関数
    /// （`workflow_engine::node_ports`）で導く。エディタはこれでハンドルを描く（出口の導出を web に書き写さない・
    /// H15）。IR が読めないか、入口の上限を超えれば空、params が契約に合わず出口を導けないノードは載せない。
    pub node_ports: std::collections::BTreeMap<String, Vec<String>>,
}

/// IR を保存せず検証する（dnd エディタのライブ検証・Task 10.12）。
///
/// 保存 API と**同一のカタログ・同一の V1〜V7 パイプライン**を通す（結果の乖離をなくす）。
/// 検証エラーは失敗ではなく 200 の本文で返す（エディタが逐次表示するため）。
#[utoipa::path(
    post,
    path = "/workflows/validate",
    request_body = ValidateWorkflowRequest,
    responses(
        (status = 200, description = "検証結果（errors 空 = 保存可能）", body = ValidateWorkflowResponse),
        (status = 401, description = "未認証"),
    ),
    tag = "workflows"
)]
pub async fn validate_workflow(
    State(state): State<AppState>,
    AuthContextExt(ctx): AuthContextExt,
    Json(req): Json<ValidateWorkflowRequest>,
) -> Result<Json<ValidateWorkflowResponse>, ApiError> {
    // 保存と同じく、ノードが要するスコープを補完してから検証する（検証 C-P1-2・結果を保存と揃える）。
    let (ir, _) = workflow_engine::complete_declared_scopes(&req.ir);
    // 入口の上限を超えていれば、その誤りだけを返す（警告・出口は組み立てない）。
    let limits = workflow_engine::entry_limit_errors(&ir);
    if !limits.is_empty() {
        return Ok(Json(ValidateWorkflowResponse {
            errors: limits,
            declared_scopes: Vec::new(),
            warnings: Vec::new(),
            node_ports: std::collections::BTreeMap::new(),
        }));
    }
    let catalog = build_catalog_for(&state, &ctx, &req.ir).await?;
    let (errors, warnings, node_ports) = match workflow_engine::validate(&ir, &catalog) {
        Ok(ir) => (
            Vec::new(),
            workflow_engine::save_warnings(&ir, &catalog),
            workflow_engine::node_ports(&ir),
        ),
        // スキーマ（V1）を通る IR なら、他の誤りがあっても警告と出口は出す（エディタが同時に表示する）。
        Err(errors) => {
            let (warnings, ports) = workflow_engine::WorkflowIr::from_json(&ir)
                .map(|ir| {
                    (
                        workflow_engine::save_warnings(&ir, &catalog),
                        workflow_engine::node_ports(&ir),
                    )
                })
                .unwrap_or_default();
            (errors, warnings, ports)
        }
    };
    let declared_scopes = ir
        .get("declared_scopes")
        .and_then(serde_json::Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    Ok(Json(ValidateWorkflowResponse {
        errors,
        declared_scopes,
        warnings,
        node_ports,
    }))
}

/// 検証エラーを 400 として返す（全件を JSON body へ）。
pub(crate) fn map_store_err(err: WorkflowStoreError) -> ApiError {
    match err {
        WorkflowStoreError::Validation(errors) => {
            // 全件を構造化 JSON body で 400 に載せる（dnd クライアントが per-node/per-edge を描画できる）。
            let payload = serde_json::to_value(ValidationErrorResponse { errors })
                .unwrap_or_else(|_| serde_json::json!({ "errors": [] }));
            ApiError::UnprocessableJson(payload)
        }
        WorkflowStoreError::Artifact(e) => ApiError::from(e),
    }
}

/// ワークフローを保存する（新規・検証 → version 1）。
#[utoipa::path(
    post,
    path = "/workflows",
    request_body = SaveWorkflowRequest,
    responses(
        (status = 201, description = "保存した", body = SaveWorkflowResponse),
        (status = 400, description = "IR 検証エラー（全件）", body = ValidationErrorResponse),
        (status = 401, description = "未認証"),
        (status = 409, description = "同じ名前のワークフローがすでにある（code=name_taken・見えないものを含む）", body = crate::error_body::ArtifactConflictBody),
    ),
    security(("session" = [])),
)]
pub async fn create_workflow(
    State(state): State<AppState>,
    AuthContextExt(ctx): AuthContextExt,
    trace: TraceIdExt,
    Json(req): Json<SaveWorkflowRequest>,
) -> Result<(StatusCode, Json<SaveWorkflowResponse>), ApiError> {
    let catalog = build_catalog_for(&state, &ctx, &req.ir).await?;
    let (id, ir) = state
        .workflows
        .create(&ctx, &req.ir, &catalog, trace.as_deref())
        .await
        .map_err(map_store_err)?;
    let warnings = save_warnings(&ir, &catalog, id);
    Ok((
        StatusCode::CREATED,
        Json(SaveWorkflowResponse {
            id,
            version: 1,
            declared_scopes: ir.declared_scopes.clone(),
            name: ir.name,
            warnings,
        }),
    ))
}

/// ワークフローに新バージョンを追記する（検証 → 不変追記）。
#[utoipa::path(
    put,
    path = "/workflows/{id}",
    params(("id" = Uuid, Path, description = "ワークフロー ID")),
    request_body = SaveWorkflowRequest,
    responses(
        (status = 200, description = "追記した", body = SaveWorkflowResponse),
        (status = 400, description = "IR 検証エラー（全件）", body = ValidationErrorResponse),
        (status = 401, description = "未認証"),
        (status = 403, description = "権限がない"),
        (status = 404, description = "存在しない"),
        (status = 409, description = "比べた版の後にほかの保存があった（code=version_conflict・current_version）", body = crate::error_body::ArtifactConflictBody),
    ),
    security(("session" = [])),
)]
pub async fn update_workflow(
    State(state): State<AppState>,
    AuthContextExt(ctx): AuthContextExt,
    trace: TraceIdExt,
    Path(id): Path<Uuid>,
    Json(req): Json<SaveWorkflowRequest>,
) -> Result<Json<SaveWorkflowResponse>, ApiError> {
    let mut catalog = build_catalog_for(&state, &ctx, &req.ir).await?;
    // Webhook のトリガが指す受け口はこのワークフローのものだけ（V4・ir.md §6.5）。新規の保存と AI の編集は
    // 照らさない（受け口はまだ無い・有効化の確かめで止める）。
    if let Some(store) = state.webhooks.as_deref() {
        catalog.webhook_ids = Some(
            store
                .ids_of_workflow(ctx.tenant(), ctx.org(), id)
                .await
                .map_err(|e| ApiError::Internal(format!("webhook ids: {e}")))?,
        );
    }
    let (version, ir) = state
        .workflows
        .update(
            &ctx,
            id,
            &req.ir,
            &catalog,
            req.expected_version,
            trace.as_deref(),
        )
        .await
        .map_err(map_store_err)?;
    let warnings = save_warnings(&ir, &catalog, id);
    Ok(Json(SaveWorkflowResponse {
        id,
        version,
        declared_scopes: ir.declared_scopes.clone(),
        name: ir.name,
        warnings,
    }))
}

/// 最新バージョンの IR を取得する。
#[utoipa::path(
    get,
    path = "/workflows/{id}",
    params(("id" = Uuid, Path, description = "ワークフロー ID")),
    responses(
        (status = 200, description = "最新 IR", body = WorkflowVersionResponse),
        (status = 401, description = "未認証"),
        (status = 403, description = "権限がない"),
        (status = 404, description = "存在しない"),
    ),
    security(("session" = [])),
)]
pub async fn get_workflow(
    State(state): State<AppState>,
    AuthContextExt(ctx): AuthContextExt,
    trace: TraceIdExt,
    Path(id): Path<Uuid>,
) -> Result<Json<WorkflowVersionResponse>, ApiError> {
    let (version, _ir) = state
        .workflows
        .get_latest(&ctx, id, trace.as_deref())
        .await
        .map_err(map_store_err)?;
    // 本文は artifact のバージョン本文をそのまま返す（正本 JSON）。
    let body = state
        .artifacts
        .get_version(&ctx, id, version, trace.as_deref())
        .await?;
    Ok(Json(WorkflowVersionResponse {
        id,
        version,
        ir: body.body,
    }))
}

/// 指定バージョンの IR を不変で取得する。
#[utoipa::path(
    get,
    path = "/workflows/{id}/versions/{version}",
    params(
        ("id" = Uuid, Path, description = "ワークフロー ID"),
        ("version" = i64, Path, description = "バージョン番号"),
    ),
    responses(
        (status = 200, description = "指定 IR（不変）", body = WorkflowVersionResponse),
        (status = 401, description = "未認証"),
        (status = 403, description = "権限がない"),
        (status = 404, description = "存在しない"),
    ),
    security(("session" = [])),
)]
pub async fn get_workflow_version(
    State(state): State<AppState>,
    AuthContextExt(ctx): AuthContextExt,
    trace: TraceIdExt,
    Path((id, version)): Path<(Uuid, i64)>,
) -> Result<Json<WorkflowVersionResponse>, ApiError> {
    // workflow 種の artifact のみ返す（このエンドポイントで他種 artifact を漏らさない）。
    let meta = state.artifacts.get(&ctx, id, trace.as_deref()).await?;
    if meta.kind != artifact::ArtifactKind::Workflow {
        return Err(ApiError::NotFound);
    }
    let body = state
        .artifacts
        .get_version(&ctx, id, version, trace.as_deref())
        .await?;
    Ok(Json(WorkflowVersionResponse {
        id,
        version,
        ir: body.body,
    }))
}
