//! `GET /me/notifications` — 本人への知らせ（承認待ち・回答ができた、など）をまとめて返す。
//!
//! - **中身を返さない。** ロック画面に出るので、返すのは種類・件数・開く先の id・日時だけ（docs/shiki-desktop.md §6）。
//!   題名・本文・ファイル名・失敗の理由は、そもそも引かない。
//! - **1 回だけ。** 前に聞いた時点では確定しておらず、今は確定している行だけを返す（[`storage::CommitWindow`]）。
//!   待っている間も行が書き換わるチャットの承認待ちだけは、知らせ済みの指紋を続きの位置に持つ
//!   （[`super::me_notifications_cursor`]）。
//! - **台帳を持たない。** 今ある表から集める。件数は今ある画面と同じ数え方を使う（チャットは `/me/approvals`、
//!   業務の承認は受信箱の件数）。
//! - **認可:** 範囲は `AuthContext` から決め、DB の候補（pre-filter）を、返す前に OpenFGA か data で確かめる
//!   （post-filter）。候補が無ければ聞かない。見えなくなったものは返さず、後で見えるようになっても遡って出さない。

use std::collections::{HashMap, HashSet};

use authz::{AuthContext, Consistency, Relation};
use axum::{
    extract::{Query, State},
    Json,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use storage::{CommitPoint, CommitWindow};
use utoipa::{IntoParams, ToSchema};
use uuid::Uuid;
use workflow_engine::InboxCursor;

use super::approvals_inbox;
use super::me_notifications_cursor::{self as position, approval_mark, Cursor, EventPos};
use crate::{error::ApiError, extract::AuthContextExt, state::AppState};

/// 1 回に読むできごとの候補の数（ページ）。
const PAGE: usize = 100;
/// 見えるできごとが出るまで、1 回の応答で読み進めるページの数の上限。
const MAX_PAGES: usize = 5;
/// 件数の打ち切り（バッジは 99+）。
const COUNT_CAP: u32 = 99;

/// 知らせの種類。**種類はここだけで定義する**（TypeScript の型は OpenAPI から作る）。
///
/// 種類は後から増える。受け取る側は、知らない種類の件数・できごとを読み飛ばすこと。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum NotificationKind {
    /// 会話の中で、本人の承認を待っている。
    ChatApproval,
    /// 業務の承認の受信箱で、本人の判断を待っている。
    WorkflowApproval,
    /// 頼んだ回答ができた。
    AnswerReady,
    /// 頼んだ回答が失敗した（本人が止めたものは含まない）。
    AnswerFailed,
    /// 本人に見えるワークフローの実行が失敗した。
    WorkflowFailed,
    /// ミニアプリからの通知が届いた（件数だけ・開く先は無い）。
    AppNotification,
}

/// 開く先の種類。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum NotificationTargetType {
    /// 会話（`id` = 会話・`run_id` = 回答の生成）。
    Thread,
    /// 業務の承認（`id` = 承認）。
    Approval,
    /// ワークフロー（`id` = ワークフロー・`run_id` = 実行）。
    Workflow,
}

/// 開く先（種類と id だけ）。開くときに、画面の側の API が改めて認可を確かめる。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct NotificationTarget {
    #[serde(rename = "type")]
    pub target_type: NotificationTargetType,
    pub id: Uuid,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub run_id: Option<Uuid>,
}

/// 待っているものの数。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct NotificationCount {
    pub kind: NotificationKind,
    /// 99 で打ち切り。
    pub count: u32,
    /// 数えきれなかった（`count` より多いかもしれない）。
    pub more: bool,
}

/// できごと 1 件。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct NotificationEvent {
    pub kind: NotificationKind,
    /// 開く先（無い種類もある）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target: Option<NotificationTarget>,
    /// まとめた件数（`app_notification` は届いた数。ほかは 1）。
    pub count: u32,
    /// 起きた日時。承認が再実行で待ち直したときは、その承認が最初に始まった日時のまま。
    pub at: DateTime<Utc>,
}

