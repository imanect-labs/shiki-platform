//! pptx → 自前スライド（.slide）の取り込み（#2038・docs/design.md §4.8.3）。
//!
//! ingestion-worker `/import/pptx`（python-pptx・ステートレス bytes 入出力）へ pptx を運び、
//! 絶対配置のスライド HTML・画像・レポートを受け取るだけの純変換。読み出し・画像の保存・
//! `.slide` の作成は呼び出し側（API）が呼び出した人の権限で StorageService を通して行う
//! （worker はストレージに触れない・単一チョークポイント）。
//!
//! worker は内部サービスだが、返ってきた値は保存の前にここで形を確かめる（画像の目印・形式・
//! 数と大きさ）。HTML はこのあと `collab::slide::normalize_slide_json` のサニタイズを必ず通る。

use std::sync::Arc;

use base64::Engine as _;
use serde::{Deserialize, Serialize};
use shiki_http_trace::TracedSend;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use utoipa::ToSchema;

use crate::edit::map_worker_error;
use crate::error::OfficeError;

/// 取り込む pptx の上限（worker の `MAX_IMPORT_BYTES` と対）。
pub const MAX_PPTX_IMPORT_BYTES: i64 = 50 * 1024 * 1024;

const PPTX_TYPE: &str = "application/vnd.openxmlformats-officedocument.presentationml.presentation";

/// worker が返してよい画像の形式（ブラウザがそのまま描けるもの）と拡張子。
const IMAGE_TYPES: &[(&str, &str)] = &[
    ("image/png", "png"),
    ("image/jpeg", "jpg"),
    ("image/gif", "gif"),
    ("image/bmp", "bmp"),
    ("image/webp", "webp"),
];

/// 受け取る画像の数と合計の上限（worker の Limits より少し緩い・二重の歯止め）。
const MAX_IMAGES: usize = 300;
const MAX_TOTAL_IMAGE_BYTES: usize = 80 * 1024 * 1024;

/// worker 応答の上限（画像の base64 ＋ HTML。worker の出力上限より緩い・それを超える応答は読まない）。
const MAX_RESPONSE_BYTES: usize = 160 * 1024 * 1024;

/// このプロセスで同時に走らせる取り込みの数。pptx と変換結果を丸ごとメモリに持つので、
/// 読み出しより前にここで絞る（溢れたら待たせず 503）。
const MAX_CONCURRENT_IMPORTS: usize = 2;

/// 取り込みの対象か（拡張子か content_type が pptx）。
pub fn is_pptx(name: &str, content_type: Option<&str>) -> bool {
    content_type.is_some_and(|ct| ct.eq_ignore_ascii_case(PPTX_TYPE))
        || name.to_ascii_lowercase().ends_with(".pptx")
}

/// 取り込んだスライド 1 枚（HTML は未サニタイズ・画像は `data-shiki-import` の目印のまま）。
#[derive(Debug, Clone, Deserialize)]
pub struct ImportedSlide {
    pub html: String,
    #[serde(default)]
    pub notes: String,
    #[serde(default)]
    pub bg: Option<serde_json::Value>,
    #[serde(default)]
    pub hidden: bool,
}

/// 取り込んだ画像（形式と目印は確かめ済み）。
#[derive(Debug, Clone)]
pub struct ImportedImage {
    /// HTML の `data-shiki-import` の値（`img-N`）。
    pub key: String,
    pub content_type: String,
    pub ext: &'static str,
    pub bytes: Vec<u8>,
}

/// 取り込めなかった要素の種類ごとのまとめ。
#[derive(Debug, Clone, Deserialize, Serialize, ToSchema)]
pub struct ImportSkipped {
    /// 種類（chart・smartart・image_format など）。
    pub kind: String,
    /// 画面に出す名前（「グラフ」など）。
    pub label: String,
    /// 含まれていたスライドの番号（1 始まり）。
    pub slides: Vec<u32>,
}

/// 取り込みのレポート（画面がそのまま利用者に伝える）。
#[derive(Debug, Clone, Deserialize, Serialize, ToSchema)]
pub struct ImportReport {
    pub slides: u32,
    pub images: u32,
    pub skipped: Vec<ImportSkipped>,
}

/// 取り込みの結果。
#[derive(Debug, Clone)]
pub struct PptxImport {
    /// 文書のプロパティのタイトル（無ければ None）。
    pub title: Option<String>,
    pub slides: Vec<ImportedSlide>,
    pub images: Vec<ImportedImage>,
    pub report: ImportReport,
}

#[derive(Deserialize)]
struct WorkerImage {
    key: String,
    content_type: String,
    data_base64: String,
}

#[derive(Deserialize)]
struct WorkerImportResponse {
    title: Option<String>,
    slides: Vec<ImportedSlide>,
    images: Vec<WorkerImage>,
    report: ImportReport,
}

