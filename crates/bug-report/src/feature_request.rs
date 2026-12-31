//! 会話の中に AI が出す機能の要望のフォーム。AI は下書きを作るだけで、提出は本人の command に限る。
//!
//! 不具合の下書き（[`crate::help_case`]）と違い、本人の未解決の確認を待たない。代わりに、同じ run で
//! ヘルプの検索が成功した記録が DB にあることを条件にする（引用・LLM の引数は証拠にしない）。
use crate::{
    service::{audit, hash, save},
    store, BugReport, BugReportService, BugReportStatus as Status, Category, Error, HelpRun,
    ReportContent,
};
use authz::AuthContext;
use sqlx::PgConnection;
use storage::{
    audit::{AuditAction, Chain},
    db_tenant::begin_tenant_tx,
};
use uuid::Uuid;

/// AI が出しただけの下書きの上限（1 人 24 時間）。本人の下書きの上限とは別に数える。
const OFFERS_PER_DAY: i64 = 20;

/// フォームを出せない理由。AI が次の返し方を選べるように分ける。
#[derive(Debug, thiserror::Error)]
pub enum OfferRefused {
    /// 同じ回答の中で、ヘルプの検索が成功していない。
    #[error("help search is required before a feature request")]
    HelpSearchRequired,
    /// この回答では、もうフォームを出した。
    #[error("a form is already offered in this answer")]
    AlreadyOffered,
    /// 同じ会話で、同じ題の要望を本人が送った、または送らないと決めた。
    #[error("the same request was already settled in this thread")]
    AlreadySettled,
    #[error(transparent)]
    Report(#[from] Error),
}
impl From<sqlx::Error> for OfferRefused {
    fn from(e: sqlx::Error) -> Self {
        Self::Report(e.into())
    }
}

impl BugReportService {
    /// この run で要望の下書きを提示してよければ、この会話で本人が送った・送らないと決めた要望の題を返す。
    ///
    /// 受付が無効、または本文の共有を禁止した組織では道具を渡さない（AI が要望の話を持ち出さないため）。
    pub async fn feature_request_context(
        &self,
        ctx: &AuthContext,
        run: &HelpRun,
    ) -> Result<Vec<String>, Error> {
        self.member(ctx).await?;
        let mut tx = begin_tenant_tx(&self.store.pool, ctx.tenant()).await?;
        accepts_content(&mut tx, ctx).await?;
        let (thread, _) = self.help_run(&mut tx, ctx, run).await?;
        let titles = settled_titles(&mut tx, ctx, thread).await?;
        tx.commit().await?;
        Ok(titles)
    }

    /// 要望の下書きを作り、この run の回答に結び付ける。条件は作る瞬間に確かめ直す。
    pub async fn offer_feature_request(
        &self,
        ctx: &AuthContext,
        run: &HelpRun,
        content: ReportContent,
        trace: &str,
    ) -> Result<BugReport, OfferRefused> {
        if content.category != Category::FeatureRequest || content.symptom.trim().is_empty() {
            return Err(Error::Invalid.into());
        }
        content.validate()?;
        let mut tx = begin_tenant_tx(&self.store.pool, ctx.tenant())
            .await
            .map_err(Error::from)?;
        store::lock(&mut tx, ctx).await?;
        accepts_content(&mut tx, ctx).await?;
        let thread: Uuid = sqlx::query_scalar(
            "SELECT thread_id FROM generation_run WHERE tenant_id=$1 AND org=$2 AND run_id=$3",
        )
        .bind(ctx.tenant_id())
        .bind(ctx.org())
        .bind(run.run_id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(Error::NotFound)?;
        self.thread_viewer(ctx, thread).await?;
        // 会話の削除・finalize と同じ thread → run の順にロックする。
        sqlx::query_scalar::<_, Uuid>("SELECT id FROM thread WHERE tenant_id=$1 AND org=$2 AND id=$3 AND deleted_at IS NULL FOR UPDATE")
            .bind(ctx.tenant_id()).bind(ctx.org()).bind(thread)
            .fetch_optional(&mut *tx).await?.ok_or(Error::NotFound)?;
        self.help_run(&mut tx, ctx, run).await?;
        let searched: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM help_resolution_case WHERE tenant_id=$1 AND org=$2 AND run_id=$3 AND reporter_id=$4 AND fencing_token=$5)")
            .bind(ctx.tenant_id()).bind(ctx.org()).bind(run.run_id).bind(&ctx.principal().id).bind(run.fencing)
            .fetch_one(&mut *tx).await?;
        if !searched {
            return Err(OfferRefused::HelpSearchRequired);
        }
        let title_hash = hash(&serde_json::json!(content.title.trim()));
        let offered: Option<(Uuid, i64, bool)> = sqlx::query_as("SELECT report_id,fencing_token,accepted_at IS NOT NULL FROM feature_request_offer WHERE tenant_id=$1 AND org=$2 AND run_id=$3 AND reporter_id=$4")
            .bind(ctx.tenant_id()).bind(ctx.org()).bind(run.run_id).bind(&ctx.principal().id)
            .fetch_optional(&mut *tx).await?;
        if let Some((id, fencing, accepted)) = offered {
            let mut report = store::report(&mut tx, ctx, id).await?;
            if report.content == content {
                return Ok(report);
            }
            if fencing == run.fencing {
                return Err(OfferRefused::AlreadyOffered);
            }
            // 途中で落ちた試行のやり直し。前の試行の下書きを使い回し、本人が触っていなければ新しい要約に替える。
            if !accepted && report.status == Status::Draft {
                report.content = content;
                save(&mut tx, ctx, &mut report).await?;
                audit(
                    &mut tx,
                    ctx,
                    AuditAction::BugReportDraftUpdate,
                    &id.to_string(),
                    trace,
                    serde_json::json!({"rev":report.rev}),
                    Chain::Yes,
                )
                .await?;
                sqlx::query("UPDATE feature_request_offer SET fencing_token=$4,title_hash=$5 WHERE tenant_id=$1 AND org=$2 AND run_id=$3")
                    .bind(ctx.tenant_id()).bind(ctx.org()).bind(run.run_id).bind(run.fencing).bind(&title_hash).execute(&mut *tx).await?;
                tx.commit().await?;
            }
            return Ok(report);
        }
        let settled: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM feature_request_offer o JOIN bug_report r ON r.tenant_id=$1 AND r.org=$2 AND r.id=o.report_id WHERE o.tenant_id=$1 AND o.org=$2 AND o.thread_id=$3 AND o.reporter_id=$4 AND r.status<>'draft' AND (o.title_hash=$5 OR btrim(r.snapshot->'content'->>'title')=$6))")
            .bind(ctx.tenant_id()).bind(ctx.org()).bind(thread).bind(&ctx.principal().id).bind(&title_hash).bind(content.title.trim())
            .fetch_one(&mut *tx).await?;
        if settled {
            return Err(OfferRefused::AlreadySettled);
        }
        let today: i64 = sqlx::query_scalar("SELECT count(*) FROM feature_request_offer WHERE tenant_id=$1 AND org=$2 AND reporter_id=$3 AND created_at > now() - interval '1 day'")
            .bind(ctx.tenant_id()).bind(ctx.org()).bind(&ctx.principal().id).fetch_one(&mut *tx).await?;
        if today >= OFFERS_PER_DAY {
            return Err(Error::RateLimited.into());
        }
        let report = self.insert_draft(&mut tx, ctx, content, trace).await?;
        sqlx::query("INSERT INTO feature_request_offer (tenant_id,org,run_id,report_id,reporter_id,thread_id,fencing_token,title_hash) VALUES ($1,$2,$3,$4,$5,$6,$7,$8)")
            .bind(ctx.tenant_id()).bind(ctx.org()).bind(run.run_id).bind(report.id).bind(&ctx.principal().id).bind(thread).bind(run.fencing).bind(&title_hash)
            .execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(report)
    }
}

