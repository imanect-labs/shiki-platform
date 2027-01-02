//! 承認者アダプタ（Task 5.6）。
//!
//! agent-core の [`Approver`] を **durable run に配線**する。承認が必要になると run を
//! `waiting_approval` にし、`run_approval_decision` に決定が入るまで（or キャンセルまで）**ブロック**する。
//! 待機中もハートビート（別タスク）がリースを延長するため、リースは失効しない。決定/キャンセルで
//! 走行状態へ戻して継続する。**タイムアウトは既定 deny**（承認なしに破壊系を実行しない・fail-safe）。
//! 決定は承認要求ごとの ID（[`IssuedApproval`]）で引き、対象（ツール名・入力）が同じときだけ使う。
//! 承認待ちの保留の上限（プロセス全体・ユーザーごと・[`crate::worker::slot`]）を超える要求は待たずに
//! 却下し、理由を `failure_recovery`（action = [`APPROVAL_OVERLOADED`]）で知らせる。

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use agent_core::{ApprovalDecision, ApprovalPolicy, Approver};
use authz::TenantId;
use uuid::Uuid;

use crate::autonomous::{AutonomousMode, ModeClamp};
use crate::issued_approval::{CurrentApproval, IssuedApproval};
use crate::model::{RunStatus, StreamEventKind};
use crate::store::ChatStore;

/// 決定ポーリング間隔（既定）。
const POLL_INTERVAL: Duration = Duration::from_secs(1);
/// 承認待ちの最大時間（既定・超過は deny）。ジョブを失った承認待ちの回収（sweeper）も、最後に
/// 生きていた時刻からこれを過ぎた run を期限切れとして確定する。
pub const APPROVAL_MAX_WAIT: Duration = Duration::from_mins(30);
/// 枠を取り直した後の停止の確認で、DB を読み直す回数の上限。
const STOP_CHECK_ATTEMPTS: u32 = 5;
/// 承認待ちの上限で承認要求を待たずに却下したときの `failure_recovery` の action（R3-5）。
pub const APPROVAL_OVERLOADED: &str = "approval_overloaded";

/// `run_approval_decision` を待つ承認者。1 run に紐づく（run_id＋fencing でゾンビ書込を防ぐ）。
pub struct DbApprover {
    store: ChatStore,
    /// run のテナント（決定の検索を台帳の主キーで絞る）。
    tenant: TenantId,
    run_id: Uuid,
    fencing_token: i64,
    cancel: Arc<AtomicBool>,
    /// いま承認を求めている要求（承認要求を出した `WorkerSink` と共有する）。
    current: CurrentApproval,
    poll_interval: Duration,
    /// 自律 run の承認モード再評価コンテキスト（実行中トグル対応・#350）。非自律は `None`。
    mode: Option<ModeContext>,
    /// 実行中クランプ通知の dedup（同じ理由を毎回再送せず**遷移時のみ** SSE へ出す・#350）。
    last_clamp: Mutex<Option<ModeClamp>>,
    /// モードに依らず事前許可するツール（システム領域ワークスペースの書込・#392）。
    ///
    /// ⚠️ [`Approver::current_policy`] は run 開始時の `opts.approval` を**上書き**するため、
    /// 生成側で `opts.approval` に足すだけでは実行中モードトグルの再評価で消える。
    /// ここにも同じ集合を渡し、両方の経路で同じ実効ポリシになるようにしている。
    extra_pre_authorized: HashSet<String>,
    /// 生成の枠（承認待ちの間は返して保留する・検証 C-P1-3）と、保留の上限を数える主体
    /// （tenant・user・R3-5）。未配線なら枠を握ったまま待つ。
    slot: Option<SlotBinding>,
}

/// 承認待ちの間に返す枠と、保留の上限を数える主体。
struct SlotBinding {
    slot: Arc<crate::worker::slot::RunSlot>,
    tenant_id: String,
    user: String,
}

/// 実行中の承認モード再評価に必要な材料（thread の現在値と突き合わせる）。
struct ModeContext {
    thread_id: Uuid,
    tenant_id: String,
    /// run の実行主体（緩和はこの本人による設定のみ有効）。
    actor: String,
    /// メッセージ投入時点のモード（発話者が同意した水準）。
    snapshot: AutonomousMode,
}

