//! pptx を自前スライド（.slide）に取り込む（#2038・docs/design.md §4.8.3「pptx の取り込み」）。
//!
//! 流れ（すべて呼び出した人の権限・StorageService を通す）:
//! 1. pptx を読む（viewer 認可・監査つきの内部読み取り・大きさの上限つき）
//! 2. ingestion-worker `/import/pptx` で絶対配置のスライド HTML と画像に変換する（純変換）
//! 3. 画像を「<名前> の画像」フォルダへ保存し、HTML の目印をドライブ参照に差し替える
//! 4. 正規化・サニタイズ（PIT-40 第1層）して `.slide` を作る
//!
//! 置き場所は既定で pptx と同じフォルダ。そこへ書けない（閲覧だけの共有）ときはドライブの
//! 最上位に置く。途中で失敗したら、作った画像フォルダはゴミ箱へ移す（散らかしたままにしない）。
//! 保存は切り離したタスクで走らせ、応答側が落ちても（切断・タイムアウト）途中で止めない。

use axum::extract::State;
use axum::routing::post;
use axum::Json;
use serde::{Deserialize, Serialize};
use storage::StorageError;
use utoipa::ToSchema;
use uuid::Uuid;

use crate::error::ApiError;
use crate::extract::{AuthContextExt, TraceIdExt};
use crate::routes::files::NodeResponse;
use crate::server::RouteDecl;
use crate::state::AppState;

/// 画像フォルダ名の連番を試す上限（`write_file_unique_internal` と同じ考え方）。
const MAX_FOLDER_ATTEMPTS: u32 = 50;

pub(crate) fn slide_import_route_decls() -> Vec<RouteDecl> {
    // 変換は worker で数十秒かかり得る（画像の多いデッキ）。
    use crate::server::AccessPolicy::SessionLongRunning;
    vec![RouteDecl::new(
        "/slides/import",
        &["POST"],
        SessionLongRunning,
        || post(import_slide),
    )]
}

/// pptx 取り込みリクエスト。
#[derive(Debug, Deserialize, ToSchema)]
pub struct ImportSlideRequest {
    /// 取り込む pptx（ドライブのファイル）。
    pub file_id: Uuid,
    /// 置き場所（省略時は pptx と同じフォルダ。そこへ書けなければドライブの最上位）。
    #[serde(default)]
    pub parent_id: Option<Uuid>,
    /// スライドの名前（省略時は pptx の名前。`.slide` は自動で付く）。
    #[serde(default)]
    pub name: Option<String>,
}

/// pptx 取り込みの結果。
#[derive(Debug, Serialize, ToSchema)]
pub struct ImportSlideResponse {
    /// 作ったスライド。
    pub node: NodeResponse,
    /// 画像を置いたフォルダ（画像が無ければ null）。
    pub image_folder_id: Option<Uuid>,
    /// 取り込めなかった要素など（画面が利用者に伝える）。
    pub report: office::ImportReport,
}

/// pptx を自前スライドに取り込む（元の見た目のまま・図形と文字は絶対配置）。
#[utoipa::path(
    post, path = "/slides/import", request_body = ImportSlideRequest,
    responses(
        (status = 200, description = "作ったスライドとレポート", body = ImportSlideResponse),
        (status = 400, description = "pptx でない・壊れている・大きすぎる"),
        (status = 401, description = "未認証"),
        (status = 403, description = "置き場所への作成権限が無い"),
        (status = 404, description = "pptx が無い・読めない"),
        (status = 503, description = "変換 worker に届かない・混み合っている"),
    ),
    security(("session" = [])),
)]
pub async fn import_slide(
    State(state): State<AppState>,
    AuthContextExt(ctx): AuthContextExt,
    trace: TraceIdExt,
    Json(req): Json<ImportSlideRequest>,
) -> Result<Json<ImportSlideResponse>, ApiError> {
    // pptx と変換結果を丸ごとメモリに持つので、読む前に同時実行の枠を取る（溢れたら 503）。
    let slot = state.pptx_importer.try_reserve().map_err(to_api_error)?;
    let trace_id = trace.0.as_deref();
    let (source, bytes) = state
        .storage
        .read_file_internal_bounded(&ctx, req.file_id, office::MAX_PPTX_IMPORT_BYTES, trace_id)
        .await
        .map_err(|e| match e {
            StorageError::Invalid(_) => ApiError::BadRequest(format!(
                "取り込める pptx は {} MB までです",
                office::MAX_PPTX_IMPORT_BYTES / 1024 / 1024
            )),
            other => ApiError::from(other),
        })?;
    if !office::is_pptx(&source.name, source.content_type.as_deref()) {
        return Err(ApiError::BadRequest(
            "取り込めるのは PowerPoint（.pptx）だけです".into(),
        ));
    }
    let name = slide_name(req.name.as_deref(), &source.name)?;

    let imported = state
        .pptx_importer
        .convert(ctx.tenant_id(), &source.name, &bytes)
        .await
        .map_err(to_api_error)?;
    drop(bytes);

    // 保存は切り離したタスクで最後まで走らせる。接続が切れたりタイムアウトで応答側が落ちても、
    // スライドを作り終えるか、途中で失敗したら画像フォルダを片付けるところまで必ず進む。
    let job = Store {
        state,
        ctx,
        trace_id: trace.0.clone(),
        parent: req.parent_id.or(source.parent_id),
        may_fall_back: req.parent_id.is_none() && source.parent_id.is_some(),
        name,
    };
    let saved = tokio::spawn(async move {
        let _slot = slot;
        job.run(imported).await
    })
    .await
    .map_err(|e| ApiError::Internal(format!("pptx の取り込み: {e}")))??;
    Ok(Json(saved))
}

