//! 会話の図（Yui の ```ui）のボタンの実行 API（Task 6.5・#604）。
//!
//! クライアントは `action_id + params` のみ送れる。ボタンは**保存済みの回答の本文**から
//! サーバが読み直し、束縛は回答の確定時に解決したものを引く。`gui::ActionDispatcher` が
//! 本人認可・監査を行う（アンビエント権限なし）。

use axum::{
    extract::{Path, State},
    Json,
};
use gui::{ActionError, ActionSource};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::{
    error::ApiError,
    extract::{AuthContextExt, TraceIdExt},
    state::AppState,
};

/// アクション実行リクエスト（これ以外は送れない＝束縛はサーバが引く）。
#[derive(Debug, Deserialize, ToSchema)]
pub struct UiActionRequest {
    pub action_id: String,
    /// アクションのパラメータ（フォーム値・ワークフロー入力）。
    #[serde(default)]
    #[schema(value_type = Object)]
    pub params: serde_json::Value,
    /// 送信ごとの冪等キー（本文の図のワークフローのボタンでは必須・英数字と `-` `_` の 8〜64 文字）。
    /// 同じキーの再送は前の起動の結果を返し、run を増やさない（#604）。
    #[serde(default)]
    pub idempotency_key: Option<String>,
}

/// 本文の図（```ui）のボタンの id か（`{16 桁の 16 進}:{ボタンの id}`・#604）。
fn is_yui_action(action_id: &str) -> bool {
    action_id.split_once(':').is_some_and(|(hash, id)| {
        hash.len() == 16
            && hash
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
            && !id.is_empty()
    })
}

/// アクション実行レスポンス。
#[derive(Debug, Serialize, ToSchema)]
pub struct UiActionResponse {
    /// 束縛種別ごとの結果（`kind` で判別する。値は `gui::ActionDispatcher` が組む JSON で、形は
    /// [`UiActionResult`] が正）。
    #[schema(value_type = UiActionResult)]
    pub result: serde_json::Value,
}

/// アクションの結果（束縛種別ごと・`kind` で判別）。
///
/// 実行時の値は `gui::ActionDispatcher` が `serde_json::json!` で組む（gui は api に依存しない）。
/// この型は OpenAPI → TS の**単一定義**で、画面が手書きのキャストをせずに `kind` で絞り込めるようにする。
/// 形の一致は下のテストが dispatcher と同じ JSON と突き合わせて固定する。
#[derive(Debug, Serialize, ToSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum UiActionResult {
    /// ハンドラの実行結果（ハンドラごとに形が違う）。
    Handler {
        #[schema(value_type = Object)]
        result: serde_json::Value,
    },
    /// 起動したワークフローの run。
    Workflow { run_id: Uuid },
    /// 保存ビューの 1 ページ（ミニアプリの画面の表・```data_grid・Task 15.7）。
    DataView { result: data::DataViewRun },
}

/// 図のボタンの誤り。値の検証（部品の定義・ワークフローの `input_schema`）の誤りは、画面が
/// 部品の横に出せるよう文言を `errors` に載せて返す（`BadRequest` は本文が `{status,title}` に潰れる）。
/// 文言は利用者が入れた値の検証結果で、内部の情報は含まない。
pub(crate) fn map_yui_action_err(e: ActionError) -> ApiError {
    let invalid = |m: &str| {
        ApiError::UnprocessableJson(serde_json::json!({
            "status": 400,
            "title": "Bad Request",
            "errors": [{ "code": "ui_action.invalid", "message": m }],
        }))
    };
    match e {
        ActionError::Invalid(m) => invalid(&m),
        other => map_action_err(other),
    }
}