impl DbApprover {
    /// 本番構築（既定のポーリング/上限）。
    pub fn new(
        store: ChatStore,
        tenant: &TenantId,
        run_id: Uuid,
        fencing_token: i64,
        cancel: Arc<AtomicBool>,
        current: CurrentApproval,
    ) -> Self {
        DbApprover {
            store,
            tenant: tenant.clone(),
            run_id,
            fencing_token,
            cancel,
            current,
            poll_interval: POLL_INTERVAL,
            mode: None,
            last_clamp: Mutex::new(None),
            extra_pre_authorized: HashSet::new(),
            slot: None,
        }
    }

    /// 承認待ちの間に返す生成の枠を配線する（検証 C-P1-3）。保留の上限（ユーザーごと・R3-5）は
    /// `tenant_id` × `user`（run の実行主体）で数える。
    #[must_use]
    pub fn with_slot(
        mut self,
        slot: Arc<crate::worker::slot::RunSlot>,
        tenant_id: &str,
        user: &str,
    ) -> Self {
        self.slot = Some(SlotBinding {
            slot,
            tenant_id: tenant_id.to_string(),
            user: user.to_string(),
        });
        self
    }

    /// モードに依らず事前許可するツールを足す（システム領域ワークスペースの書込・#392）。
    #[must_use]
    pub fn with_pre_authorized(mut self, names: impl IntoIterator<Item = String>) -> Self {
        self.extra_pre_authorized.extend(names);
        self
    }

    /// 実効ポリシへ [`Self::extra_pre_authorized`] を合成する。
    fn with_extra(&self, mut policy: ApprovalPolicy) -> ApprovalPolicy {
        policy
            .auto_approve
            .extend(self.extra_pre_authorized.iter().cloned());
        policy
    }

    /// テスト用にポーリングの間隔を差し替える。
    #[must_use]
    pub fn with_poll_interval(mut self, poll_interval: Duration) -> Self {
        self.poll_interval = poll_interval;
        self
    }

    /// 自律 run の承認モード再評価を有効化する（実行中トグル対応・#350）。
    ///
    /// 各破壊系呼び出しの直前と承認待ちポーリング中に thread の現在モードを読み直し、
    /// [`crate::autonomous::effective_mode`]（厳格化は誰でも・緩和は actor 本人のみ・org キャップ）
    /// で実効ポリシを決める。
    #[must_use]
    pub fn with_autonomous_mode(
        mut self,
        thread_id: Uuid,
        tenant_id: String,
        actor: String,
        snapshot: AutonomousMode,
    ) -> Self {
        self.mode = Some(ModeContext {
            thread_id,
            tenant_id,
            actor,
            snapshot,
        });
        self
    }

    /// thread の現在モードから実効モードを再評価する（DB エラー時は `None`＝スナップショット継続）。
    ///
    /// クランプ（org が bypass を禁止・他ユーザーによる緩和の打ち消し）は run 開始時と同じく
    /// SSE `failure_recovery(mode_clamped)` で明示する（黙って降格しない・#350）。破壊系呼び出し
    /// ごとに再評価されるため、**理由が変化した時のみ** 1 回出す（dedup）。
    async fn refresh_effective_mode(&self) -> Option<AutonomousMode> {
        let mc = self.mode.as_ref()?;
        let (current, set_by) = self
            .store
            .thread_autonomous_mode(mc.thread_id, &mc.tenant_id)
            .await
            .ok()?;
        let bypass_allowed = self
            .store
            .autonomous_bypass_allowed(&mc.tenant_id)
            .await
            .ok()?;
        let (mode, clamp) = crate::autonomous::effective_mode(
            mc.snapshot,
            current,
            set_by.as_deref(),
            &mc.actor,
            bypass_allowed,
        );
        self.notify_clamp_transition(clamp).await;
        Some(mode)
    }