/// pptx 取り込みの worker クライアント（純変換・保存しない）。
pub struct PptxImporter {
    http: reqwest::Client,
    worker_base_url: String,
    slots: Arc<Semaphore>,
}

/// 取り込み 1 件分の枠（落とすと空く）。
pub struct ImportSlot(#[allow(dead_code)] OwnedSemaphorePermit);

impl PptxImporter {
    pub fn new(http: reqwest::Client, worker_base_url: &str) -> Self {
        PptxImporter {
            http,
            worker_base_url: worker_base_url.trim_end_matches('/').to_string(),
            slots: Arc::new(Semaphore::new(MAX_CONCURRENT_IMPORTS)),
        }
    }

    /// 取り込みの枠を取る（空きが無ければ待たずに `Worker`＝混み合っている）。
    /// pptx を読む前に取り、保存まで終わるまで持つ。
    pub fn try_reserve(&self) -> Result<ImportSlot, OfficeError> {
        Arc::clone(&self.slots)
            .try_acquire_owned()
            .map(ImportSlot)
            .map_err(|_| OfficeError::Worker("取り込みが混み合っています".into()))
    }

    /// pptx の bytes を worker でスライドの形に変換する。
    pub async fn convert(
        &self,
        tenant_id: &str,
        file_name: &str,
        bytes: &[u8],
    ) -> Result<PptxImport, OfficeError> {
        if i64::try_from(bytes.len()).unwrap_or(i64::MAX) > MAX_PPTX_IMPORT_BYTES {
            return Err(OfficeError::Invalid(format!(
                "取り込める pptx は {} MB までです",
                MAX_PPTX_IMPORT_BYTES / 1024 / 1024
            )));
        }
        let resp = self
            .http
            .post(format!("{}/import/pptx", self.worker_base_url))
            .json(&serde_json::json!({
                "tenant_id": tenant_id,
                "file_name": file_name,
                "data_base64": base64::engine::general_purpose::STANDARD.encode(bytes),
            }))
            .send_traced()
            .await
            .map_err(|e| OfficeError::Worker(e.to_string()))?;
        if !resp.status().is_success() {
            return Err(map_worker_error(resp).await);
        }
        let raw = read_bounded(resp, MAX_RESPONSE_BYTES).await?;
        let body: WorkerImportResponse = serde_json::from_slice(&raw)
            .map_err(|e| OfficeError::Worker(format!("worker 応答の解釈に失敗: {e}")))?;
        let images = check_images(body.images)?;
        Ok(PptxImport {
            title: body.title,
            slides: body.slides,
            images,
            report: body.report,
        })
    }
}

/// 応答の本文を上限まで読む（超えたら読むのをやめて `Worker`）。
async fn read_bounded(mut resp: reqwest::Response, limit: usize) -> Result<Vec<u8>, OfficeError> {
    let mut buf = Vec::new();
    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|e| OfficeError::Worker(format!("worker 応答の受信に失敗: {e}")))?
    {
        if buf.len() + chunk.len() > limit {
            return Err(OfficeError::Worker("worker の応答が大きすぎます".into()));
        }
        buf.extend_from_slice(&chunk);
    }
    Ok(buf)
}

/// worker の返した画像を確かめる（目印の形・形式・数と大きさ）。
fn check_images(images: Vec<WorkerImage>) -> Result<Vec<ImportedImage>, OfficeError> {
    if images.len() > MAX_IMAGES {
        return Err(OfficeError::Worker(
            "worker が返した画像が多すぎます".into(),
        ));
    }
    let mut total = 0usize;
    let mut out = Vec::with_capacity(images.len());
    for image in images {
        if !is_image_key(&image.key) {
            return Err(OfficeError::Worker(format!(
                "worker が返した画像の目印が不正です: {}",
                image.key.chars().take(40).collect::<String>()
            )));
        }
        let content_type = image.content_type.to_ascii_lowercase();
        let Some((_, ext)) = IMAGE_TYPES.iter().find(|(ct, _)| *ct == content_type) else {
            return Err(OfficeError::Worker(format!(
                "worker が対応外の画像形式を返しました: {content_type}"
            )));
        };
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(image.data_base64.as_bytes())
            .map_err(|e| OfficeError::Worker(format!("worker 応答の画像の base64 が不正: {e}")))?;
        total += bytes.len();
        if total > MAX_TOTAL_IMAGE_BYTES {
            return Err(OfficeError::Worker(
                "worker が返した画像が大きすぎます".into(),
            ));
        }
        out.push(ImportedImage {
            key: image.key,
            content_type,
            ext,
            bytes,
        });
    }
    Ok(out)
}

