//! StorageService: 組織のテンプレート（ストアのテンプレート・#1482・migration 0175）。
//!
//! ドライブの Office ファイル（Word・Excel・PowerPoint）を「テンプレートにする」と、その時点の写しを組織の
//! メンバー全員が読める場所に置き（[`StorageService::publish_org_snapshot`]）、ストアに並べる台帳
//! （`store_template`）に 1 行足す。テンプレートから作る人は、その写しを自分の権限で読み、自分のドライブに書く。
//!
//! - **出す**: 元のファイルの owner だけ。同じファイルを出し直すと、前の写しを取り下げて新しい行にする。
//! - **一覧・詳細**: 台帳の公開中の行のうち、写しを呼ぶ人が実際に読めるもの（viewer の BatchCheck・
//!   台帳と OpenFGA の両方を通す）。
//! - **作る**: 写しを読み（viewer の check と監査）、呼ぶ人のドライブの `parent_id`（無ければマイドライブ）に
//!   同じ名前で書く（衝突したら番号を付ける）。
//! - **取り下げる**: 出した人か組織の管理者。台帳を取り下げにしてから写しの viewer を剥がす。

#[allow(clippy::wildcard_imports)]
use super::*;
use crate::audit::AuditAction;
use crate::destination::SaveDestination;
use serde::Serialize;
use utoipa::ToSchema;

/// 一覧で読む上限（新しい順）。
const LIST_LIMIT: i64 = 200;
/// 題の長さの上限（文字数）。
pub const MAX_TEMPLATE_TITLE: usize = 100;
/// 説明の長さの上限（文字数）。
pub const MAX_TEMPLATE_DESCRIPTION: usize = 500;
/// プレビューの本文の長さの上限（文字数）。
pub const MAX_TEMPLATE_PREVIEW: usize = 2000;

/// 組織のテンプレートにできるファイルの種類。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum OrgTemplateKind {
    /// Word（.docx）。
    Document,
    /// Excel（.xlsx）。
    Spreadsheet,
    /// PowerPoint（.pptx）。
    Presentation,
}

impl OrgTemplateKind {
    /// ファイル名の拡張子から種類を決める（Office の形式でなければ `None`）。
    pub fn from_file_name(name: &str) -> Option<Self> {
        let ext = name.rsplit_once('.')?.1.to_ascii_lowercase();
        match ext.as_str() {
            "docx" => Some(Self::Document),
            "xlsx" => Some(Self::Spreadsheet),
            "pptx" => Some(Self::Presentation),
            _ => None,
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::Document => "document",
            Self::Spreadsheet => "spreadsheet",
            Self::Presentation => "presentation",
        }
    }

    fn parse(s: &str) -> Result<Self, StorageError> {
        match s {
            "document" => Ok(Self::Document),
            "spreadsheet" => Ok(Self::Spreadsheet),
            "presentation" => Ok(Self::Presentation),
            other => Err(StorageError::Integrity(format!(
                "テンプレートの種類が不正です: {other}"
            ))),
        }
    }
}

/// 組織のテンプレートの 1 件。
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct OrgTemplate {
    pub id: Uuid,
    pub kind: OrgTemplateKind,
    pub title: String,
    pub description: String,
    /// 作るときのファイル名（出したときの元のファイルの名前）。
    pub file_name: String,
    pub size_bytes: i64,
    /// 出した時点の本文の抜き出し（索引に無ければ空）。
    pub preview_text: String,
    /// 出した人（ユーザー ID）。
    pub publisher: String,
    pub published_at: DateTime<Utc>,
    /// 呼ぶ人が出した人か（取り下げ・出し直しの操作を見せる）。
    pub mine: bool,
    /// 呼ぶ人が取り下げられるか（一覧では出した人か、詳細では組織の管理者も）。
    pub can_withdraw: bool,
}

/// テンプレートにするときの中身（題・説明・プレビュー）。
#[derive(Debug, Clone)]
pub struct OrgTemplateDraft {
    pub title: String,
    pub description: String,
    /// 本文の抜き出し（呼ぶ側が索引から読む・長ければ切る）。
    pub preview_text: String,
}

#[derive(sqlx::FromRow)]
struct TemplateRow {
    id: Uuid,
    kind: String,
    title: String,
    description: String,
    file_name: String,
    size_bytes: i64,
    preview_text: String,
    publisher: String,
    published_at: DateTime<Utc>,
    snapshot_node_id: Uuid,
}