    /// クランプ理由の**遷移時のみ** SSE 通知を出す（解消時は状態だけ戻す・失敗は握り潰さず warn）。
    async fn notify_clamp_transition(&self, clamp: Option<ModeClamp>) {
        let changed_to = {
            let mut last = self
                .last_clamp
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if *last == clamp {
                None
            } else {
                *last = clamp;
                clamp
            }
        };
        let Some(clamp) = changed_to else { return };
        if let Err(e) = self
            .store
            .append_stream_event(
                self.run_id,
                self.fencing_token,
                &StreamEventKind::FailureRecovery {
                    detail: clamp.detail().to_string(),
                    action: "mode_clamped".to_string(),
                },
            )
            .await
        {
            tracing::warn!(run_id = %self.run_id, error = %e, "mode_clamped 通知の追記に失敗");
        }
    }

    /// 走行状態へ戻す（決定後の継続用・fencing 一致時のみ）。保留していた枠を取り直してから戻す
    /// （ツールの実行と続きの生成は枠の中で行う）。
    ///
    /// 承認待ちの記録は**枠を待つ前に**消す。枠が空くまでの間に届いた決定を受け付けない。
    async fn resume_running(&self) {
        let _ = self
            .store
            .clear_pending_approval(self.run_id, self.fencing_token)
            .await;
        if let Some(b) = &self.slot {
            b.slot.resume().await;
        }
        let _ = self
            .store
            .set_run_status_fenced(self.run_id, self.fencing_token, RunStatus::Running)
            .await;
    }
}

impl DbApprover {
    /// これから実行する操作に発行された承認要求。対象が違う・発行されていないなら `None`（実行しない）。
    fn request_for(
        &self,
        tool_call_id: &str,
        name: &str,
        input: &serde_json::Value,
    ) -> Option<IssuedApproval> {
        self.current
            .get()
            .filter(|r| r.covers(tool_call_id, name, input))
    }

    /// 走行状態へ戻して決定を返す。
    ///
    /// 枠が空くのを待つ間に停止されていたら、承認済みでも実行せずに `Cancelled` を返す。
    async fn resume_with(&self, decision: ApprovalDecision) -> ApprovalDecision {
        self.resume_running().await;
        if self.stopped().await {
            return ApprovalDecision::Cancelled;
        }
        decision
    }

    /// 停止が求められているか（共有フラグか DB のフラグ）。DB を読めなければ少し読み直し、それでも
    /// 読めなければ停止とみなす（確かめられないまま実行しない）。
    async fn stopped(&self) -> bool {
        for _ in 0..STOP_CHECK_ATTEMPTS {
            if self.cancel.load(Ordering::Relaxed) {
                return true;
            }
            match self.store.is_cancel_requested(self.run_id).await {
                Ok(requested) => return requested,
                Err(e) => {
                    tracing::warn!(run_id = %self.run_id, error = %e, "停止の確認に失敗（読み直す）");
                }
            }
            tokio::time::sleep(self.poll_interval).await;
        }
        true
    }

    /// この承認要求への決定（未決・一時的な DB エラーは `None`）。対象が違う承認は使わない。
    async fn recorded_decision(&self, request: &IssuedApproval) -> Option<ApprovalDecision> {
        let decision = self
            .store
            .poll_approval(&self.tenant, self.run_id, request.approval_id)
            .await
            .ok()??;
        if decision.approves(request) {
            return Some(ApprovalDecision::Approved);
        }
        if decision.approved {
            tracing::error!(run_id = %self.run_id, approval_id = %request.approval_id, "承認の記録と実行する操作が一致しないため実行しない");
        }
        Some(ApprovalDecision::Rejected)
    }

    /// 保留の上限で承認を待てないときの後始末（承認待ちの記録を消し、理由をストリームに出す）。
    ///
    /// 承認要求の SSE を出す前に記録された承認待ちのツール呼び出し（`WorkerSink`）を消す。run の状態は
    /// 走行中のまま（承認待ちへ遷移しない）。却下として返すので、ツールは実行されない。
    async fn refuse_overloaded(&self, refusal: crate::worker::slot::ParkRefusal) {
        tracing::warn!(run_id = %self.run_id, ?refusal, "承認待ちの上限のため承認要求を却下");
        let _ = self
            .store
            .clear_pending_approval(self.run_id, self.fencing_token)
            .await;
        if let Err(e) = self
            .store
            .append_stream_event(
                self.run_id,
                self.fencing_token,
                &StreamEventKind::FailureRecovery {
                    detail: refusal.detail(),
                    action: APPROVAL_OVERLOADED.to_string(),
                },
            )
            .await
        {
            tracing::warn!(run_id = %self.run_id, error = %e, "approval_overloaded 通知の追記に失敗");
        }
    }
}

