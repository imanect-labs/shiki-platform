//! `ChatStore`: スレッド共有（ReBAC タプル付与/剥奪・一覧）と自律ワークスペースの権限伝播（Task 3.7 / 5.6(a)）。
//! 会話に話した人のほかの相手がいるかの判定（[`ChatStore::thread_audience`]・PIT-84・D-214）もここに置く。
//!
//! `threads.rs`（thread CRUD）から共有系を分離。struct/フィールド/自由関数は `use super::*` で総取りする。

#[allow(clippy::wildcard_imports)]
use super::*;
use storage::audit::AuditAction;

use authz::{AuthContext, AuthzError, ReadTupleKey, Relation};
use futures::{future::BoxFuture, FutureExt as _};
use storage::model::ShareTarget;
use storage::tuple_commit::run_to_end;
use storage::{ShareChange, ShareSession, ShareStep, StorageError};
use uuid::Uuid;

use crate::model::ThreadRole;

/// 会話を、話した人のほかに読める人がいるか（[`ChatStore::thread_audience`]）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ThreadAudience {
    /// スレッドの直接のタプルが 1 本以上あって、どれも話した人の owner・editor・commenter・viewer。
    SpeakerOnly,
    /// ほかの人かロールのタプルがある・タプルが無い・解釈できないタプルがある・読めなかった（fail-closed）。
    Shared,
}

impl ThreadAudience {
    /// 相手がいる（か、いないと確かめられなかった）。
    pub(crate) fn is_shared(self) -> bool {
        self == ThreadAudience::Shared
    }
}

/// スレッドの直接のタプルから相手の有無を決める（`me` は話した人の subject・`user:<tenant>|<id>`）。
///
/// [`ThreadAudience::SpeakerOnly`] は、タプルが 1 本以上あって、どれも主体が `me` で relation が thread の 4 つ
/// （owner・editor・commenter・viewer）のどれかのときだけ。ほかは全部 [`ThreadAudience::Shared`] にする。
/// - 空: 本物の会話には必ず owner のタプルがある（create_thread は書けなければ行を消して補償する）ので、異常として相手が
///   いる側に倒す。
/// - 持ち主でない話し手から見た owner も相手として数える。
/// - `role#member` は、話した人だけのロールでも数える（所属はスレッドの外で増減する）。
/// - 解釈できない主体と、知らない relation も数える。
pub(crate) fn audience_of(tuples: &[ReadTupleKey], me: &str) -> ThreadAudience {
    let only_me = !tuples.is_empty()
        && tuples.iter().all(|t| {
            t.user == me
                && matches!(
                    Relation::parse(&t.relation),
                    Some(
                        Relation::Owner | Relation::Editor | Relation::Commenter | Relation::Viewer
                    )
                )
        });
    if only_me {
        ThreadAudience::SpeakerOnly
    } else {
        ThreadAudience::Shared
    }
}

/// 読み取りの結果から相手の有無を決める（読めなければ [`ThreadAudience::Shared`]・fail-closed）。
pub(crate) fn audience_or_shared(
    read: Result<Vec<ReadTupleKey>, AuthzError>,
    me: &str,
) -> ThreadAudience {
    match read {
        Ok(tuples) => audience_of(&tuples, me),
        Err(_) => ThreadAudience::Shared,
    }
}

/// 共有の区間の誤り。種別だけを残す（OpenFGA の応答本文や DB の文言をログへ流さない・docs/design.md §4.9）。
#[allow(clippy::needless_pass_by_value)]
fn map_share(e: StorageError) -> ChatError {
    match e {
        StorageError::Busy => ChatError::Unavailable("share: busy".into()),
        e => ChatError::Internal(format!("share: {}", e.kind())),
    }
}

