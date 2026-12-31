//! `GET /me/notifications` — 自分あての通知の材料を 1 回の取得で返す。
//!
//! - 応答は見出しだけで、会話・申請・実行の内容に当たる列は SELECT に入れない（docs/shiki-desktop.md §6 の通知の節）。
//! - 差分は DB のスナップショットで取る。前回の取得では未確定、今回は確定済みの行だけが対象になる
//!   （[`storage::CommitWindow`]）。取得のたびに更新される行（待機中の run など）は、出来事と同じ Tx で 1 度だけ書いた
//!   値か、追記専用の行を起点にする。
//! - 件数は既存の API と同じ条件で数える（チャットは `/me/approvals`、業務の承認は `/approvals/count`）。
//! - 認可は二段。`AuthContext` で絞った DB の候補を、応答に載せる前に OpenFGA か data で確かめる。候補が無ければ
//!   問い合わせない。落ちた候補の存在は、件数・`has_more`・`cursor` のどれにも表さない。

use std::collections::HashSet;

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
use super::me_notifications_cursor::{self as position, Cursor, EventPos};
use crate::{error::ApiError, extract::AuthContextExt, state::AppState};

/// 候補を読む単位で、1 回の応答に載せる出来事の上限。
const PAGE: usize = 100;
/// 1 回の応答で読む候補の単位の数の上限。
const MAX_PAGES: usize = 5;
/// 件数の打ち切り（バッジは 99+）。
const COUNT_CAP: u32 = 99;

/// 通知の種別。Web・端末の型は OpenAPI から生成するので、追加はこの enum だけで行う。
///
/// 値は今後増える。クライアントは未知の値の要素を捨てて続行すること。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum NotificationKind {
    /// チャットの run が、起案者の承認で止まっている。
    ChatApproval,
    /// 承認の受信箱（`/approvals`）に判断できる項目がある。
    WorkflowApproval,
    /// 自分の発話への生成が完了した。
    AnswerReady,
    /// 自分の発話への生成が失敗した（停止の要求があった run は除く）。
    AnswerFailed,
    /// 自分が所有するワークフローの run（予定・イベントでの起動を含む）か、自分が起動した run が失敗した。共有された
    /// だけのワークフローの、ほかの起動の失敗は含めない。
    WorkflowFailed,
    /// ミニアプリの `notify.send` を受け取った（`count` に集約し、`target` は付かない）。
    AppNotification,
}

/// リンク先の種別。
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

/// リンク先の識別子。表示する内容は、遷移先の API が認可したうえで返す。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct NotificationTarget {
    #[serde(rename = "type")]
    pub target_type: NotificationTargetType,
    pub id: Uuid,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub run_id: Option<Uuid>,
}

/// 未処理の件数。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct NotificationCount {
    pub kind: NotificationKind,
    /// 少なくともこの数がある（99 で打ち切り）。業務の承認は、受信箱（`/approvals/count`）と同じく新しい側から
    /// 決まった量だけを調べるので、古いものを数えていないことがある。0 を「未処理なし」と断定しないこと。
    pub count: u32,
    /// 99 件を超えている。
    pub more: bool,
}

/// 出来事 1 件。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct NotificationEvent {
    pub kind: NotificationKind,
    /// リンク先（種別によっては無い）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target: Option<NotificationTarget>,
    /// まとめた件数（`app_notification` は届いた数。ほかは 1）。
    pub count: u32,
    /// 起きた日時（業務の承認は、その回の待ち始め）。
    pub at: DateTime<Utc>,
}

/// `GET /me/notifications` の応答。
#[derive(Debug, Serialize, ToSchema)]
pub struct NotificationsResponse {
    /// 未処理の件数（種別ごと・0 件でも要素を返す）。
    pub counts: Vec<NotificationCount>,
    /// `cursor` より後に確定した出来事。`resumed` が false なら空。
    pub events: Vec<NotificationEvent>,
    /// 次の取得に渡す不透明な値。応答を受け損ねたら、前の値で再取得できる。
    pub cursor: String,
    /// この応答に載せきれなかった（待たずに `cursor` で再取得する）。
    pub has_more: bool,
    /// 渡された `cursor` から差分を取れたか。初回・7 日より前の `cursor` では false。
    pub resumed: bool,
}