#[async_trait::async_trait]
impl Approver for DbApprover {
    /// 実行中トグル（#350）: 承認ゲートは各破壊系呼び出しの直前にこれを参照する。
    /// `None`（非自律 or 一時的 DB エラー）は run 開始時のスナップショットへフォールバック。
    async fn current_policy(&self) -> Option<ApprovalPolicy> {
        // `None`（非自律 or 一時的 DB エラー）は run 開始時のスナップショット（`opts.approval`）へ
        // フォールバックする。そちらにも同じ追加分が入っているため実効ポリシは一致する。
        let mode = self.refresh_effective_mode().await?;
        Some(self.with_extra(mode.approval_policy()))
    }

    async fn decide(
        &self,
        tool_call_id: &str,
        name: &str,
        input: &serde_json::Value,
    ) -> ApprovalDecision {
        let Some(request) = self.request_for(tool_call_id, name, input) else {
            tracing::error!(run_id = %self.run_id, tool = name, "実行する操作と承認要求が一致しないため実行しない");
            let _ = self
                .store
                .clear_pending_approval(self.run_id, self.fencing_token)
                .await;
            return ApprovalDecision::Rejected;
        };
        // 待つ間は生成の枠を返す（未回答の承認が他の run を止めない・検証 C-P1-3）。保留の上限
        // （プロセス全体・ユーザーごと）を超えるなら**待たずに却下**する（枠を握ったまま待たない・R3-5）。
        if let Some(b) = &self.slot {
            if let Err(refusal) = b.slot.park(&b.tenant_id, &b.user).await {
                self.refuse_overloaded(refusal).await;
                return ApprovalDecision::Rejected;
            }
        }
        // 承認要求を記録する（通常は SSE の承認要求を出す前に WorkerSink が記録済み・
        // 冪等。API はこれと照合する）。続けて承認待ちへ遷移（fencing 不一致なら no-op＝takeover 済み）。
        let _ = self
            .store
            .set_pending_approval(self.run_id, self.fencing_token, &request)
            .await;
        let _ = self
            .store
            .set_run_status_fenced(self.run_id, self.fencing_token, RunStatus::WaitingApproval)
            .await;
        loop {
            // 明示キャンセル（共有フラグ or DB フラグ）で待機を打ち切る。
            let db_cancel = self
                .store
                .is_cancel_requested(self.run_id)
                .await
                .unwrap_or(false);
            if self.cancel.load(Ordering::Relaxed) || db_cancel {
                self.resume_running().await;
                return ApprovalDecision::Cancelled;
            }
            // 承認待ち中にモードが緩和されたら自動承認する（実行中トグル・#350。緩和は run の
            // actor 本人による設定のみ有効＝effective_mode が保証。承認カードは resolved で閉じる）。
            if let Some(mode) = self.refresh_effective_mode().await {
                if self
                    .with_extra(mode.approval_policy())
                    .is_pre_authorized(name)
                {
                    return self.resume_with(ApprovalDecision::Approved).await;
                }
            }
            // この承認要求への決定が入っていれば適用する。
            if let Some(decision) = self.recorded_decision(&request).await {
                return self.resume_with(decision).await;
            }
            // 未決 or 一時的な DB エラーは次ループで再試行（待機継続）。
            // タイムアウトは既定 deny（承認なしに破壊系を実行しない）。
            if request.expired() {
                // 受付は期限で閉じている（API も同じ期限を見る）。期限内に受理された決定があれば使う。
                let _ = self
                    .store
                    .clear_pending_approval(self.run_id, self.fencing_token)
                    .await;
                let decision = self
                    .recorded_decision(&request)
                    .await
                    .unwrap_or(ApprovalDecision::Rejected);
                return self.resume_with(decision).await;
            }
            tokio::time::sleep(self.poll_interval).await;
        }
    }
}
