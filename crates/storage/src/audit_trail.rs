//! 1 つのリクエストの間に書いた監査をためる入れ物。
//!
//! 監査の INSERT は [`crate::audit::record_on`] の 1 か所だけなので、そこから [`note`] を呼べば、どのストアが
//! 書いた行も拾える。API は変更系の操作をこの入れ物の中で動かし、対応表に書いた操作が記録されたかを確かめる。
//! 入れ物の外（裏で動く処理・CLI）では何もしない。
//!
//! 入れ物は tokio のタスクごとに持つ。ハンドラが `tokio::spawn` で別のタスクに移るときは [`inherit`] で包む。

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use crate::audit::Decision;
use crate::audit_action::AuditAction;

tokio::task_local! {
    static CURRENT: AuditTrail;
}

/// 書いた監査の、操作と判定の組（同じ組は 1 つにまとめる）。
#[derive(Debug, Clone, Default)]
pub struct AuditTrail {
    inner: Arc<Mutex<Inner>>,
}

#[derive(Debug, Default)]
struct Inner {
    recorded: HashSet<(AuditAction, Decision)>,
    unchanged: HashMap<AuditAction, &'static str>,
    expected: HashSet<AuditAction>,
}

impl AuditTrail {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// この入れ物の中で `fut` を動かす。
    pub async fn scope<F: Future>(&self, fut: F) -> F::Output {
        CURRENT.scope(self.clone(), fut).await
    }

    /// `action` を `decision` で記録したか。
    #[must_use]
    pub fn has(&self, action: AuditAction, decision: Decision) -> bool {
        self.lock().recorded.contains(&(action, decision))
    }

    /// `action` に付いた「変更なし」の理由（[`mark_unchanged`]）。
    #[must_use]
    pub fn unchanged(&self, action: AuditAction) -> Option<&'static str> {
        self.lock().unchanged.get(&action).copied()
    }

    /// ハンドラが「この操作も残すはず」と宣言した操作（[`expect`]）。
    #[must_use]
    pub fn expected(&self) -> HashSet<AuditAction> {
        self.lock().expected.clone()
    }

    // 途中で panic しても中身は壊れない（1 回の挿入か代入だけ）ので、そのまま読む。
    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// 今の入れ物に、書いた監査を入れる（入れ物の外では何もしない）。
pub(crate) fn note(action: AuditAction, decision: Decision) {
    let _ = CURRENT.try_with(|t| t.lock().recorded.insert((action, decision)));
}

/// `action` は成功したが何も変わらなかった（だから監査に残さない）ことを、理由を付けて今の入れ物に残す。
///
/// 例: もう終わっていた実行の取り消し。**変わったのに記録できなかったときには使わない。** 操作ごとに付けるので、
/// 1 つのリクエストの中のほかの操作の漏れは隠さない。
pub fn mark_unchanged(action: AuditAction, reason: &'static str) {
    let _ = CURRENT.try_with(|t| t.lock().unchanged.insert(action, reason));
}

/// このリクエストで `action` も行うことを宣言する（1 つのリクエストで複数の変更を受けるハンドラが、変更ごとに呼ぶ）。
///
/// 宣言した操作は、どれも許可の行か [`mark_unchanged`] が要る。1 つの行が、ほかの変更の記録の漏れを隠さない。
pub fn expect(action: AuditAction) {
    let _ = CURRENT.try_with(|t| t.lock().expected.insert(action));
}

/// 今の入れ物を引き継いで `fut` を動かす（`tokio::spawn` に渡す future を包む）。
pub fn inherit<F: Future>(fut: F) -> impl Future<Output = F::Output> {
    let current = CURRENT.try_with(Clone::clone).ok();
    async move {
        match current {
            Some(trail) => trail.scope(fut).await,
            None => fut.await,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ACTION: AuditAction = AuditAction::FileDelete;

    #[tokio::test]
    async fn collects_action_and_decision_inside_the_scope_only() {
        let trail = AuditTrail::new();
        note(ACTION, Decision::Allow);
        assert!(
            !trail.has(ACTION, Decision::Allow),
            "外で書いた分は入らない"
        );
        trail.scope(async { note(ACTION, Decision::Deny) }).await;
        assert!(trail.has(ACTION, Decision::Deny));
        assert!(!trail.has(ACTION, Decision::Allow), "判定を区別する");
    }

    #[tokio::test]
    async fn parallel_scopes_do_not_mix() {
        let (a, b) = (AuditTrail::new(), AuditTrail::new());
        tokio::join!(
            a.scope(async {
                tokio::task::yield_now().await;
                note(ACTION, Decision::Allow);
            }),
            b.scope(async {
                tokio::task::yield_now().await;
                note(AuditAction::FolderDelete, Decision::Allow);
            }),
        );
        assert!(a.has(ACTION, Decision::Allow) && !b.has(ACTION, Decision::Allow));
        assert!(b.has(AuditAction::FolderDelete, Decision::Allow));
    }

    #[tokio::test]
    async fn inherited_task_writes_to_the_same_trail() {
        let trail = AuditTrail::new();
        trail
            .scope(async {
                tokio::spawn(inherit(async { note(ACTION, Decision::Allow) }))
                    .await
                    .unwrap();
            })
            .await;
        assert!(trail.has(ACTION, Decision::Allow));
        // 入れ物の外でも、包んだ処理はそのまま動く。
        assert_eq!(inherit(async { 1 }).await, 1);
    }

    #[tokio::test]
    async fn unchanged_keeps_the_reason() {
        let trail = AuditTrail::new();
        mark_unchanged(ACTION, "外");
        assert_eq!(trail.unchanged(ACTION), None);
        trail
            .scope(async { mark_unchanged(ACTION, "もう終わっていた") })
            .await;
        assert_eq!(trail.unchanged(ACTION), Some("もう終わっていた"));
        assert_eq!(trail.unchanged(AuditAction::FolderDelete), None);
    }
}