#[derive(Debug, Deserialize, IntoParams)]
pub struct NotificationsQuery {
    /// 直前の応答の `cursor`（初回は省く）。
    pub cursor: Option<String>,
}

fn internal(e: impl std::fmt::Display) -> ApiError {
    ApiError::Internal(format!("notifications: {e}"))
}

/// 自分あての通知の差分と未処理の件数。クライアントが定期的に取得する。
#[utoipa::path(
    get, path = "/me/notifications",
    params(NotificationsQuery),
    responses(
        (status = 200, description = "未処理の件数と、`cursor` より後の出来事", body = NotificationsResponse),
        (status = 400, description = "`cursor` を復号できない（破損・他の利用者のもの。省いて再取得する）"),
        (status = 401, description = "未認証"),
        (status = 503, description = "認可を確認できない（同じ `cursor` で再取得できる）"),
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

    let roles = approvals_inbox::my_roles(&state, &ctx, None).await?;
    let inbox = approvals_inbox::count_for(&state, &ctx, &roles, data_error).await?;
    let counts = vec![
        chat_approval_count(&state, &ctx).await?,
        NotificationCount {
            kind: NotificationKind::WorkflowApproval,
            count: inbox.count,
            // 読めない承認が多くて数えるのをやめたこと（`truncated`）は表に出さない。
            more: inbox.over_cap,
        },
    ];
    // 載せる出来事が上限より 1 件多く見つかるか、今の時点まで読み切るか、読む上限に届くまで進める。`has_more` は
    // 載せきれない出来事が実際にあるときだけ立てる。読む上限で止まったときは立てず、読んだ位置だけを `cursor` に
    // 残す（次の取得で続きを読む）。落ちた候補の有無や数を、空の応答や `has_more` で外に出さないため。
    let mut found: Vec<Found> = Vec::new();
    if resumed {
        for _ in 0..MAX_PAGES {
            if cursor.caught_up(&now) {
                // 照会は省いても、時刻は今に進める（7 日の期限を、取得しているのに迎えないように）。
                cursor = Cursor::start(now.clone());
                break;
            }
            if found.len() > PAGE {
                break;
            }
            read_page(&state, &ctx, &roles, &mut cursor, &now, &mut found).await?;
        }
    }
    let has_more = found.len() > PAGE;
    if has_more {
        found.truncate(PAGE);
        if let Some(last) = found.last() {
            cursor = last.place.clone();
        }
    }
    let events = found.into_iter().map(|f| f.event).collect();
    Ok(Json(NotificationsResponse {
        counts,
        events,
        cursor: position::seal(&state.data, &ctx, &cursor, &now)?,
        has_more,
        resumed,
    }))
}

/// data の誤りの写し方。認可の基盤に聞けないときは、再取得で直るので 503 にする。
fn data_error(e: data::DataError) -> ApiError {
    match e {
        data::DataError::AuthzUnavailable(m) => ApiError::ServiceUnavailable(m),
        e => e.into(),
    }
}

/// 承認できるチャットの run の数。
async fn chat_approval_count(
    state: &AppState,
    ctx: &AuthContext,
) -> Result<NotificationCount, ApiError> {
    // chat 無効の構成でも、ほかの種別は返す。
    let n = match &state.chat {
        Some(chat) => chat.count_pending_approvals(ctx).await?,
        None => 0,
    };
    let count = u32::try_from(n).unwrap_or(u32::MAX);
    Ok(NotificationCount {
        kind: NotificationKind::ChatApproval,
        count: count.min(COUNT_CAP),
        more: count > COUNT_CAP,
    })
}

/// 認可を通った出来事と、その直後の位置（ここで応答を区切ったときの `cursor`）。
struct Found {
    event: NotificationEvent,
    place: Cursor,
}