/// 共有の区間で、消えていない会話の作業フォルダを引く。会話が消えていれば `NotFound`、フォルダが無ければ `None`。
///
/// ロックを取った後に確かめる（待つ間に会話が削除されることがある）。
async fn live_workspace(
    session: &mut ShareSession,
    ctx: &AuthContext,
    thread_id: Uuid,
) -> Result<Option<Uuid>, ChatError> {
    let mut tx = session.tenant_tx().await.map_err(map_share)?;
    // org-sql: allow(会話の認可は OpenFGA のタプルで決め、org では絞らない。require_thread と同じ範囲で生存を見る)
    let folder: Option<Option<Uuid>> = sqlx::query_scalar(
        "SELECT workspace_folder_id FROM thread \
         WHERE id = $1 AND tenant_id = $2 AND deleted_at IS NULL",
    )
    .bind(thread_id)
    .bind(ctx.tenant_id())
    .fetch_optional(&mut *tx)
    .await
    .map_err(|e| map_share(e.into()))?;
    tx.commit().await.map_err(|e| map_share(e.into()))?;
    folder.ok_or(ChatError::NotFound)
}

impl ChatStore {
    /// 会話（スレッド）に、話した人（`ctx` の主体）のほかに読める人がいるか（PIT-84・D-214）。
    ///
    /// スレッドに直接書いたタプルを全部読み、[`audience_of`] で決める。thread 型は owner・editor・commenter・viewer の
    /// 直接の relation だけを持ち、主体は user か `role#member` で、親も組織も持たない（共有リンクの付与も無い）ので、
    /// 直接のタプルで相手を数え尽くせる。relation は問わずに数える（閲覧だけの相手も相手）。
    ///
    /// - 読めなければ warn を残して [`ThreadAudience::Shared`] を返す。fail-closed を口の中に閉じ、呼び手が誤りを
    ///   「相手がいない」側に倒せないようにする。
    /// - 監査は書かない（判定のために読むだけで、何も変えず、中身も返さない）。
    /// - [`Self::list_thread_shares`] は使わない。Owner を要求するので持ち主でない editor が話すと deny の監査を残して
    ///   断られ、呼ぶたびに一覧の監査を書くため。
    pub(crate) async fn thread_audience(
        &self,
        ctx: &AuthContext,
        thread_id: Uuid,
    ) -> ThreadAudience {
        let read = self
            .authz
            .read_tuples(&ctx.ns().thread(&thread_id.to_string()), None)
            .await;
        if let Err(e) = &read {
            tracing::warn!(%thread_id, error = %e, "会話の共有の相手を読めないので、相手がいるものとして扱う");
        }
        audience_or_shared(read, ctx.subject().as_str())
    }
}