/// 画像の目印は `img-<数字>` だけ（HTML の属性値へそのまま差し込むため形を絞る）。
fn is_image_key(key: &str) -> bool {
    key.strip_prefix("img-")
        .is_some_and(|n| !n.is_empty() && n.len() <= 6 && n.bytes().all(|b| b.is_ascii_digit()))
}

/// スライドの HTML の画像の目印を、ドライブのファイル参照（`data-shiki-node`）に差し替える。
///
/// 差し替えなかった目印（対応する画像が無いもの）は、属性ごと後段のサニタイズで落ちる
/// （`data-shiki-import` は許可リストに無い）。
pub fn link_images(html: &str, nodes: &[(String, uuid::Uuid)]) -> String {
    const MARK: &str = r#"data-shiki-import=""#;
    let nodes: std::collections::HashMap<&str, &uuid::Uuid> =
        nodes.iter().map(|(k, n)| (k.as_str(), n)).collect();
    // 1 回の走査で差し替える（画像の数だけ HTML を舐め直さない）。
    let mut out = String::with_capacity(html.len());
    let mut rest = html;
    while let Some(at) = rest.find(MARK) {
        let value = &rest[at + MARK.len()..];
        let Some(end) = value.find('"') else { break };
        let after = &value[end + 1..];
        out.push_str(&rest[..at]);
        match nodes.get(&value[..end]) {
            Some(node) => {
                out.push_str(r#"data-shiki-node=""#);
                out.push_str(&node.to_string());
                out.push('"');
            }
            // 対応する画像が無い目印はそのまま残す（後段のサニタイズで落ちる）。
            None => out.push_str(&rest[at..rest.len() - after.len()]),
        }
        rest = after;
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn image(key: &str, content_type: &str, data: &[u8]) -> WorkerImage {
        WorkerImage {
            key: key.into(),
            content_type: content_type.into(),
            data_base64: base64::engine::general_purpose::STANDARD.encode(data),
        }
    }

    #[test]
    fn 取り込みの枠は上限を超えると混み合いになる() {
        let importer = PptxImporter::new(reqwest::Client::new(), "http://127.0.0.1:1/");
        let held: Vec<_> = (0..MAX_CONCURRENT_IMPORTS)
            .map(|_| importer.try_reserve().unwrap())
            .collect();
        assert!(matches!(
            importer.try_reserve(),
            Err(OfficeError::Worker(_))
        ));
        drop(held);
        assert!(importer.try_reserve().is_ok());
    }

    #[test]
    fn pptx_の判定は拡張子か_content_type() {
        assert!(is_pptx("提案.PPTX", None));
        assert!(is_pptx("提案", Some(PPTX_TYPE)));
        assert!(!is_pptx("提案.ppt", Some("application/vnd.ms-powerpoint")));
    }

    #[test]
    fn 画像の目印と形式を確かめる() {
        let ok = check_images(vec![image("img-1", "image/PNG", b"png")]).unwrap();
        assert_eq!(ok[0].ext, "png");
        assert_eq!(ok[0].content_type, "image/png");
        assert_eq!(ok[0].bytes, b"png");

        for bad in ["img-", "img-1\" onerror=\"x", "x-1", "img-1234567"] {
            assert!(
                check_images(vec![image(bad, "image/png", b"")]).is_err(),
                "{bad}"
            );
        }
        assert!(check_images(vec![image("img-1", "image/svg+xml", b"<svg/>")]).is_err());
        let mut bad = image("img-1", "image/png", b"");
        bad.data_base64 = "!!".into();
        assert!(check_images(vec![bad]).is_err());
    }

    #[test]
    fn 画像の数と合計の大きさに上限がある() {
        let many = (0..=MAX_IMAGES)
            .map(|i| image(&format!("img-{i}"), "image/png", b""))
            .collect();
        assert!(check_images(many).is_err());
        let big = vec![0u8; MAX_TOTAL_IMAGE_BYTES / 2 + 1];
        assert!(check_images(vec![
            image("img-1", "image/png", &big),
            image("img-2", "image/png", &big),
        ])
        .is_err());
    }

    #[test]
    fn 目印をドライブの参照に差し替える() {
        let node = uuid::Uuid::nil();
        let html = r#"<img data-shiki-import="img-1" style="x"><img data-shiki-import="img-12">"#;
        let out = link_images(html, &[("img-1".into(), node)]);
        assert_eq!(
            out,
            format!(r#"<img data-shiki-node="{node}" style="x"><img data-shiki-import="img-12">"#)
        );
        // 閉じていない目印は触らない。
        let broken = r#"<p>a</p><img data-shiki-import="img-1"#;
        assert_eq!(link_images(broken, &[("img-1".into(), node)]), broken);
    }
}