/// 出来事の候補（認可の前）。
struct Candidate {
    pos: EventPos,
    kind: NotificationKind,
    target: NotificationTarget,
}

/// 同じ時刻の中での種別の並び（`cursor` に入るので値を変えない）。
const RANK_ANSWER: u8 = 0;
const RANK_APPROVAL: u8 = 1;
const RANK_WORKFLOW: u8 = 2;
const RANK_CHAT_APPROVAL: u8 = 3;

/// 候補を 1 ページ読み、認可を通ったものを `out` に足して、`cursor` を候補の分だけ進める。
async fn read_page(
    state: &AppState,
    ctx: &AuthContext,
    roles: &[String],
    cursor: &mut Cursor,
    now: &CommitPoint,
    out: &mut Vec<Found>,
) -> Result<(), ApiError> {
    let (upto, pos) = match cursor.page.take() {
        Some((upto, pos)) => (upto, Some(pos)),
        None => (now.clone(), None),
    };
    let window = CommitWindow::between(&cursor.after, &upto);
    let place = {
        let (after, upto) = (cursor.after.clone(), upto.clone());
        move |pos: EventPos| Cursor {
            after: after.clone(),
            page: Some((upto.clone(), pos)),
        }
    };
    // 集約する種別は、範囲ごとに最初のページで 1 度だけ数える。
    if pos.is_none() {
        out.extend(
            app_notifications(state, ctx, &window)
                .await?
                .map(|event| Found {
                    event,
                    place: place(EventPos::START),
                }),
        );
    }
    let mut found = answers(state, ctx, &window, pos).await?;
    let (approvals, approval_keys) = approvals(state, ctx, roles, &window, pos).await?;
    found.extend(approvals);
    let (failures, started_by_me) = workflow_failures(state, ctx, &window, pos).await?;
    found.extend(failures);
    found.extend(chat_approvals(state, ctx, &window, pos).await?);
    found.sort_by_key(|c| c.pos);
    let more = found.len() > PAGE;
    found.truncate(PAGE);
    match found.last() {
        Some(last) if more => cursor.page = Some((upto, last.pos)),
        _ => cursor.after = upto,
    }

    // post-filter: 問う数は、どの種別もページの候補の数まで。
    let of = |kinds: &[NotificationKind]| -> Vec<Uuid> {
        let ids: HashSet<Uuid> = found
            .iter()
            .filter(|c| kinds.contains(&c.kind))
            .map(|c| c.target.id)
            .collect();
        ids.into_iter().collect()
    };
    let answered = of(&[
        NotificationKind::AnswerReady,
        NotificationKind::AnswerFailed,
    ]);
    let waiting = of(&[NotificationKind::ChatApproval]);
    let (viewable, approvable) = match &state.chat {
        Some(chat) => (
            held(&answered, &chat.viewable_threads(ctx, &answered).await?),
            held(&waiting, &chat.approvable_threads(ctx, &waiting).await?),
        ),
        None => (HashSet::new(), HashSet::new()),
    };
    // 自分が起動した run は、いまも閲覧できれば載せる。それ以外は、いまも所有者のときだけ載せる。
    let failed = |mine: bool| -> Vec<Uuid> {
        let ids: HashSet<Uuid> = found
            .iter()
            .filter(|c| c.kind == NotificationKind::WorkflowFailed)
            .filter(|c| started_by_me.contains(&c.pos.id) == mine)
            .map(|c| c.target.id)
            .collect();
        ids.into_iter().collect()
    };
    let seen_workflows = held_workflows(state, ctx, failed(true), Relation::Viewer).await?;
    let own_workflows = held_workflows(state, ctx, failed(false), Relation::Owner).await?;
    let wanted = of(&[NotificationKind::WorkflowApproval]);
    let keys: Vec<_> = approval_keys
        .into_iter()
        .filter(|k| wanted.contains(&k.approval_id))
        .collect();
    let seen_approvals = approvals_inbox::visible_approvals(state, ctx, &keys)
        .await
        .map_err(data_error)?;
    out.extend(
        found
            .into_iter()
            .filter(|c| match c.kind {
                NotificationKind::ChatApproval => approvable.contains(&c.target.id),
                NotificationKind::AnswerReady | NotificationKind::AnswerFailed => {
                    viewable.contains(&c.target.id)
                }
                NotificationKind::WorkflowApproval => seen_approvals.contains(&c.target.id),
                NotificationKind::WorkflowFailed if started_by_me.contains(&c.pos.id) => {
                    seen_workflows.contains(&c.target.id)
                }
                NotificationKind::WorkflowFailed => own_workflows.contains(&c.target.id),
                // 候補にならない（別に集約する）。
                NotificationKind::AppNotification => false,
            })
            .map(|c| Found {
                event: NotificationEvent {
                    kind: c.kind,
                    target: Some(c.target),
                    count: 1,
                    at: c.pos.at,
                },
                place: place(c.pos),
            }),
    );
    Ok(())
}