pub(crate) fn map_action_err(e: ActionError) -> ApiError {
    match e {
        ActionError::NotFound => ApiError::NotFound,
        // 二重送信（同じカードの同じ操作を二度実行しようとした）。クライアントは 409 を
        // 「既に送信済み」として扱い、カードを送信済み表示へ倒す（#410）。
        ActionError::AlreadyInvoked => ApiError::Conflict,
        ActionError::Forbidden => ApiError::Forbidden,
        ActionError::Invalid(m) => ApiError::BadRequest(m),
        ActionError::Unavailable(m) => ApiError::ServiceUnavailable(m),
        // 表の索引の準備中は失敗ではない待ち。data の API と同じ構造化した 409（画面が進捗を出して読み直す）。
        ActionError::IndexPreparing { field, progress } => {
            ApiError::ConflictJson(serde_json::json!({
                "status": 409,
                "title": "Conflict",
                "code": "index_preparing",
                "field": field,
                "progress": progress,
            }))
        }
        // ミニアプリの、使う人に出していない版のボタン・表（開いた後に公開した版が変わった・D-16）。
        ActionError::AppVersionChanged { published } => {
            super::gui_errors::app_version_conflict(published)
        }
        ActionError::Internal(m) => ApiError::Internal(m),
    }
}

/// 回答の本文の図のボタンを実行する。
#[utoipa::path(
    post,
    path = "/threads/{thread_id}/messages/{message_id}/ui-actions",
    params(
        ("thread_id" = Uuid, Path, description = "スレッド ID"),
        ("message_id" = Uuid, Path, description = "メッセージ ID"),
    ),
    request_body = UiActionRequest,
    responses(
        (status = 200, description = "実行した", body = UiActionResponse),
        (status = 400, description = "不正なリクエスト"),
        (status = 401, description = "未認証"),
        (status = 403, description = "権限がない"),
        (status = 404, description = "対象が見つからない（未宣言アクション含む）"),
        (status = 409, description = "この操作は送信済み（単発アクションの二重送信）・同じ冪等キーの起動が途中"),
        (status = 503, description = "チャットまたは束縛先が無効"),
    ),
    security(("session" = [])),
)]
pub async fn invoke_chat_ui_action(
    State(state): State<AppState>,
    AuthContextExt(ctx): AuthContextExt,
    trace: TraceIdExt,
    Path((thread_id, message_id)): Path<(Uuid, Uuid)>,
    Json(req): Json<UiActionRequest>,
) -> Result<Json<UiActionResponse>, ApiError> {
    let chat = state
        .chat
        .as_ref()
        .ok_or_else(|| ApiError::ServiceUnavailable("チャットが無効です".into()))?;

    // 図のボタンの id でなければ宣言されていない操作（Deny 監査を残して存在秘匿の 404）。
    if !is_yui_action(&req.action_id) {
        let source = ActionSource::ChatMessage {
            thread_id,
            message_id,
        };
        state
            .ui_actions
            .deny(
                &ctx,
                &source,
                &req.action_id,
                "undeclared_action",
                trace.as_deref(),
            )
            .await;
        return Err(ApiError::NotFound);
    }
    // 編集者・本文からの読み直しと値の検証・回数・記録は chat 側の 1 か所で。
    let values = match req.params {
        serde_json::Value::Object(map) => map,
        serde_json::Value::Null => serde_json::Map::new(),
        _ => {
            return Err(ApiError::BadRequest(
                "params は項目と値の組（object）で送ってください".into(),
            ))
        }
    };
    let result = chat
        .invoke_yui_action(
            &ctx,
            &state.ui_actions,
            thread_id,
            message_id,
            chat::YuiActionRequest {
                action_id: req.action_id,
                values,
                idempotency_key: req.idempotency_key,
            },
            trace.as_deref(),
        )
        .await
        .map_err(map_yui_action_err)?;
    Ok(Json(UiActionResponse { result }))
}

/// 図のボタンに実行先のワークフローを結び付ける頼み（shiki-test#110）。
#[derive(Debug, Deserialize, ToSchema)]
pub struct UiBindingRequest {
    /// ボタンの id（`{ブロックの識別子}:{ボタンの id}`）。
    pub action_id: String,
    /// 実行先にするワークフローの id（自分が読めるもの）。
    pub workflow_id: Uuid,
}