impl ChatStore {
    /// 会話の共有を変える区間を走らせる。`body` には作業フォルダ（無ければ `None`）を渡す。
    ///
    /// 会話の共有・解除・削除と、作業フォルダへの自動の付与を、会話ごとに 1 つずつにする。同じフォルダのドライブの共有も
    /// 待たせる。呼ぶ側のフューチャが捨てられても最後まで走る。会話が消えていれば `NotFound`。
    pub(super) async fn in_share_session<T, F>(
        &self,
        ctx: &AuthContext,
        thread_id: Uuid,
        body: F,
    ) -> Result<T, ChatError>
    where
        T: Send + 'static,
        F: for<'a> FnOnce(
                &'a AuthContext,
                &'a mut ShareSession,
                Option<Uuid>,
            ) -> BoxFuture<'a, Result<T, ChatError>>
            + Send
            + 'static,
    {
        let store = self.clone();
        let ctx = ctx.clone();
        run_to_end(async move { Ok(store.share_session(&ctx, thread_id, body).await) })
            .await
            .map_err(map_share)?
    }

    async fn share_session<T, F>(
        &self,
        ctx: &AuthContext,
        thread_id: Uuid,
        body: F,
    ) -> Result<T, ChatError>
    where
        F: for<'a> FnOnce(
            &'a AuthContext,
            &'a mut ShareSession,
            Option<Uuid>,
        ) -> BoxFuture<'a, Result<T, ChatError>>,
    {
        let mut folder = self.workspace_folder_id(thread_id, ctx.tenant_id()).await?;
        loop {
            // ロックは会話 → フォルダの順にまとめて取る（会話を持ったままフォルダを待たない）。
            let ids = [Some(thread_id), folder].into_iter().flatten().collect();
            let mut session = ShareSession::begin(&self.db, &self.authz, ctx, ids)
                .await
                .map_err(map_share)?;
            let result = match live_workspace(&mut session, ctx, thread_id).await {
                // 待つ間にフォルダが紐づいた。そのロックも取ってやり直す（紐づけは 1 回だけ）。
                Ok(now) if now != folder => {
                    session.release().await;
                    folder = now;
                    continue;
                }
                Ok(_) => body(ctx, &mut session, folder).await,
                Err(e) => Err(e),
            };
            session.release().await;
            return result;
        }
    }

    /// スレッドを共有する（owner 権限・viewer/commenter/editor）。
    ///
    /// editor 共有時は**自律ワークスペースフォルダにも editor を伝播**する（Task 5.6(a)）。共有相手の
    /// 自律 run がワークスペース（起案者所有の Drive フォルダ）を読み書きできるようにするため。
    pub async fn share_thread(
        &self,
        ctx: &AuthContext,
        thread_id: Uuid,
        target: &ShareTarget,
        role: ThreadRole,
        trace_id: Option<&str>,
    ) -> Result<(), ChatError> {
        self.change_thread_share(ctx, ShareChange::Grant, thread_id, target, role, trace_id)
            .await
    }

    /// 共有を解除する（owner 権限・冪等）。editor なら自律ワークスペースフォルダの editor も即時に外す（残留アクセス
    /// 防止・(a)）。
    pub async fn unshare_thread(
        &self,
        ctx: &AuthContext,
        thread_id: Uuid,
        target: &ShareTarget,
        role: ThreadRole,
        trace_id: Option<&str>,
    ) -> Result<(), ChatError> {
        self.change_thread_share(ctx, ShareChange::Revoke, thread_id, target, role, trace_id)
            .await
    }

    /// 会話と作業フォルダのタプルを付け外しし、フォルダの直接の共有の写しと、それぞれの監査を 1 つの Tx で確定する。
    /// 失敗したら、実際に変えた分だけ戻す（[`ShareSession::apply`]）。
    ///
    /// フォルダは起案者の所有とは限らないので、storage の `share_node`（フォルダの owner を要る）は通せない。会話の
    /// owner を確かめて付ける。**egress/破壊操作の実行権限ではなくフォルダ read/write の ReBAC** であり、実行時は
    /// 各ユーザーの AuthContext を素通す（confused-deputy 防御は維持）。
    async fn change_thread_share(
        &self,
        ctx: &AuthContext,
        change: ShareChange,
        thread_id: Uuid,
        target: &ShareTarget,
        role: ThreadRole,
        trace_id: Option<&str>,
    ) -> Result<(), ChatError> {
        let action = match change {
            ShareChange::Grant => AuditAction::ThreadShare,
            ShareChange::Revoke => AuditAction::ThreadUnshare,
        };
        self.require_thread(ctx, thread_id, Relation::Owner, action, trace_id)
            .await?;
        let shares = [(target.clone(), role)];
        let trace_id = trace_id.map(str::to_owned);
        self.in_share_session(ctx, thread_id, move |ctx, session, folder| {
            async move {
                let steps =
                    share_steps(change, ctx, thread_id, folder, &shares, trace_id.as_deref());
                session.apply(change, &steps).await.map_err(map_share)
            }
            .boxed()
        })
        .await
    }

    /// thread の全 owner/editor に自律ワークスペースフォルダの editor を付与する（backfill・(a)）。
    ///
    /// ワークスペース作成**前**に共有された相手や、フォルダを所有しない thread owner
    /// （＝別の editor が先に自律 run を回してフォルダを作った場合）にもアクセスを行き渡らせる。
    /// 自律 run 開始時（`ensure_workspace`）に冪等に呼ぶ。viewer/commenter は post 不可＝自律 run を
    /// 起こせないので対象外。相手はロックを取ってから読む（待つ間に外された相手へ付け直さない）。
    pub async fn grant_workspace_to_members(
        &self,
        ctx: &AuthContext,
        thread_id: Uuid,
    ) -> Result<(), ChatError> {
        let authz = self.authz.clone();
        let granted = self
            .in_share_session(ctx, thread_id, move |ctx, session, folder| {
                async move {
                    let Some(folder) = folder else {
                        return Ok(());
                    };
                    let steps: Vec<_> = authz
                        .read_tuples(&ctx.ns().thread(&thread_id.to_string()), None)
                        .await
                        .map_err(|e| map_share(e.into()))?
                        .iter()
                        .filter(|t| {
                            matches!(
                                Relation::parse(&t.relation),
                                Some(Relation::Owner | Relation::Editor)
                            )
                        })
                        .filter_map(|t| ShareTarget::parse_subject(&ctx.ns(), &t.user))
                        .map(|target| {
                            ShareStep::workspace(ctx, folder, thread_id, &target, None).quiet()
                        })
                        .collect();
                    for batch in steps.chunks(SHARE_BATCH) {
                        session
                            .apply(ShareChange::Grant, batch)
                            .await
                            .map_err(map_share)?;
                    }
                    Ok(())
                }
                .boxed()
            })
            .await;
        match granted {
            // 会話が削除されていれば、付ける相手はいない。
            Err(ChatError::NotFound) => Ok(()),
            granted => granted,
        }
    }

    /// 共有相手一覧（owner 権限・直接タプルのみ）。
    pub async fn list_thread_shares(
        &self,
        ctx: &AuthContext,
        thread_id: Uuid,
        trace_id: Option<&str>,
    ) -> Result<Vec<(ShareTarget, ThreadRole)>, ChatError> {
        let obj = self
            .require_thread(
                ctx,
                thread_id,
                Relation::Owner,
                AuditAction::ThreadSharesList,
                trace_id,
            )
            .await?;
        let tuples = self
            .authz
            .read_tuples(&obj, None)
            .await
            .map_err(|e| ChatError::Internal(e.to_string()))?;
        let mut out = Vec::new();
        for t in tuples {
            let Some(role) = Relation::parse(&t.relation).and_then(ThreadRole::from_relation)
            else {
                continue;
            };
            let Some(target) = ShareTarget::parse_subject(&ctx.ns(), &t.user) else {
                continue;
            };
            out.push((target, role));
        }
        Ok(out)
    }
}