/// 本人への知らせ。
#[derive(Debug, Serialize, ToSchema)]
pub struct NotificationsResponse {
    /// いま待っているものの数（種類ごと・0 件の種類も載る）。
    pub counts: Vec<NotificationCount>,
    /// 前に聞いた後のできごと。初めて聞いたとき・続きが使えなかったときは空。
    pub events: Vec<NotificationEvent>,
    /// 次に渡す続きの位置（中身を読まずにそのまま渡す）。応答を受け取れなかったときは、前の位置で聞き直せばよい。
    pub cursor: String,
    /// まだ続きがある（`events` が空でも、すぐに `cursor` で聞き直す）。
    pub has_more: bool,
    /// 渡された続きから読めたか。false なら、過去のできごとは返していない（初めて・7 日より古い続きなど）。
    pub resumed: bool,
}

#[derive(Debug, Deserialize, IntoParams)]
pub struct NotificationsQuery {
    /// 前の応答の `cursor`（初めてなら付けない）。
    pub cursor: Option<String>,
}

fn internal(e: impl std::fmt::Display) -> ApiError {
    ApiError::Internal(format!("notifications: {e}"))
}

/// 本人への知らせ（種類・件数・開く先だけ）。1 分に 1 回ほど聞く使い方を想定する。
#[utoipa::path(
    get, path = "/me/notifications",
    params(NotificationsQuery),
    responses(
        (status = 200, description = "待っているものの数と、前に聞いた後のできごと", body = NotificationsResponse),
        (status = 400, description = "続きの位置が読めない（壊れた・別の人の続きなど。付けずに聞き直す）"),
        (status = 401, description = "未認証"),
        (status = 503, description = "認可の確認ができない（続きは進まない・同じ位置で聞き直す）"),
    ),
    security(("session" = [])),
)]
pub async fn list_notifications(
    State(state): State<AppState>,
    AuthContextExt(ctx): AuthContextExt,
    Query(q): Query<NotificationsQuery>,
) -> Result<Json<NotificationsResponse>, ApiError> {
    let given = match q.cursor.as_deref() {
        None | Some("") => None,
        Some(c) => Some(position::open(&state.data, &ctx, c)?),
    };
    // 範囲の終わりを先に決める。この後に確定した行は、次に聞いたときの範囲に入る。
    let now = state.db.commit_point().await.map_err(internal)?;
    let given = given.filter(|c| c.usable(&now));
    let resumed = given.is_some();
    let mut cursor = given.unwrap_or_else(|| Cursor::start(now.clone()));

    let mut events = Vec::new();
    let chat_approvals = chat_approvals(&state, &ctx, &mut cursor, resumed, &mut events).await?;
    let roles = approvals_inbox::my_roles(&state, &ctx, None).await?;
    let inbox = approvals_inbox::count_for(&state, &ctx, &roles).await?;
    let mut has_more = false;
    if resumed {
        // 見えない候補だけのページは、呼び出し側へ返さずに読み進める（空の応答の回数から、見えないものの数を
        // 細かく推せないように・往復も減らす）。1 回に読む量には上限を置く。
        for _ in 0..MAX_PAGES {
            has_more =
                finished_events(&state, &ctx, &roles, &mut cursor, &now, &mut events).await?;
            if !has_more || !events.is_empty() {
                break;
            }
        }
    }
    Ok(Json(NotificationsResponse {
        counts: vec![
            chat_approvals,
            NotificationCount {
                kind: NotificationKind::WorkflowApproval,
                count: inbox.count,
                more: inbox.more,
            },
        ],
        events,
        cursor: position::seal(&state.data, &ctx, &cursor)?,
        has_more,
        resumed,
    }))
}

/// チャットの承認待ちの件数と、まだ知らせていないもの。初めて聞いたときは、いま待っているものを知らせ済みにする。
async fn chat_approvals(
    state: &AppState,
    ctx: &AuthContext,
    cursor: &mut Cursor,
    resumed: bool,
    events: &mut Vec<NotificationEvent>,
) -> Result<NotificationCount, ApiError> {
    // chat 無効の構成では、チャットの知らせは無い（ほかの種類は返す）。
    let pending = match &state.chat {
        Some(chat) => chat.pending_approval_keys(ctx).await?,
        None => Vec::new(),
    };
    let mut marks = Vec::new();
    let mut count = 0u32;
    // 候補は新しい順なので、できごとは古い順に直して足す。
    for p in pending.iter().rev() {
        let mark = approval_mark(p.run_id, &p.tool_call_id);
        count += u32::from(p.allowed);
        if resumed && p.allowed && !cursor.has_seen(&mark) {
            events.push(NotificationEvent {
                kind: NotificationKind::ChatApproval,
                target: Some(NotificationTarget {
                    target_type: NotificationTargetType::Thread,
                    id: p.thread_id,
                    run_id: Some(p.run_id),
                }),
                count: 1,
                at: p.requested_at,
            });
        }
        marks.push(mark);
    }
    // 覚えるのは新しい順（溢れたら古いものから落とす）。
    marks.reverse();
    cursor.remember(marks);
    Ok(NotificationCount {
        kind: NotificationKind::ChatApproval,
        count: count.min(COUNT_CAP),
        // 候補の上限で切れたら、数えた分より多いかもしれない。
        more: pending.len() >= usize::try_from(chat::PENDING_CANDIDATES).unwrap_or(usize::MAX),
    })
}