/// 回答の確定時に実行先を解決できなかった図のワークフローのボタンに、選んだワークフローを結び付ける。
///
/// 会話の編集者だけが使える。ワークフローは選んだ人の権限で読み、最新の版に固定する。すでに実行先のあるボタンは
/// 変えない（400）。押したときの起動は、従来どおり押した人の権限で確かめる。
#[utoipa::path(
    post,
    path = "/threads/{thread_id}/messages/{message_id}/ui-bindings",
    params(
        ("thread_id" = Uuid, Path, description = "スレッド ID"),
        ("message_id" = Uuid, Path, description = "メッセージ ID"),
    ),
    request_body = UiBindingRequest,
    responses(
        (status = 204, description = "結び付けた"),
        (status = 400, description = "会話に送るボタン・すでに実行先のあるボタン"),
        (status = 401, description = "未認証"),
        (status = 403, description = "会話の編集者ではない"),
        (status = 404, description = "ボタンかワークフローが見つからない（読めないワークフローを含む）"),
        (status = 503, description = "チャットが無効"),
    ),
    security(("session" = [])),
)]
pub async fn bind_chat_ui_workflow(
    State(state): State<AppState>,
    AuthContextExt(ctx): AuthContextExt,
    trace: TraceIdExt,
    Path((thread_id, message_id)): Path<(Uuid, Uuid)>,
    Json(req): Json<UiBindingRequest>,
) -> Result<axum::http::StatusCode, ApiError> {
    let chat = state
        .chat
        .as_ref()
        .ok_or_else(|| ApiError::ServiceUnavailable("チャットが無効です".into()))?;
    if !is_yui_action(&req.action_id) {
        return Err(ApiError::NotFound);
    }
    let resolver = gui::WorkflowResolver::new(std::sync::Arc::clone(&state.artifacts));
    chat.bind_yui_workflow(
        &ctx,
        &resolver,
        thread_id,
        message_id,
        &req.action_id,
        req.workflow_id,
        trace.as_deref(),
    )
    .await
    .map_err(ApiError::from)?;
    Ok(axum::http::StatusCode::NO_CONTENT)
}