/// 会話の共有の付け外しの手順。editor なら作業フォルダにも及ぶ（自律 run を起こせるのは editor だけ・post は editor 必須）。
///
/// 途中で止まっても作業フォルダの権限だけが残らない順にする: 付与は会話 → フォルダ、解除はフォルダ → 会話。
/// 解除も会話の削除も、会話のタプルから相手を見つける。先に会話から消えると、残ったフォルダの権限を誰も外せない。
fn share_steps(
    change: ShareChange,
    ctx: &AuthContext,
    thread_id: Uuid,
    folder: Option<Uuid>,
    shares: &[(ShareTarget, ThreadRole)],
    trace_id: Option<&str>,
) -> Vec<ShareStep> {
    let mut steps = Vec::new();
    for (target, role) in shares {
        let thread = ShareStep::thread(ctx, thread_id, target, role.relation(), trace_id);
        let workspace = folder
            .filter(|_| *role == ThreadRole::Editor)
            .map(|folder| ShareStep::workspace(ctx, folder, thread_id, target, trace_id));
        match change {
            ShareChange::Grant => steps.extend([Some(thread), workspace].into_iter().flatten()),
            ShareChange::Revoke => steps.extend([workspace, Some(thread)].into_iter().flatten()),
        }
    }
    steps
}

/// 会話の削除と自動の付与で、1 回に確定する相手の数。監査のチェーンのロック（組織に 1 つ）と Tx を長く持たない。
const SHARE_BATCH: usize = 50;