/// できごとの候補（まだ認可を確かめていない）。
struct Candidate {
    pos: EventPos,
    kind: NotificationKind,
    target: NotificationTarget,
}

/// 同じ時刻のときの種類の順番（続きの位置に載るので、値を変えない）。
const RANK_ANSWER: u8 = 0;
const RANK_APPROVAL: u8 = 1;
const RANK_WORKFLOW: u8 = 2;

/// 範囲の中で確定したできごとを 1 ページ足し、続きの位置を進める。まだ残っていれば true。
///
/// 位置は候補の数で進める（見えないものが続いても止まらない）。
async fn finished_events(
    state: &AppState,
    ctx: &AuthContext,
    roles: &[String],
    cursor: &mut Cursor,
    now: &CommitPoint,
    events: &mut Vec<NotificationEvent>,
) -> Result<bool, ApiError> {
    let (upto, pos) = match cursor.page.take() {
        Some((upto, pos)) => (upto, Some(pos)),
        None => (now.clone(), None),
    };
    let window = CommitWindow::between(&cursor.after, &upto);
    // まとめて 1 件にする種類は、最初のページだけに載せる。
    if pos.is_none() {
        events.extend(app_notifications(state, ctx, &window).await?);
    }
    let mut found = answers(state, ctx, &window, pos).await?;
    let (approvals, approval_keys) = approvals(state, ctx, roles, &window, pos).await?;
    found.extend(approvals);
    found.extend(workflow_failures(state, ctx, &window, pos).await?);
    found.sort_by_key(|c| c.pos);
    let more = found.len() > PAGE;
    found.truncate(PAGE);
    match found.last() {
        Some(last) if more => cursor.page = Some((upto, last.pos)),
        _ => cursor.after = upto,
    }

    // post-filter: このページに載る分だけを確かめる（1 回に聞く数は、どの種類もページの件数まで）。
    let of = |t: NotificationTargetType| {
        let ids: HashSet<Uuid> = found
            .iter()
            .filter(|c| c.target.target_type == t)
            .map(|c| c.target.id)
            .collect();
        ids
    };
    let threads: Vec<Uuid> = of(NotificationTargetType::Thread).into_iter().collect();
    let seen_threads: HashMap<Uuid, bool> = match &state.chat {
        Some(chat) if !threads.is_empty() => {
            let ok = chat.viewable_threads(ctx, &threads).await?;
            threads.into_iter().zip(ok).collect()
        }
        _ => HashMap::new(),
    };
    let workflows: Vec<Uuid> = of(NotificationTargetType::Workflow).into_iter().collect();
    let seen_workflows = readable_workflows(state, ctx, workflows).await?;
    let wanted = of(NotificationTargetType::Approval);
    let keys: Vec<_> = approval_keys
        .into_iter()
        .filter(|k| wanted.contains(&k.approval_id))
        .collect();
    let seen_approvals = approvals_inbox::visible_approvals(state, ctx, &keys).await?;
    events.extend(
        found
            .into_iter()
            .filter(|c| match c.target.target_type {
                NotificationTargetType::Thread => {
                    seen_threads.get(&c.target.id).copied().unwrap_or(false)
                }
                NotificationTargetType::Approval => seen_approvals.contains(&c.target.id),
                NotificationTargetType::Workflow => seen_workflows.contains(&c.target.id),
            })
            .map(|c| NotificationEvent {
                kind: c.kind,
                target: Some(c.target),
                count: 1,
                at: c.pos.at,
            }),
    );
    Ok(more)
}

/// 候補を引く数（ページより 1 件多く引き、残りがあるかを見る）。
fn fetch_limit() -> i64 {
    PAGE as i64 + 1
}