/// 本人が会話の図のボタンで起動した 1 件（ワークフローが画面に返した結果を必ず付ける・GAP-09）。
///
/// スレッドの取得は、結果を未確定の run とメッセージごとの最新の終わった 1 件にだけ付ける。古い行を開いたときは
/// これで読む。会話の閲覧者で、その run を押した本人のときだけ返す（他人が押した run は存在を区別せず 404）。
#[utoipa::path(
    get,
    path = "/threads/{thread_id}/ui-runs/{run_id}",
    params(
        ("thread_id" = Uuid, Path, description = "スレッド ID"),
        ("run_id" = Uuid, Path, description = "起動した run の ID"),
    ),
    responses(
        (status = 200, description = "起動の記録と結果", body = chat::UiActionRun),
        (status = 401, description = "未認証"),
        (status = 403, description = "会話を読めない"),
        (status = 404, description = "存在しない・本人が押した run ではない"),
        (status = 503, description = "チャットが無効"),
    ),
    security(("session" = [])),
)]
pub async fn get_chat_ui_run(
    State(state): State<AppState>,
    AuthContextExt(ctx): AuthContextExt,
    trace: TraceIdExt,
    Path((thread_id, run_id)): Path<(Uuid, Uuid)>,
) -> Result<Json<chat::UiActionRun>, ApiError> {
    let chat = state
        .chat
        .as_ref()
        .ok_or_else(|| ApiError::ServiceUnavailable("チャットが無効です".into()))?;
    let run = chat
        .my_ui_run(&ctx, thread_id, run_id, trace.as_deref())
        .await
        .map_err(ApiError::from)?;
    Ok(Json(run))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn yui_validation_errors_carry_the_message() {
        let ApiError::UnprocessableJson(body) =
            map_yui_action_err(ActionError::Invalid("金額: 入力してください".into()))
        else {
            unreachable!("検証の誤りは本文つきの 400")
        };
        assert_eq!(body["errors"][0]["message"], "金額: 入力してください");
        assert!(matches!(
            map_yui_action_err(ActionError::AlreadyInvoked),
            ApiError::Conflict
        ));
        // 表の索引の準備中は data の API と同じ構造化した 409（失敗ではない待ち）。
        let ApiError::ConflictJson(body) = map_yui_action_err(ActionError::IndexPreparing {
            field: "dept".into(),
            progress: Some(0.25),
        }) else {
            unreachable!("索引の準備中は構造化した 409")
        };
        assert_eq!(body["code"], "index_preparing");
        assert_eq!(body["field"], "dept");
        // 開いた後に公開した版が変わったミニアプリのボタンは、二重送信（素の 409）と見分けられる構造化した 409
        // （画面は開き直しを促す・D-16）。まだ公開していなければ not_published。
        let ApiError::ConflictJson(body) =
            map_yui_action_err(ActionError::AppVersionChanged { published: Some(3) })
        else {
            unreachable!("公開した版の変化は構造化した 409")
        };
        assert_eq!(body["code"], "app_version_changed");
        assert_eq!(body["published_version"], 3);
        let ApiError::ConflictJson(body) =
            map_yui_action_err(ActionError::AppVersionChanged { published: None })
        else {
            unreachable!("未公開も構造化した 409")
        };
        assert_eq!(body["code"], "not_published");
        // 解決（開く）の誤りも同じ形にする。汎用の版の口は、見つからないのと同じ 404。
        let ApiError::ConflictJson(body) = super::super::gui_errors::map_gui_err(
            gui::GuiError::Artifact(artifact::ArtifactError::NotPublished { published: Some(2) }),
        ) else {
            unreachable!("ミニアプリの口は構造化した 409")
        };
        assert_eq!(body["code"], "app_version_changed");
        assert!(matches!(
            ApiError::from(artifact::ArtifactError::NotPublished { published: Some(2) }),
            ApiError::NotFound
        ));
    }

    /// OpenAPI の [`UiActionResult`] が `gui::ActionDispatcher` の組む JSON と同じ形であること
    /// （画面は生成型の `kind` で絞り込むので、形がずれると型検査を素通りして壊れる）。
    #[test]
    fn ui_action_result_schema_matches_dispatcher_json() {
        let run_id = Uuid::from_u128(7);
        assert_eq!(
            serde_json::to_value(UiActionResult::Workflow { run_id }).unwrap(),
            serde_json::json!({ "kind": "workflow", "run_id": run_id })
        );
        let out = serde_json::json!({ "ok": true });
        assert_eq!(
            serde_json::to_value(UiActionResult::Handler {
                result: out.clone()
            })
            .unwrap(),
            serde_json::json!({ "kind": "handler", "result": out })
        );
        let run = data::DataViewRun {
            view_id: Uuid::from_u128(1),
            version: 3,
            table_id: Uuid::from_u128(2),
            display: data::ViewSpec::default(),
            result: data::QueryResult {
                items: Some(vec![]),
                groups: None,
                next_cursor: Some("c".into()),
                count: None,
                sort_precision: data::SortPrecision::Exact,
                sort_degraded: false,
                shares_truncated: false,
                suppressed: false,
                snapshot_seq: None,
            },
        };
        let dispatcher = serde_json::json!({ "kind": "data_view", "result": serde_json::to_value(&run).unwrap() });
        assert_eq!(
            serde_json::to_value(UiActionResult::DataView { result: run }).unwrap(),
            dispatcher
        );
    }

    #[test]
    fn yui_action_ids_are_recognised() {
        assert!(is_yui_action("0123456789abcdef:a1"));
        assert!(is_yui_action("0123456789abcdef:approve"));
        assert!(!is_yui_action("submit"));
        assert!(!is_yui_action("0123456789ABCDEF:a1"));
        assert!(!is_yui_action("0123456789abcdef:"));
        assert!(!is_yui_action("0123456789abcde:a1"));
    }
}