async fn accepts_content(conn: &mut PgConnection, ctx: &AuthContext) -> Result<(), Error> {
    let policy = store::policy(conn, ctx).await?;
    if !policy.enabled {
        return Err(Error::Disabled);
    }
    if !policy.allow_content_sharing {
        return Err(Error::ContentSharingDisabled);
    }
    Ok(())
}

/// この会話で本人が送った、または送らないと決めた要望の題（新しい順に 10 件・AI への説明用）。
/// 出し直しの照合は、提示の側で全件に行う。
async fn settled_titles(
    conn: &mut PgConnection,
    ctx: &AuthContext,
    thread: Uuid,
) -> Result<Vec<String>, Error> {
    Ok(sqlx::query_scalar("SELECT r.snapshot->'content'->>'title' FROM feature_request_offer o JOIN bug_report r ON r.tenant_id=$1 AND r.org=$2 AND r.id=o.report_id WHERE o.tenant_id=$1 AND o.org=$2 AND o.thread_id=$3 AND o.reporter_id=$4 AND r.status<>'draft' AND r.body_purged_at IS NULL ORDER BY o.created_at DESC LIMIT 10")
        .bind(ctx.tenant_id()).bind(ctx.org()).bind(thread).bind(&ctx.principal().id)
        .fetch_all(conn).await?)
}

/// 本人の下書きの上限を確かめる。AI が出しただけの下書きは、本人が保存か提出をするまで数えない。
pub(crate) async fn check_draft_limit(
    conn: &mut PgConnection,
    ctx: &AuthContext,
) -> Result<(), Error> {
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM bug_report r LEFT JOIN feature_request_offer o ON o.tenant_id=$1 AND o.org=$2 AND o.report_id=r.id WHERE r.tenant_id=$1 AND r.org=$2 AND r.reporter_id=$3 AND ((o.report_id IS NULL AND r.created_at > now() - interval '1 day') OR o.accepted_at > now() - interval '1 day')")
        .bind(ctx.tenant_id()).bind(ctx.org()).bind(&ctx.principal().id).fetch_one(conn).await?;
    if count >= 20 {
        return Err(Error::RateLimited);
    }
    Ok(())
}

/// AI が出した下書きを本人が初めて保存・提出したとき、本人の下書きとして数え始める。
pub(crate) async fn accept_offer(
    conn: &mut PgConnection,
    ctx: &AuthContext,
    report: Uuid,
) -> Result<(), Error> {
    let untouched: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM feature_request_offer WHERE tenant_id=$1 AND org=$2 AND report_id=$3 AND accepted_at IS NULL)")
        .bind(ctx.tenant_id()).bind(ctx.org()).bind(report).fetch_one(&mut *conn).await?;
    if !untouched {
        return Ok(());
    }
    check_draft_limit(conn, ctx).await?;
    sqlx::query("UPDATE feature_request_offer SET accepted_at=now() WHERE tenant_id=$1 AND org=$2 AND report_id=$3 AND accepted_at IS NULL")
        .bind(ctx.tenant_id()).bind(ctx.org()).bind(report).execute(conn).await?;
    Ok(())
}