/// `allowed` が真の id。
fn held(ids: &[Uuid], allowed: &[bool]) -> HashSet<Uuid> {
    ids.iter()
        .zip(allowed)
        .filter_map(|(id, ok)| ok.then_some(*id))
        .collect()
}

/// 候補を引く数（ページより 1 件多く引き、残りがあるかを見る）。
fn fetch_limit() -> i64 {
    PAGE as i64 + 1
}

/// 承認で止まったチャットの run。
async fn chat_approvals(
    state: &AppState,
    ctx: &AuthContext,
    window: &CommitWindow,
    pos: Option<EventPos>,
) -> Result<Vec<Candidate>, ApiError> {
    let Some(chat) = &state.chat else {
        return Ok(Vec::new());
    };
    let after = pos.map(|p| p.for_rank(RANK_CHAT_APPROVAL));
    let rows = chat
        .arrived_approvals(ctx, window, after, fetch_limit())
        .await?;
    Ok(rows
        .into_iter()
        .map(|r| Candidate {
            pos: EventPos {
                at: r.at,
                rank: RANK_CHAT_APPROVAL,
                id: r.run_id,
            },
            kind: NotificationKind::ChatApproval,
            target: NotificationTarget {
                target_type: NotificationTargetType::Thread,
                id: r.thread_id,
                run_id: Some(r.run_id),
            },
        })
        .collect())
}

/// 完了・失敗した生成。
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

/// 本人のワークフローの run か、本人が起動した run の失敗（と、そのうち本人が起動した run。どの権限を確かめるかが
/// 違う・[`held_workflows`]）。
async fn workflow_failures(
    state: &AppState,
    ctx: &AuthContext,
    window: &CommitWindow,
    pos: Option<EventPos>,
) -> Result<(Vec<Candidate>, HashSet<Uuid>), ApiError> {
    let after = pos.map(|p| p.for_rank(RANK_WORKFLOW));
    let rows = state
        .workflow_summaries
        .failures_in(ctx, window, after, fetch_limit())
        .await
        .map_err(internal)?;
    let started_by_me = rows
        .iter()
        .filter(|r| r.started_by_me)
        .map(|r| r.run_id)
        .collect();
    let candidates = rows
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
        .collect();
    Ok((candidates, started_by_me))
}

/// 本人がいま `relation` を持つワークフロー（無ければ OpenFGA に聞かない）。
async fn held_workflows(
    state: &AppState,
    ctx: &AuthContext,
    ids: Vec<Uuid>,
    relation: Relation,
) -> Result<HashSet<Uuid>, ApiError> {
    let objects: Vec<_> = ids
        .iter()
        .map(|id| ctx.ns().artifact(&id.to_string()))
        .collect();
    let allowed = authz::visible::holds_any(
        state.authz.as_ref(),
        &ctx.subject(),
        &[relation],
        &objects,
        Consistency::HigherConsistency,
    )
    .await
    .map_err(|e| ApiError::ServiceUnavailable(format!("authz: {e}")))?;
    Ok(held(&ids, &allowed))
}

/// ミニアプリの通知（範囲の分を 1 件に集約する）。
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