/// 変換結果の保存（画像フォルダ → 画像 → `.slide`）。呼び出した人の権限で StorageService を通す。
struct Store {
    state: AppState,
    ctx: authz::AuthContext,
    trace_id: Option<String>,
    /// 置き場所（指定が無ければ pptx と同じフォルダ）。
    parent: Option<Uuid>,
    /// 置き場所が既定で、そこへ書けないとき最上位へ置き直してよいか。
    may_fall_back: bool,
    name: String,
}

impl Store {
    async fn run(self, imported: office::PptxImport) -> Result<ImportSlideResponse, ApiError> {
        let (state, ctx, name) = (&self.state, &self.ctx, self.name.as_str());
        let trace_id = self.trace_id.as_deref();
        let mut parent = self.parent;

        let mut image_folder = None;
        let mut linked = Vec::with_capacity(imported.images.len());
        if !imported.images.is_empty() {
            let folder_name = format!("{name} の画像");
            let folder =
                match create_folder_unique(state, ctx, parent, &folder_name, trace_id).await {
                    Err(StorageError::Forbidden | StorageError::NotFound) if self.may_fall_back => {
                        parent = None;
                        create_folder_unique(state, ctx, None, &folder_name, trace_id).await
                    }
                    other => other,
                }
                .map_err(ApiError::from)?;
            image_folder = Some(folder.id);
            for (n, image) in imported.images.iter().enumerate() {
                let file_name = format!("画像 {}.{}", n + 1, image.ext);
                let saved = state
                    .storage
                    .write_file_unique_internal(
                        ctx,
                        Some(folder.id),
                        &file_name,
                        &image.bytes,
                        &image.content_type,
                        trace_id,
                    )
                    .await;
                match saved {
                    Ok(node) => linked.push((image.key.clone(), node.id)),
                    Err(e) => {
                        discard_folder(state, ctx, folder.id, trace_id).await;
                        return Err(ApiError::from(e));
                    }
                }
            }
        }

        let content = slide_json(
            &imported,
            imported.title.as_deref().unwrap_or(name),
            &linked,
        );
        let created = match create_slide_file(state, ctx, parent, name, &content, trace_id).await {
            Err(ApiError::Forbidden | ApiError::NotFound)
                if self.may_fall_back && image_folder.is_none() =>
            {
                create_slide_file(state, ctx, None, name, &content, trace_id).await
            }
            other => other,
        };
        let node = match created {
            Ok(node) => node,
            Err(e) => {
                if let Some(folder) = image_folder {
                    discard_folder(state, ctx, folder, trace_id).await;
                }
                return Err(e);
            }
        };
        Ok(ImportSlideResponse {
            node: NodeResponse::from(node),
            image_folder_id: image_folder,
            report: imported.report,
        })
    }
}

/// スライドの名前（拡張子なし）。指定が無ければ pptx の名前から `.pptx` を外す。
fn slide_name(requested: Option<&str>, source_name: &str) -> Result<String, ApiError> {
    let raw = match requested.map(str::trim) {
        Some(n) if !n.is_empty() => n.to_string(),
        Some(_) => return Err(ApiError::BadRequest("スライド名を指定してください".into())),
        None => strip_ext(source_name, ".pptx").to_string(),
    };
    let name = strip_ext(&raw, ".slide").trim().to_string();
    if name.is_empty() {
        return Err(ApiError::BadRequest("スライド名を指定してください".into()));
    }
    Ok(name)
}

/// 末尾の拡張子（大文字小文字を区別しない・ASCII）を外す。
fn strip_ext<'a>(name: &'a str, ext: &str) -> &'a str {
    let cut = name.len().saturating_sub(ext.len());
    match (name.get(..cut), name.get(cut..)) {
        (Some(stem), Some(tail)) if tail.eq_ignore_ascii_case(ext) => stem,
        _ => name,
    }
}

/// 正規化前のスライド JSON（画像の目印はドライブ参照に差し替える）。
fn slide_json(imported: &office::PptxImport, title: &str, linked: &[(String, Uuid)]) -> String {
    let slides: Vec<serde_json::Value> = imported
        .slides
        .iter()
        .map(|s| {
            serde_json::json!({
                "id": Uuid::new_v4().to_string(),
                "html": office::link_images(&s.html, linked),
                "notes": s.notes,
                "bg": s.bg,
                "hidden": s.hidden,
            })
        })
        .collect();
    serde_json::json!({
        "version": 1,
        // ページ番号は pptx の側に入っている（あれば）。デッキの番号を重ねて二重にしない。
        "meta": { "title": title, "page_numbers": "off" },
        "slides": slides,
    })
    .to_string()
}