const TEMPLATE_COLS: &str = "id, kind, title, description, file_name, size_bytes, preview_text, \
                             publisher, published_at, snapshot_node_id";

impl TemplateRow {
    fn into_template(self, ctx: &AuthContext) -> Result<OrgTemplate, StorageError> {
        Ok(OrgTemplate {
            id: self.id,
            kind: OrgTemplateKind::parse(&self.kind)?,
            mine: self.publisher == ctx.principal().id,
            can_withdraw: self.publisher == ctx.principal().id,
            title: self.title,
            description: self.description,
            file_name: self.file_name,
            size_bytes: self.size_bytes,
            preview_text: self.preview_text,
            publisher: self.publisher,
            published_at: self.published_at,
        })
    }
}

/// 長さの上限で切る（文字数）。
fn clip(s: &str, max: usize) -> String {
    s.chars().take(max).collect()
}

/// 題と説明を確かめて整える（題は空にできない・長すぎるものは 400）。
fn checked_draft(draft: &OrgTemplateDraft) -> Result<OrgTemplateDraft, StorageError> {
    let title = draft.title.trim().to_owned();
    if title.is_empty() {
        return Err(StorageError::Invalid("題を入力してください".into()));
    }
    if title.chars().count() > MAX_TEMPLATE_TITLE {
        return Err(StorageError::Invalid(format!(
            "題は {MAX_TEMPLATE_TITLE} 文字以内にしてください"
        )));
    }
    let description = draft.description.trim().to_owned();
    if description.chars().count() > MAX_TEMPLATE_DESCRIPTION {
        return Err(StorageError::Invalid(format!(
            "説明は {MAX_TEMPLATE_DESCRIPTION} 文字以内にしてください"
        )));
    }
    Ok(OrgTemplateDraft {
        title,
        description,
        preview_text: clip(draft.preview_text.trim(), MAX_TEMPLATE_PREVIEW),
    })
}

/// キーワード（空白で区切った語がすべて題か説明に含まれる・大文字小文字は区別しない）。
fn matches_query(t: &OrgTemplate, q: &str) -> bool {
    let hay = format!("{}\n{}", t.title, t.description).to_lowercase();
    q.split_whitespace()
        .all(|w| hay.contains(&w.to_lowercase()))
}

