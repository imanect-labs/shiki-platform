//! 一太郎（.jtd）→ Word（.docx）の変換と保存（トラックJTD・JTD.7）。
//!
//! ドライブのメニュー（`POST /files/{id}/convert-to-docx`）とチャットのツール
//! （`drive.convert_to_word`）の共通部分。**元のファイルは変えず、同じフォルダに新しい
//! .docx を作る。** 読み出しも書き込みも発話ユーザーの `AuthContext` で StorageService を通す
//! （閲覧権限で読み、親フォルダの作成権限で書く・監査と版は書き込み側が持つ）。
//!
//! 変換そのものはプロセス内で走る。防御（同時実行数・時間の上限・ブロッキングスレッド・
//! 資源上限）は [`jtd::convert_to_docx`] が持つ（`docs/design.md` の決定）。

use authz::AuthContext;
use storage::{Node, StorageService};
use uuid::Uuid;

use crate::error::OfficeError;
use crate::templates::DOCX_CONTENT_TYPE;

/// 変換を受け付ける拡張子。
pub const JTD_EXTENSION: &str = "jtd";

/// 一太郎の文書ファイルか（拡張子で判定する。中身は変換時に確かめる）。
pub fn is_jtd_name(name: &str) -> bool {
    name.rsplit_once('.')
        .is_some_and(|(stem, ext)| !stem.is_empty() && ext.eq_ignore_ascii_case(JTD_EXTENSION))
}

/// 変換後のファイル名（拡張子だけを .docx に替える）。
pub fn docx_name_for(name: &str) -> String {
    let stem = name.rsplit_once('.').map_or(name, |(stem, _)| stem).trim();
    let stem = if stem.is_empty() {
        "一太郎文書"
    } else {
        stem
    };
    format!("{stem}.docx")
}

/// 変換結果（まだ保存していない）。
#[derive(Debug)]
pub struct ConvertedJtd {
    /// 元のファイル。
    pub source: Node,
    /// 保存するときの名前（`<元の名前>.docx`）。
    pub name: String,
    /// docx のバイト列。
    pub bytes: Vec<u8>,
}

impl ConvertedJtd {
    /// docx の MIME。
    pub fn content_type(&self) -> &'static str {
        DOCX_CONTENT_TYPE
    }
}

/// 変換できなかった理由を、画面・チャットにそのまま出せる文にする。
///
/// 解析の内訳は返さない（フォーマット解析のオラクルにしない・詳細は `tracing`）。
fn refused(error: &jtd::JtdError) -> OfficeError {
    OfficeError::Invalid(match error {
        jtd::JtdError::NotJtd | jtd::JtdError::Malformed => {
            "一太郎の文書として読み取れませんでした。ファイルが壊れていないか確かめてください。".into()
        }
        jtd::JtdError::Unsupported => {
            "この一太郎の形式（圧縮形式など）はまだ Word に変換できません。一太郎で .jtd として保存し直してください。".into()
        }
        jtd::JtdError::TooLarge(_) => {
            format!(
                "一太郎ファイルが大きすぎるため変換できません（上限 {} MB）。",
                jtd::JtdLimits::DEFAULT.max_input_bytes() / 1024 / 1024
            )
        }
        jtd::JtdError::TimedOut => {
            "変換が混み合っているか、時間内に終わりませんでした。しばらくしてからもう一度試してください。".into()
        }
        jtd::JtdError::DocxWrite => "Word ファイルの書き出しに失敗しました。".into(),
    })
}

/// ファイルを読んで docx に変換する（保存はしない）。
///
/// 読めない・見えないファイルは `Storage(NotFound/Forbidden)` のまま返す（存在の秘匿は
/// StorageService の決まりに従う）。
pub async fn convert_jtd_file(
    storage: &StorageService,
    ctx: &AuthContext,
    file_id: Uuid,
    trace_id: Option<&str>,
) -> Result<ConvertedJtd, OfficeError> {
    let metadata = storage.get_metadata(ctx, file_id, trace_id).await?;
    if !is_jtd_name(&metadata.name) {
        return Err(OfficeError::Invalid(
            "Word に変換できるのは一太郎の文書（.jtd）だけです。".into(),
        ));
    }
    let limit = jtd::JtdLimits::DEFAULT.max_input_bytes();
    if metadata
        .size_bytes
        .is_some_and(|size| usize::try_from(size).map_or(true, |size| size > limit))
    {
        return Err(refused(&jtd::JtdError::TooLarge(jtd::JtdLimitKind::Input)));
    }
    let (source, bytes) = storage
        .read_file_internal_bounded(
            ctx,
            file_id,
            i64::try_from(limit).unwrap_or(i64::MAX),
            trace_id,
        )
        .await?;
    let docx = jtd::convert_to_docx(bytes).await.map_err(|error| {
        tracing::info!(%error, file_id = %file_id, "jtd: Word への変換を断りました");
        refused(&error)
    })?;
    Ok(ConvertedJtd {
        name: docx_name_for(&source.name),
        source,
        bytes: docx,
    })
}

#[cfg(test)]
mod tests {
    use super::{docx_name_for, is_jtd_name};

    #[test]
    fn recognises_jtd_names() {
        assert!(is_jtd_name("申請書.jtd"));
        assert!(is_jtd_name("FORM.JTD"));
        assert!(!is_jtd_name("申請書.docx"));
        assert!(!is_jtd_name(".jtd"));
        assert!(!is_jtd_name("jtd"));
        assert!(!is_jtd_name("archive.jtd.zip"));
    }

    #[test]
    fn replaces_only_the_extension() {
        assert_eq!(docx_name_for("様式第1号.jtd"), "様式第1号.docx");
        assert_eq!(docx_name_for("a.b.JTD"), "a.b.docx");
        assert_eq!(docx_name_for(".jtd"), "一太郎文書.docx");
    }
}