async fn create_slide_file(
    state: &AppState,
    ctx: &authz::AuthContext,
    parent: Option<Uuid>,
    name: &str,
    content: &str,
    trace_id: Option<&str>,
) -> Result<storage::Node, ApiError> {
    // サニタイズ・正規化してから保存する（全流入経路で「サニタイズ済みが正規形」・PIT-40）。
    let normalized = collab::slide::normalize_slide_json(content)
        .map_err(|e| ApiError::BadRequest(format!("取り込んだスライドが不正です: {e}")))?;
    super::collab::create_file_unique(
        state,
        ctx,
        parent,
        &format!("{name}.slide"),
        normalized.as_bytes(),
        collab::SLIDE_MIME,
        trace_id,
    )
    .await
}

/// 同名があれば ` (2)` … を付けてフォルダを作る（上限まで空きが無ければ Conflict）。
async fn create_folder_unique(
    state: &AppState,
    ctx: &authz::AuthContext,
    parent: Option<Uuid>,
    name: &str,
    trace_id: Option<&str>,
) -> Result<storage::Node, StorageError> {
    for attempt in 1..=MAX_FOLDER_ATTEMPTS {
        let candidate = if attempt == 1 {
            name.to_string()
        } else {
            format!("{name} ({attempt})")
        };
        let created = state
            .storage
            .create_folder(ctx, parent, &candidate, trace_id)
            .await;
        if !matches!(created, Err(StorageError::Conflict)) {
            return created;
        }
    }
    Err(StorageError::Conflict)
}

/// 取り込みが途中で失敗したとき、作った画像フォルダをゴミ箱へ移す（失敗はログだけ）。
async fn discard_folder(
    state: &AppState,
    ctx: &authz::AuthContext,
    folder: Uuid,
    trace_id: Option<&str>,
) {
    if let Err(e) = state
        .storage
        .soft_delete_folder(ctx, folder, trace_id)
        .await
    {
        tracing::warn!(error = %e, %folder, "取り込みに失敗した画像フォルダを片付けられませんでした");
    }
}

/// 変換のエラーを HTTP へ写す（422=入力が pptx として読めない→400 / worker 不達・混雑→503）。
fn to_api_error(err: office::OfficeError) -> ApiError {
    match err {
        office::OfficeError::Invalid(msg) => {
            ApiError::BadRequest(format!("pptx を取り込めませんでした: {msg}"))
        }
        office::OfficeError::Worker(msg) => {
            ApiError::ServiceUnavailable(format!("pptx の取り込み: {msg}"))
        }
        other => ApiError::Internal(format!("pptx の取り込み: {other}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 名前は指定か_pptx_の名前から決める() {
        assert_eq!(slide_name(None, "提案.PPTX").unwrap(), "提案");
        assert_eq!(slide_name(None, "提案").unwrap(), "提案");
        assert_eq!(
            slide_name(Some(" 新しい名前 "), "x.pptx").unwrap(),
            "新しい名前"
        );
        assert_eq!(slide_name(Some("案.slide"), "x.pptx").unwrap(), "案");
        assert!(slide_name(Some("  "), "x.pptx").is_err());
        assert!(slide_name(None, ".pptx").is_err());
    }

    #[test]
    fn スライドの_json_は画像の目印を差し替える() {
        let imported = office::PptxImport {
            title: None,
            slides: vec![office::ImportedSlide {
                html: r#"<section class="layout-free"><img data-shiki-import="img-1"></section>"#
                    .into(),
                notes: "メモ".into(),
                bg: Some(serde_json::json!({"color": "#102030"})),
                hidden: true,
            }],
            images: vec![],
            report: office::ImportReport {
                slides: 1,
                images: 1,
                skipped: vec![],
            },
        };
        let node = Uuid::nil();
        let json: serde_json::Value =
            serde_json::from_str(&slide_json(&imported, "提案", &[("img-1".into(), node)]))
                .unwrap();
        assert_eq!(json["meta"]["title"], "提案");
        let slide = &json["slides"][0];
        assert!(slide["html"]
            .as_str()
            .unwrap()
            .contains(&format!(r#"data-shiki-node="{node}""#)));
        assert_eq!(slide["notes"], "メモ");
        assert_eq!(slide["bg"]["color"], "#102030");
        assert_eq!(slide["hidden"], true);
        // 正規化（サニタイズ）を通っても画像の参照と絶対配置の版面は残る。
        let normalized = collab::slide::normalize_slide_json(&json.to_string()).unwrap();
        assert!(normalized.contains("layout-free"));
        assert!(normalized.contains("data-shiki-node"));
        let normalized: serde_json::Value = serde_json::from_str(&normalized).unwrap();
        assert_eq!(normalized["meta"]["page_numbers"], "off");
    }
}