/// 消えていない会話の共有（viewer / commenter / editor）をすべて外し、外した件数を返す（会話の削除の前半）。
///
/// [`SHARE_BATCH`] 人ずつ確定する。途中で失敗したら、残りの相手は会話の共有相手に残るので、やり直しで外せる。
pub(super) async fn revoke_all_shares(
    authz: &dyn authz::AuthzClient,
    ctx: &AuthContext,
    session: &mut ShareSession,
    thread_id: Uuid,
    folder: Option<Uuid>,
    trace_id: Option<&str>,
) -> Result<usize, ChatError> {
    let tuples = authz
        .read_tuples(&ctx.ns().thread(&thread_id.to_string()), None)
        .await
        .map_err(|e| map_share(e.into()))?;
    let owners: Vec<_> = tuples
        .iter()
        .filter(|t| Relation::parse(&t.relation) == Some(Relation::Owner))
        .filter_map(|t| ShareTarget::parse_subject(&ctx.ns(), &t.user))
        .collect();
    let shares: Vec<_> = tuples
        .iter()
        .filter_map(|t| {
            let role = Relation::parse(&t.relation).and_then(ThreadRole::from_relation)?;
            Some((ShareTarget::parse_subject(&ctx.ns(), &t.user)?, role))
        })
        .collect();
    for batch in shares.chunks(SHARE_BATCH) {
        let steps = share_steps(ShareChange::Revoke, ctx, thread_id, folder, batch, trace_id);
        session
            .apply(ShareChange::Revoke, &steps)
            .await
            .map_err(map_share)?;
    }
    // 前の解除が途中で失敗し、権限は消えたのにフォルダの写しと監査だけが残った相手も、ここで片付ける。
    if let Some(folder) = folder {
        // 会話の共有から付いたのに会話の相手でなくなった人の権限も、ここで外す（会話の持ち主は残す）。
        let mut stale = session.stale_editors(folder).await.map_err(map_share)?;
        stale.extend(
            session
                .orphan_editors(folder, thread_id, &owners)
                .await
                .map_err(map_share)?,
        );
        for batch in stale.chunks(SHARE_BATCH) {
            let steps: Vec<_> = batch
                .iter()
                .map(|target| ShareStep::workspace(ctx, folder, thread_id, target, trace_id))
                .collect();
            session
                .apply(ShareChange::Revoke, &steps)
                .await
                .map_err(map_share)?;
        }
    }
    Ok(shares.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    const ME: &str = "user:t1|alice";

    fn tuple(user: &str, relation: &str) -> ReadTupleKey {
        ReadTupleKey {
            user: user.into(),
            relation: relation.into(),
            object: "thread:t1|00000000-0000-0000-0000-000000000001".into(),
        }
    }

    /// 話した人だけのタプルなら相手はいない（relation を問わない）。
    #[test]
    fn only_the_speaker_is_speaker_only() {
        assert_eq!(
            audience_of(&[tuple(ME, "owner")], ME),
            ThreadAudience::SpeakerOnly
        );
        assert_eq!(
            audience_of(&[tuple(ME, "owner"), tuple(ME, "editor")], ME),
            ThreadAudience::SpeakerOnly
        );
        assert!(!ThreadAudience::SpeakerOnly.is_shared());
    }

    /// 空・ほかの人・ロール・知らない relation・解釈できない主体は、どれも相手がいる側に倒す。
    #[test]
    fn anything_else_is_shared() {
        let cases: Vec<Vec<ReadTupleKey>> = vec![
            vec![],
            vec![tuple(ME, "owner"), tuple("user:t1|dave", "viewer")],
            // 話した人が持ち主でないとき（editor の bob が話す）の owner も相手。
            vec![tuple("user:t1|bob", "owner"), tuple(ME, "editor")],
            // 話した人だけのロールでも数える。
            vec![
                tuple(ME, "owner"),
                tuple("role:t1|solo#member", "commenter"),
            ],
            vec![tuple(ME, "owner"), tuple(ME, "can_share")],
            vec![tuple(ME, "owner"), tuple("user:*", "viewer")],
            vec![tuple(ME, "owner"), tuple("alice", "viewer")],
            // 別のテナントの同じ id は別の人。
            vec![tuple("user:t2|alice", "owner")],
        ];
        for tuples in cases {
            assert_eq!(
                audience_of(&tuples, ME),
                ThreadAudience::Shared,
                "{tuples:?}"
            );
        }
        assert!(ThreadAudience::Shared.is_shared());
    }

    /// 読めなければ相手がいる側に倒す（fail-closed）。読めれば中身で決める。
    #[test]
    fn unreadable_is_shared() {
        assert_eq!(
            audience_or_shared(Err(AuthzError::InvalidModel("down".into())), ME),
            ThreadAudience::Shared
        );
        assert_eq!(
            audience_or_shared(Ok(vec![tuple(ME, "owner")]), ME),
            ThreadAudience::SpeakerOnly
        );
        assert_eq!(audience_or_shared(Ok(vec![]), ME), ThreadAudience::Shared);
    }
}