impl StorageService {
    /// ドライブのファイル `source_id` を組織のテンプレートにする。
    ///
    /// owner でなければ `Forbidden`、Office の形式でなければ `Invalid`。同じファイルが公開中なら、前の写しを
    /// 取り下げて置き換える。
    #[tracing::instrument(
        name = "storage.publish_org_template",
        skip_all,
        fields(tenant_id = ctx.tenant_id(), node_id = %source_id),
    )]
    pub async fn publish_org_template(
        &self,
        ctx: &AuthContext,
        source_id: Uuid,
        draft: OrgTemplateDraft,
        trace_id: Option<&str>,
    ) -> Result<OrgTemplate, StorageError> {
        let draft = checked_draft(&draft)?;
        let mut kind = None;
        let (snapshot, source) = self
            .publish_org_snapshot(
                ctx,
                source_id,
                |node| {
                    kind = OrgTemplateKind::from_file_name(&node.name);
                    kind.map(|_| ()).ok_or_else(|| {
                        StorageError::Invalid(
                            "テンプレートにできるのは Word・Excel・PowerPoint のファイルです"
                                .into(),
                        )
                    })
                },
                trace_id,
            )
            .await?;
        let kind = kind.ok_or(StorageError::NotFound)?;
        match self
            .insert_template_row(ctx, kind, &draft, &snapshot, &source, trace_id)
            .await
        {
            Ok((template, replaced)) => {
                // 置き換えた前の写しの viewer を剥がす（台帳からはもう外れているので、失敗しても一覧には出ない）。
                if let Some(old) = replaced {
                    if let Err(e) = self.withdraw_org_snapshot(ctx, old, trace_id).await {
                        tracing::warn!(error = %e, snapshot = %old, "前のテンプレートの写しの viewer を剥がせませんでした");
                    }
                }
                Ok(template)
            }
            Err(e) => {
                // 台帳に載らなかった写しは誰にも見せない。
                if let Err(undo) = self.withdraw_org_snapshot(ctx, snapshot.id, trace_id).await {
                    tracing::warn!(error = %undo, snapshot = %snapshot.id, "載せられなかった写しの viewer を剥がせませんでした");
                }
                Err(e)
            }
        }
    }

    /// 台帳に 1 行足す（同じ元のファイルの公開中の行は取り下げにし、その写しの ID を返す）。
    async fn insert_template_row(
        &self,
        ctx: &AuthContext,
        kind: OrgTemplateKind,
        draft: &OrgTemplateDraft,
        snapshot: &Node,
        source: &Node,
        trace_id: Option<&str>,
    ) -> Result<(OrgTemplate, Option<Uuid>), StorageError> {
        let me = &ctx.principal().id;
        let mut tx = self.db.begin().await?;
        let replaced: Option<Uuid> = sqlx::query_scalar(
            "UPDATE store_template SET status = 'withdrawn', withdrawn_by = $4, withdrawn_at = now() \
             WHERE tenant_id = $1 AND org = $2 AND source_node_id = $3 AND status = 'published' \
             RETURNING snapshot_node_id",
        )
        .bind(ctx.tenant_id())
        .bind(ctx.org())
        .bind(source.id)
        .bind(me)
        .fetch_optional(&mut *tx)
        .await?;
        let row: TemplateRow = sqlx::query_as(&format!(
            "INSERT INTO store_template \
               (tenant_id, org, id, kind, title, description, file_name, content_type, size_bytes, \
                snapshot_node_id, source_node_id, preview_text, publisher) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13) \
             RETURNING {TEMPLATE_COLS}"
        ))
        .bind(ctx.tenant_id())
        .bind(ctx.org())
        .bind(Uuid::new_v4())
        .bind(kind.as_str())
        .bind(&draft.title)
        .bind(&draft.description)
        .bind(&snapshot.name)
        .bind(
            snapshot
                .content_type
                .as_deref()
                .unwrap_or("application/octet-stream"),
        )
        .bind(snapshot.size_bytes.unwrap_or(0))
        .bind(snapshot.id)
        .bind(source.id)
        .bind(&draft.preview_text)
        .bind(me)
        .fetch_one(&mut *tx)
        .await
        .map_err(|e| match &e {
            sqlx::Error::Database(d) if d.is_unique_violation() => StorageError::Conflict,
            _ => StorageError::from(e),
        })?;
        audit::record_on(
            &mut tx,
            ctx,
            AuditEntry {
                action: AuditAction::StoreTemplatePublish,
                object_type: "file",
                object_id: &source.id.to_string(),
                decision: Decision::Allow,
                trace_id,
                metadata: json!({
                    "template_id": row.id,
                    "snapshot_id": snapshot.id,
                    "kind": kind.as_str(),
                    "title": draft.title,
                    "replaced": replaced,
                }),
            },
            Chain::Yes,
        )
        .await?;
        tx.commit().await?;
        Ok((row.into_template(ctx)?, replaced))
    }

    /// 組織の公開中のテンプレート（新しい順・写しを呼ぶ人が読めるものだけ）。`q` はキーワード。
    pub async fn list_org_templates(
        &self,
        ctx: &AuthContext,
        q: &str,
    ) -> Result<Vec<OrgTemplate>, StorageError> {
        let rows: Vec<TemplateRow> = sqlx::query_as(&format!(
            "SELECT {TEMPLATE_COLS} FROM store_template \
             WHERE tenant_id = $1 AND org = $2 AND status = 'published' \
             ORDER BY published_at DESC, id LIMIT $3"
        ))
        .bind(ctx.tenant_id())
        .bind(ctx.org())
        .bind(LIST_LIMIT)
        .fetch_all(&self.db)
        .await?;
        let targets: Vec<(NodeKind, Uuid)> = rows
            .iter()
            .map(|r| (NodeKind::File, r.snapshot_node_id))
            .collect();
        let mut allowed = Vec::with_capacity(targets.len());
        for chunk in targets.chunks(authz::fga_http::MAX_CHECKS_PER_BATCH) {
            allowed.extend(
                super::post_filter::batch_decisions(&*self.authz, ctx, Relation::Viewer, chunk)
                    .await?,
            );
        }
        let mut out = Vec::new();
        for (row, ok) in rows.into_iter().zip(allowed) {
            if !ok {
                continue;
            }
            let t = row.into_template(ctx)?;
            if matches_query(&t, q) {
                out.push(t);
            }
        }
        Ok(out)
    }

    /// 公開中のテンプレート 1 件（写しを読めなければ `NotFound`）。写しの ID も返す。
    async fn published_template(
        &self,
        ctx: &AuthContext,
        id: Uuid,
    ) -> Result<(OrgTemplate, Uuid), StorageError> {
        let row: Option<TemplateRow> = sqlx::query_as(&format!(
            "SELECT {TEMPLATE_COLS} FROM store_template \
             WHERE tenant_id = $1 AND org = $2 AND id = $3 AND status = 'published'"
        ))
        .bind(ctx.tenant_id())
        .bind(ctx.org())
        .bind(id)
        .fetch_optional(&self.db)
        .await?;
        let row = row.ok_or(StorageError::NotFound)?;
        let readable = self
            .authz
            .check(
                &ctx.subject(),
                Relation::Viewer,
                &ctx.ns().file(&row.snapshot_node_id.to_string()),
                Consistency::HigherConsistency,
            )
            .await?;
        if !readable {
            return Err(StorageError::NotFound);
        }
        let snapshot = row.snapshot_node_id;
        Ok((row.into_template(ctx)?, snapshot))
    }

    /// 公開中のテンプレートの詳細。
    pub async fn get_org_template(
        &self,
        ctx: &AuthContext,
        id: Uuid,
    ) -> Result<OrgTemplate, StorageError> {
        let mut t = self.published_template(ctx, id).await?.0;
        if !t.can_withdraw {
            t.can_withdraw = self
                .is_org_admin(ctx, Consistency::HigherConsistency)
                .await?;
        }
        Ok(t)
    }

    /// テンプレートから、呼ぶ人のドライブの `destination` にファイルを作る。
    #[tracing::instrument(
        name = "storage.use_org_template",
        skip_all,
        fields(tenant_id = ctx.tenant_id(), template_id = %id),
    )]
    pub async fn use_org_template(
        &self,
        ctx: &AuthContext,
        id: Uuid,
        destination: impl Into<SaveDestination>,
        trace_id: Option<&str>,
    ) -> Result<Node, StorageError> {
        let (template, snapshot) = self.published_template(ctx, id).await?;
        let (snap, bytes) = self.read_file_internal(ctx, snapshot, trace_id).await?;
        let content_type = snap
            .content_type
            .as_deref()
            .unwrap_or("application/octet-stream");
        let node = self
            .write_file_unique_internal(
                ctx,
                destination,
                &template.file_name,
                &bytes,
                content_type,
                trace_id,
            )
            .await?;
        self.audit
            .record(
                ctx,
                AuditEntry {
                    action: AuditAction::StoreTemplateUse,
                    object_type: "file",
                    object_id: &node.id.to_string(),
                    decision: Decision::Allow,
                    trace_id,
                    metadata: json!({ "template_id": id, "snapshot_id": snapshot }),
                },
            )
            .await?;
        Ok(node)
    }

    /// テンプレートを取り下げる（出した人か組織の管理者・取り下げ済みなら `NotFound`）。
    #[tracing::instrument(
        name = "storage.withdraw_org_template",
        skip_all,
        fields(tenant_id = ctx.tenant_id(), template_id = %id),
    )]
    pub async fn withdraw_org_template(
        &self,
        ctx: &AuthContext,
        id: Uuid,
        trace_id: Option<&str>,
    ) -> Result<(), StorageError> {
        let found: Option<(String, Uuid)> = sqlx::query_as(
            "SELECT publisher, snapshot_node_id FROM store_template \
             WHERE tenant_id = $1 AND org = $2 AND id = $3 AND status = 'published'",
        )
        .bind(ctx.tenant_id())
        .bind(ctx.org())
        .bind(id)
        .fetch_optional(&self.db)
        .await?;
        let (publisher, snapshot) = found.ok_or(StorageError::NotFound)?;
        if publisher != ctx.principal().id
            && !self
                .is_org_admin(ctx, Consistency::HigherConsistency)
                .await?
        {
            self.audit
                .record(
                    ctx,
                    AuditEntry {
                        action: AuditAction::StoreTemplateWithdraw,
                        object_type: "file",
                        object_id: &snapshot.to_string(),
                        decision: Decision::Deny,
                        trace_id,
                        metadata: json!({ "template_id": id }),
                    },
                )
                .await?;
            return Err(StorageError::Forbidden);
        }
        let mut tx = self.db.begin().await?;
        let done = sqlx::query(
            "UPDATE store_template SET status = 'withdrawn', withdrawn_by = $4, withdrawn_at = now() \
             WHERE tenant_id = $1 AND org = $2 AND id = $3 AND status = 'published'",
        )
        .bind(ctx.tenant_id())
        .bind(ctx.org())
        .bind(id)
        .bind(&ctx.principal().id)
        .execute(&mut *tx)
        .await?;
        if done.rows_affected() == 0 {
            return Err(StorageError::NotFound);
        }
        audit::record_on(
            &mut tx,
            ctx,
            AuditEntry {
                action: AuditAction::StoreTemplateWithdraw,
                object_type: "file",
                object_id: &snapshot.to_string(),
                decision: Decision::Allow,
                trace_id,
                metadata: json!({ "template_id": id, "publisher": publisher }),
            },
            Chain::Yes,
        )
        .await?;
        tx.commit().await?;
        self.withdraw_org_snapshot(ctx, snapshot, trace_id).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kind_comes_from_the_office_extension() {
        assert_eq!(
            OrgTemplateKind::from_file_name("週報.DOCX"),
            Some(OrgTemplateKind::Document)
        );
        assert_eq!(
            OrgTemplateKind::from_file_name("予算.xlsx"),
            Some(OrgTemplateKind::Spreadsheet)
        );
        assert_eq!(
            OrgTemplateKind::from_file_name("提案.pptx"),
            Some(OrgTemplateKind::Presentation)
        );
        assert_eq!(OrgTemplateKind::from_file_name("メモ.md"), None);
        // 編集画面で開けないひな形の形式（.dotx など）は受け付けない（作ったファイルを開けないため）。
        assert_eq!(OrgTemplateKind::from_file_name("ひな形.dotx"), None);
        assert_eq!(OrgTemplateKind::from_file_name("docx"), None);
        for k in [
            OrgTemplateKind::Document,
            OrgTemplateKind::Spreadsheet,
            OrgTemplateKind::Presentation,
        ] {
            assert_eq!(OrgTemplateKind::parse(k.as_str()).unwrap(), k);
        }
        assert!(OrgTemplateKind::parse("note").is_err());
    }

    #[test]
    fn draft_is_trimmed_and_bounded() {
        let d = |title: &str, description: &str, preview: &str| OrgTemplateDraft {
            title: title.into(),
            description: description.into(),
            preview_text: preview.into(),
        };
        let ok = checked_draft(&d("  週報  ", " 毎週の ", &"あ".repeat(3000))).unwrap();
        assert_eq!(ok.title, "週報");
        assert_eq!(ok.description, "毎週の");
        assert_eq!(ok.preview_text.chars().count(), MAX_TEMPLATE_PREVIEW);
        assert!(matches!(
            checked_draft(&d(" ", "", "")),
            Err(StorageError::Invalid(_))
        ));
        assert!(checked_draft(&d(&"題".repeat(MAX_TEMPLATE_TITLE), "", "")).is_ok());
        assert!(matches!(
            checked_draft(&d(&"題".repeat(MAX_TEMPLATE_TITLE + 1), "", "")),
            Err(StorageError::Invalid(_))
        ));
        assert!(matches!(
            checked_draft(&d("題", &"説".repeat(MAX_TEMPLATE_DESCRIPTION + 1), "")),
            Err(StorageError::Invalid(_))
        ));
    }

    #[test]
    fn query_needs_every_word_in_title_or_description() {
        let t = OrgTemplate {
            id: Uuid::nil(),
            kind: OrgTemplateKind::Document,
            title: "週報 Template".into(),
            description: "営業部の毎週の報告".into(),
            file_name: "週報.docx".into(),
            size_bytes: 1,
            preview_text: String::new(),
            publisher: "u".into(),
            published_at: Utc::now(),
            mine: false,
            can_withdraw: false,
        };
        assert!(matches_query(&t, ""));
        assert!(matches_query(&t, "週報 営業"));
        assert!(matches_query(&t, "template"));
        assert!(!matches_query(&t, "週報 経理"));
    }
}
