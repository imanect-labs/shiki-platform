//! 一括取込の行の渡し方（値の行・JSON の本文のままの行）と、本文を読む前の確かめ。

use std::borrow::Cow;

use authz::{AuthContext, Relation};
use storage::audit::AuditAction;
use uuid::Uuid;

use super::{BulkImportOptions, BulkJsonRows, BulkUpsertRow, MAX_BULK_ROWS, MAX_BULK_ROW_BYTES};
use crate::store::DataStore;
use crate::DataError;

/// 取込の行の渡し方。
pub(super) enum ImportRows {
    /// 値に広げた行。
    Values(Vec<BulkUpsertRow>),
    /// JSON の本文のままの行（使うときに 1 行ずつ広げる）。
    Json(BulkJsonRows),
}

impl ImportRows {
    pub(super) fn len(&self) -> usize {
        match self {
            ImportRows::Values(rows) => rows.len(),
            ImportRows::Json(rows) => rows.len(),
        }
    }

    /// 行の数と大きさの上限（値の行は、ステージングへ積むときに確かめる）。
    pub(super) fn check_limits(&self) -> Result<(), DataError> {
        match self {
            ImportRows::Values(_) => Ok(()),
            ImportRows::Json(rows) => rows.check_limits(),
        }
    }

    /// `i` 行目を値に広げるときに読むバイト数（値の行は 0）。
    pub(super) fn bytes_to_read(&self, i: usize) -> usize {
        match self {
            ImportRows::Values(_) => 0,
            ImportRows::Json(rows) => rows.row_bytes(i),
        }
    }

    /// `i` 行目（0 始まり・`i < len()`）。
    pub(super) fn row(&self, i: usize) -> Result<Cow<'_, BulkUpsertRow>, DataError> {
        match self {
            ImportRows::Values(rows) => rows
                .get(i)
                .map(Cow::Borrowed)
                .ok_or_else(|| DataError::Internal("取込の行の番号が範囲の外です".into())),
            ImportRows::Json(rows) => rows.row(i).map(Cow::Owned),
        }
    }
}

/// 行数の上限の誤り。
pub(super) fn too_many_rows() -> DataError {
    DataError::Invalid(format!("1 回に取り込める行は {MAX_BULK_ROWS} 行までです"))
}

/// 1 行の大きさの上限の誤り（`row_no` は 1 始まり）。
pub(super) fn row_too_large(row_no: usize) -> DataError {
    DataError::Invalid(format!(
        "{row_no} 行目が大きすぎます（最大 {MAX_BULK_ROW_BYTES} バイト）"
    ))
}

impl DataStore {
    /// 一括取込を始めてよいか（editor・テーブルがあるか）を、本文を読む前に確かめる。
    ///
    /// 開始（[`Self::start_bulk_import_json`] など）も同じことを確かめ直す。
    pub async fn authorize_bulk_import(
        &self,
        ctx: &AuthContext,
        table_id: Uuid,
        trace_id: Option<&str>,
    ) -> Result<(), DataError> {
        self.require(
            ctx,
            table_id,
            Relation::Editor,
            AuditAction::DataRecordBulkImport,
            trace_id,
        )
        .await?;
        self.fetch_live(ctx, table_id).await.map(|_| ())
    }

    /// JSON の本文の行で一括取込を始める（editor・規則は [`Self::start_bulk_import`] と同じ）。取込 ID を返す。
    pub async fn start_bulk_import_json(
        &self,
        ctx: &AuthContext,
        table_id: Uuid,
        rows: BulkJsonRows,
        opts: BulkImportOptions,
        trace_id: Option<&str>,
    ) -> Result<Uuid, DataError> {
        let rows = ImportRows::Json(rows);
        self.start_import(ctx, table_id, Uuid::new_v4(), rows, opts, trace_id)
            .await
    }
}