/// 終わった回答。
async fn answers(
    state: &AppState,
    ctx: &AuthContext,
    window: &CommitWindow,
    pos: Option<EventPos>,
) -> Result<Vec<Candidate>, ApiError> {
    let Some(chat) = &state.chat else {
        return Ok(Vec::new());
    };
    let after = pos.map(|p| p.for_rank(RANK_ANSWER));
    let rows = chat
        .finished_answers(ctx, window, after, fetch_limit())
        .await?;
    Ok(rows
        .into_iter()
        .map(|r| Candidate {
            pos: EventPos {
                at: r.at,
                rank: RANK_ANSWER,
                id: r.run_id,
            },
            kind: if r.failed {
                NotificationKind::AnswerFailed
            } else {
                NotificationKind::AnswerReady
            },
            target: NotificationTarget {
                target_type: NotificationTargetType::Thread,
                id: r.thread_id,
                run_id: Some(r.run_id),
            },
        })
        .collect())
}

/// 本人か所属ロール宛てに始まった業務の承認（と、行が見えるかを確かめる材料）。
async fn approvals(
    state: &AppState,
    ctx: &AuthContext,
    roles: &[String],
    window: &CommitWindow,
    pos: Option<EventPos>,
) -> Result<(Vec<Candidate>, Vec<workflow_engine::ApprovalKey>), ApiError> {
    let after = pos
        .map(|p| p.for_rank(RANK_APPROVAL))
        .map(|(created_at, approval_id)| InboxCursor {
            created_at,
            approval_id,
        });
    let keys = state
        .workflow_approvals
        .arrived_keys(ctx, roles, window, after, fetch_limit())
        .await
        .map_err(internal)?;
    let candidates = keys
        .iter()
        .map(|k| Candidate {
            pos: EventPos {
                at: k.created_at,
                rank: RANK_APPROVAL,
                id: k.approval_id,
            },
            kind: NotificationKind::WorkflowApproval,
            target: NotificationTarget {
                target_type: NotificationTargetType::Approval,
                id: k.approval_id,
                run_id: None,
            },
        })
        .collect();
    Ok((candidates, keys))
}

/// 組織のワークフローの実行の失敗（全員の分が候補になる。見えるかは [`readable_workflows`] で確かめる）。
async fn workflow_failures(
    state: &AppState,
    ctx: &AuthContext,
    window: &CommitWindow,
    pos: Option<EventPos>,
) -> Result<Vec<Candidate>, ApiError> {
    let after = pos.map(|p| p.for_rank(RANK_WORKFLOW));
    let rows = state
        .workflow_summaries
        .failures_in(ctx, window, after, fetch_limit())
        .await
        .map_err(internal)?;
    Ok(rows
        .into_iter()
        .map(|r| Candidate {
            pos: EventPos {
                at: r.failed_at,
                rank: RANK_WORKFLOW,
                id: r.run_id,
            },
            kind: NotificationKind::WorkflowFailed,
            target: NotificationTarget {
                target_type: NotificationTargetType::Workflow,
                id: r.workflow_id,
                run_id: Some(r.run_id),
            },
        })
        .collect())
}

/// 本人がいま見られるワークフロー（無ければ OpenFGA に聞かない）。
async fn readable_workflows(
    state: &AppState,
    ctx: &AuthContext,
    ids: Vec<Uuid>,
) -> Result<HashSet<Uuid>, ApiError> {
    let objects: Vec<_> = ids
        .iter()
        .map(|id| ctx.ns().artifact(&id.to_string()))
        .collect();
    let allowed = authz::visible::holds_any(
        state.authz.as_ref(),
        &ctx.subject(),
        &[Relation::Viewer],
        &objects,
        Consistency::HigherConsistency,
    )
    .await
    .map_err(|e| ApiError::ServiceUnavailable(format!("authz: {e}")))?;
    Ok(ids
        .into_iter()
        .zip(allowed)
        .filter_map(|(id, ok)| ok.then_some(id))
        .collect())
}

/// ミニアプリからの通知（範囲の中の分を 1 件にまとめる）。
async fn app_notifications(
    state: &AppState,
    ctx: &AuthContext,
    window: &CommitWindow,
) -> Result<Option<NotificationEvent>, ApiError> {
    let (n, last) = state
        .installs
        .notifications()
        .arrived(ctx, window)
        .await
        .map_err(internal)?;
    Ok(last.map(|at| NotificationEvent {
        kind: NotificationKind::AppNotification,
        target: None,
        count: u32::try_from(n).unwrap_or(u32::MAX),
        at,
    }))
}
