//! 変更系（GET 以外）の操作ごとに、監査に何を残すかの対応表。
//!
//! [`super::route_table`] の GET 以外の操作は、必ずここに 1 行を持つ（`audit_map_matches_route_table`）。ルートを
//! 足したら、次のどれかを書く。
//!
//! - `Records`: 成功したときに残す [`AuditAction`]。複数書いたら、どれか 1 つが残ればよい（場合によって残す操作が
//!   違うとき）。**その操作そのものの名前だけを書く。** ついでに残る読み取りの行を書くと、肝心の記録の漏れを隠す。
//! - `RecordsEach`: 1 つのリクエストで複数の変更を受ける操作。ハンドラが変更ごとに
//!   [`storage::audit_trail::expect`] で宣言し、宣言したものはすべて残す。
//! - `NotRecorded`: 残さない理由。
//!
//! 表のとおりに記録されたかは、リクエストごとに [`super::audit_check`] が確かめる。

use std::collections::HashMap;
use std::sync::{Arc, OnceLock};

#[allow(clippy::enum_glob_use)] // 表を 1 操作 1 行で読めるように、操作の名前だけで書く。
use storage::audit::AuditAction::{self, *};

use AuditRule::{NotRecorded, Records, RecordsEach};

/// 1 つの操作の、監査の決まり。
#[derive(Debug, Clone, Copy)]
pub(super) enum AuditRule {
    /// 成功したら、このどれかを許可の行として残す。
    Records(&'static [AuditAction]),
    /// 1 つのリクエストで複数を変えうる。ハンドラが [`storage::audit_trail::expect`] で宣言した操作を、すべて残す。
    RecordsEach(&'static [AuditAction]),
    /// 残さない（理由。表を読む人のために書き、空でないことをテストで確かめる）。
    #[allow(dead_code)]
    NotRecorded(&'static str),
}

/// 対応表の 1 行（メソッド・パス・決まり）。
pub(super) type AuditRow = (&'static str, &'static str, AuditRule);

/// 対応表。パスは [`super::route_table`] と同じ書き方。
#[rustfmt::skip] // 1 操作 1 行で見比べる。
pub(super) const AUDIT_ROWS: &[AuditRow] = &[
    // --- サインインの状態 ---
    ("POST", "/auth/logout", NotRecorded("本人の今のセッションを閉じるだけで、データも権限も変えない")),
    ("POST", "/auth/backchannel-logout", NotRecorded("認証基盤からの通知で、操作した人がいない（セッションを閉じるだけ）")),
    ("DELETE", "/me/sessions", Records(&[MeSessionSignOutOthers])),
    ("DELETE", "/me/sessions/{id}", Records(&[MeSessionSignOut])),
    ("PUT", "/me/custom-instructions", Records(&[MeCustomInstructionsUpdate])),
    ("PUT", "/me/preferences", Records(&[MePreferencesUpdate])),
    ("POST", "/me/chatgpt/login", NotRecorded("連携の画面を開くだけ（連携できたら me.chatgpt.connect で残る）")),
    ("POST", "/me/chatgpt/callback", Records(&[MeChatgptConnect])),
    ("DELETE", "/me/chatgpt", Records(&[MeChatgptDisconnect])),
    // --- ドライブ ---
    ("POST", "/folders", Records(&[FolderCreate])),
    ("PATCH", "/folders/{id}", Records(&[FolderUpdate])),
    ("DELETE", "/folders/{id}", Records(&[FolderDelete])),
    ("POST", "/folders/{id}/restore", Records(&[FolderRestore])),
    ("PUT", "/nodes/{id}/shares", Records(&[NodeShare])),
    ("DELETE", "/nodes/{id}/shares", Records(&[NodeUnshare])),
    ("POST", "/nodes/{id}/share-links", Records(&[NodeShareLinkCreate])),
    ("DELETE", "/share-links/{link_id}", Records(&[NodeShareLinkRevoke])),
    ("PATCH", "/share-links/{link_id}", Records(&[NodeShareLinkExtend])),
    ("POST", "/share-links/redeem", Records(&[NodeShareLinkRedeem])),
    ("DELETE", "/share-links/{link_id}/grants/{user_id}", Records(&[NodeShareLinkGrantRevoke])),
    ("POST", "/files", Records(&[FileUploadUrlIssue])),
    ("PATCH", "/files/{id}", Records(&[FileUpdate])),
    ("DELETE", "/files/{id}", Records(&[FileDelete])),
    ("POST", "/files/{upload_id}/finalize", Records(&[FileUploadFinalize, FileContentUpdate])),
    ("POST", "/files/{id}/restore", Records(&[FileRestore])),
    ("POST", "/files/{id}/versions/{version}/restore", Records(&[FileVersionRestore])),
    ("POST", "/files/{id}/versions/{version}/revert", Records(&[FileVersionRestore])),
    ("POST", "/files/{id}/versions/{version}/adopt", Records(&[FileVersionAdopt])),
    ("PUT", "/files/{id}/text", Records(&[FileWriteContent])),
    ("POST", "/files/{id}/reindex", Records(&[FileReindex])),
    ("POST", "/files/{id}/tabular/query", Records(&[FileReadInternal])),
    ("POST", "/files/{id}/tabular/patch", Records(&[FileWriteContent])),
    ("POST", "/tabular/save", Records(&[FileWriteInternal])),
    ("POST", "/trash/empty", Records(&[TrashEmpty])),
    ("DELETE", "/trash/{id}", Records(&[FilePurge, FolderPurge])),
    ("POST", "/documents", Records(&[FileWriteInternal])),
    ("POST", "/sheets", Records(&[FileWriteInternal])),
    ("POST", "/notes", Records(&[FileWriteInternal])),
    ("POST", "/slides", Records(&[FileWriteInternal])),
    ("POST", "/documents/export", NotRecorded("送られた文を変換して返すだけで、何も保存しない")),
    ("POST", "/office/sessions", Records(&[FileMetadataRead])),
    ("POST", "/office/charts", NotRecorded("開いている文書への編集を頼むだけ（保存は WOPI で届き、ファイルの更新として残る）")),
    // --- 検索・名前の解決 ---
    ("POST", "/search", Records(&[RagSearch])),
    ("POST", "/search/diagnose", Records(&[RagDiagnose])),
    ("POST", "/directory/users/names", NotRecorded("ID から表示名を引くだけで、何も変えない")),
    // --- アーティファクト・スキル・ミニアプリ ---
    ("POST", "/artifacts", Records(&[ArtifactCreate])),
    ("DELETE", "/artifacts/{id}", Records(&[ArtifactDelete])),
    ("POST", "/artifacts/{id}/versions", Records(&[ArtifactVersionAppend])),
    ("PUT", "/artifacts/{id}/shares", Records(&[ArtifactShare])),
    ("DELETE", "/artifacts/{id}/shares", Records(&[ArtifactUnshare])),
    ("POST", "/skills", Records(&[ArtifactCreate])),
    ("PUT", "/skills/{id}", Records(&[ArtifactVersionAppend])),
    ("POST", "/skills/{id}/publish", Records(&[SkillPublish])),
    ("POST", "/skills/registry/import", Records(&[SkillImport])),
    ("POST", "/skills/installations", Records(&[SkillInstall])),
    ("DELETE", "/skills/installations/{name}", Records(&[SkillUninstall])),
    ("POST", "/mini-apps", Records(&[ArtifactCreate])),
    ("PUT", "/mini-apps/{id}", Records(&[ArtifactVersionAppend])),
    ("POST", "/mini-apps/{id}/publish", Records(&[ArtifactPublish])),
    ("POST", "/mini-apps/{id}/ui-actions", Records(&[UiActionInvoke])),
    ("POST", "/mini-apps/workflow-inputs", NotRecorded("編集画面の候補を返すだけで、何も変えない")),
    ("POST", "/mini-apps/input-check", NotRecorded("保存前の検証だけで、何も変えない")),
    ("POST", "/mini-apps/pin-updates", NotRecorded("新しい版を調べて返すだけで、何も変えない")),
    ("POST", "/mini-apps/{id}/access-check", Records(&[ArtifactAccessCheck])),
    ("POST", "/threads/{thread_id}/messages/{message_id}/save-as-app", Records(&[ArtifactCreate])),
    // --- アプリの配布 ---
    ("POST", "/apps/manifests", Records(&[ArtifactCreate])),
    ("PUT", "/apps/manifests/{id}", Records(&[ArtifactVersionAppend])),
    ("POST", "/apps/manifests/{id}/publish", Records(&[AppRegistryPublish])),
    ("POST", "/apps/manifests/{id}/bundle", Records(&[AppBundlePut])),
    ("POST", "/apps/installations", Records(&[AppInstall])),
    ("DELETE", "/apps/installations/{app_id}", Records(&[AppUninstall])),
    ("PATCH", "/apps/installations/{app_id}/roles", Records(&[AppTableRolesUpdate])),
    ("POST", "/apps/registry/import", Records(&[AppImport])),
    ("POST", "/apps/registry/{id}/yank", Records(&[AppYank])),
    ("POST", "/store/requests", Records(&[AppInstallRequest])),
    ("POST", "/store/requests/seen", NotRecorded("本人が申請の結果を見た印だけ")),
    ("POST", "/store/requests/{id}/decision", Records(&[AppInstallRequestDecide])),
    ("POST", "/store/requests/{id}/withdraw", Records(&[AppInstallRequestWithdraw])),
    ("POST", "/store/org-templates", Records(&[StoreTemplatePublish])),
    ("POST", "/store/org-templates/{id}/use", Records(&[StoreTemplateUse])),
    ("POST", "/store/org-templates/{id}/withdraw", Records(&[StoreTemplateWithdraw])),
    // --- 構造化データ ---
    ("POST", "/data/tables", Records(&[DataTableCreate])),
    ("DELETE", "/data/tables/{id}", Records(&[DataTableDelete])),
    ("PUT", "/data/tables/{id}/schema", Records(&[DataTableUpdateSchema])),
    ("PUT", "/data/tables/{id}/fsm", Records(&[DataTableUpdateSchema])),
    ("PUT", "/data/tables/{id}/shares", Records(&[DataTableShare])),
    ("DELETE", "/data/tables/{id}/shares", Records(&[DataTableUnshare])),
    ("POST", "/data/tables/{id}/records", Records(&[DataRecordCreate])),
    ("PATCH", "/data/tables/{id}/records/{record_id}", Records(&[DataRecordUpdate])),
    ("DELETE", "/data/tables/{id}/records/{record_id}", Records(&[DataRecordDelete])),
    ("PUT", "/data/tables/{id}/records/{record_id}/shares", Records(&[DataRecordShare])),
    ("DELETE", "/data/tables/{id}/records/{record_id}/shares", Records(&[DataRecordUnshare])),
    ("POST", "/data/tables/{id}/records/{record_id}/transition", Records(&[DataRecordTransition])),
    ("POST", "/data/tables/{id}/indexes", Records(&[DataIndexPromote])),
    ("POST", "/data/tables/{id}/imports", Records(&[DataRecordBulkImport])),
    ("POST", "/data/tables/{id}/imports/csv", Records(&[DataRecordBulkImport])),
    ("POST", "/data/tables/{id}/awareness", NotRecorded("カーソルの位置だけ（短い時間で消える）")),
    ("POST", "/data/tables/{id}/query", NotRecorded("読み取りだけ（集計は data.query.aggregate、一緒に足した索引は data.index.promote で残る）")),
    ("POST", "/data/sql", NotRecorded("読み取りだけ")),
    ("POST", "/data/views/{id}/run", NotRecorded("保存した検索の読み取りだけ")),
    ("POST", "/data/views", Records(&[ArtifactCreate])),
    ("PUT", "/data/views/{id}", Records(&[ArtifactVersionAppend])),
    ("POST", "/data/fsms", Records(&[ArtifactCreate])),
    ("PUT", "/data/fsms/{id}", Records(&[ArtifactVersionAppend])),
    // --- ワークフロー・承認 ---
    ("POST", "/workflows", Records(&[ArtifactCreate])),
    ("PUT", "/workflows/{id}", Records(&[ArtifactVersionAppend])),
    ("POST", "/workflows/validate", NotRecorded("保存前の検証だけで、何も変えない")),
    ("POST", "/workflows/schedule-preview", NotRecorded("次の実行の見通しを計算するだけで、何も変えない")),
    ("POST", "/workflows/{id}/access-check", Records(&[ArtifactAccessCheck])),
    ("POST", "/workflows/{id}/enable", Records(&[WorkflowEnable])),
    ("POST", "/workflows/{id}/disable", Records(&[WorkflowDisable])),
    ("POST", "/workflows/{id}/webhooks", Records(&[WorkflowWebhookIssue])),
    ("POST", "/workflows/{id}/webhooks/{webhook_id}/rotate-secret", Records(&[WorkflowWebhookRotateSecret])),
    ("POST", "/workflows/{id}/webhooks/{webhook_id}/rotate-url", Records(&[WorkflowWebhookRotateUrl])),
    ("PUT", "/workflows/{id}/layout", NotRecorded("編集画面の箱の座標だけで、動きは変わらない")),
    ("POST", "/workflows/{id}/runs", Records(&[WorkflowRunStart])),
    ("POST", "/workflows/{id}/runs/{run_id}/cancel", Records(&[WorkflowRunCancel])),
    ("POST", "/workflows/{id}/runs/{run_id}/retry", Records(&[WorkflowRunStart, WorkflowRunResume])),
    ("POST", "/approvals/{id}/decision", Records(&[WorkflowApprovalDecide])),
    // --- シークレット ---
    ("POST", "/secrets", Records(&[SecretCreate])),
    ("PUT", "/secrets/{id}", Records(&[SecretRotate])),
    ("DELETE", "/secrets/{id}", Records(&[SecretDelete])),
    ("PATCH", "/secrets/{id}/binding", Records(&[SecretBindingUpdate])),
    // --- 会話 ---
    ("POST", "/threads", Records(&[ThreadCreate])),
    ("PATCH", "/threads/{id}", RecordsEach(&[ThreadRename, ThreadPin, ThreadSetOrigin])),
    ("DELETE", "/threads/{id}", Records(&[ThreadDelete])),
    ("PUT", "/threads/{id}/skills", Records(&[ThreadSetSkills])),
    ("PUT", "/threads/{id}/messages/{message_id}/feedback", Records(&[ThreadFeedback])),
    ("DELETE", "/threads/{id}/messages/{message_id}/feedback", Records(&[ThreadFeedback])),
    ("POST", "/threads/{id}/messages/{message_id}/feedback/expected", Records(&[ThreadFeedback])),
    ("POST", "/threads/{id}/messages/{message_id}/regenerate-with-context", NotRecorded("作り直した回答を返すだけで、会話に残さない（読んだ文書は rag.doc_read で残る）")),
    ("PUT", "/threads/{id}/branch", Records(&[ThreadSelectBranch])),
    ("POST", "/threads/{id}/fork", Records(&[ThreadFork])),
    ("POST", "/threads/{id}/messages", Records(&[ThreadPost])),
    ("POST", "/threads/{id}/runs/{run_id}/cancel", Records(&[ThreadRunCancel])),
    ("POST", "/threads/{id}/runs/{run_id}/approvals", Records(&[AgentApprovalDecision])),
    ("PUT", "/threads/{id}/autonomous-mode", Records(&[ThreadSetAutonomousMode])),
    ("POST", "/threads/{id}/compact", Records(&[ThreadCompact])),
    ("POST", "/threads/{id}/shares", Records(&[ThreadShare])),
    ("DELETE", "/threads/{id}/shares", Records(&[ThreadUnshare])),
    ("POST", "/threads/{thread_id}/messages/{message_id}/ui-actions", Records(&[UiActionInvoke])),
    ("POST", "/threads/{thread_id}/messages/{message_id}/ui-bindings", Records(&[ThreadUiAction])),
    ("POST", "/threads/{id}/help-cases/{case_id}/resolution", Records(&[HelpCaseResolution])),
    ("POST", "/threads/{id}/help-cases/{case_id}/report-intent", Records(&[HelpReportIntent])),
    // --- 不具合報告 ---
    ("POST", "/bug-reports", Records(&[BugReportDraftCreate])),
    ("PATCH", "/bug-reports/{id}", Records(&[BugReportDraftUpdate])),
    ("POST", "/bug-reports/{id}/submit", Records(&[BugReportSubmit])),
    ("POST", "/bug-reports/{id}/cancel", Records(&[BugReportCancel])),
    ("POST", "/bug-reports/{id}/reopen", Records(&[BugReportReopen])),
    // --- 組織の管理 ---
    ("PUT", "/org-admin/bug-reports/settings", Records(&[BugReportPolicyUpdate])),
    ("POST", "/org-admin/bug-reports/{id}/approve", Records(&[BugReportApprove])),
    ("POST", "/org-admin/bug-reports/{id}/reject", Records(&[BugReportReject])),
    ("POST", "/org-admin/bug-reports/{id}/retry", Records(&[BugReportDispatch])),
    ("PUT", "/org-admin/ai/settings", Records(&[OrgAdminAiSettingsUpdate])),
    ("PUT", "/org-admin/data/settings", Records(&[DataTenantSettingsUpdate])),
    ("PUT", "/org-admin/data/tables/{id}/optimizer", Records(&[DataTableFixedPlan])),
    ("PUT", "/org-admin/workflow-webhook", Records(&[TenantWorkflowWebhookEnable, TenantWorkflowWebhookDisable])),
    ("PUT", "/org-admin/insights/settings", Records(&[OrgAdminInsightsSettingsUpdate])),
    ("POST", "/org-admin/search/backfill", Records(&[OrgAdminSearchBackfill])),
    ("POST", "/org-admin/directory/preview", NotRecorded("変更の下見だけで、何も変えない")),
    ("POST", "/org-admin/directory/import-plan", NotRecorded("取り込みの下見だけで、何も変えない")),
    ("POST", "/org-admin/directory/auto-plan", NotRecorded("割り当ての案を作るだけで、何も変えない")),
    ("POST", "/org-admin/directory/connection/test", NotRecorded("入力した接続先につながるかを試すだけで、保存しない")),
    ("POST", "/org-admin/directory/apply", Records(&[OrgAdminDirectoryUpdate])),
    ("POST", "/org-admin/directory/sync", Records(&[OrgAdminDirectoryUpdate])),
    ("POST", "/org-admin/directory/operations/{id}/retry", Records(&[OrgAdminDirectoryUpdate])),
    ("PUT", "/org-admin/directory/connection", Records(&[OrgAdminDirectoryUpdate])),
    // --- テナントの運用 ---
    ("POST", "/admin/tenants", Records(&[TenantProvision])),
    ("DELETE", "/admin/tenants/{tenant_id}", Records(&[TenantPurge])),
    ("PUT", "/admin/tenants/{tenant_id}/autonomous-policy", Records(&[TenantAutonomousPolicySet])),
    ("PUT", "/admin/tenants/{tenant_id}/workflow-retention", Records(&[TenantWorkflowRetentionSet])),
    ("PUT", "/admin/tenants/{tenant_id}/audit-retention", Records(&[TenantAuditRetentionSet])),
    ("PUT", "/admin/tenants/{tenant_id}/trash-retention", Records(&[TenantTrashRetentionSet])),
    ("POST", "/admin/trusted-keys", Records(&[AppTrustedKeyAdd])),
    ("DELETE", "/admin/trusted-keys/{key_id}", Records(&[AppTrustedKeyRevoke])),
];

/// 操作から決まりを引く索引。
pub(super) struct AuditMap(HashMap<&'static str, Vec<(&'static str, AuditRule)>>);

impl AuditMap {
    pub(super) fn new(rows: &[AuditRow]) -> Self {
        let mut map: HashMap<_, Vec<_>> = HashMap::new();
        for (method, path, rule) in rows {
            map.entry(*path).or_default().push((*method, *rule));
        }
        AuditMap(map)
    }

    pub(super) fn get(&self, method: &str, path: &str) -> Option<AuditRule> {
        let rules = self.0.get(path)?;
        rules.iter().find(|(m, _)| *m == method).map(|(_, r)| *r)
    }
}

/// 対応表の索引（1 度だけ作る）。
pub(super) fn audit_map() -> Arc<AuditMap> {
    static MAP: OnceLock<Arc<AuditMap>> = OnceLock::new();
    Arc::clone(MAP.get_or_init(|| Arc::new(AuditMap::new(AUDIT_ROWS))))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    const HOW: &str = "crates/api/src/server/audit_map.rs の AUDIT_ROWS";

    /// ルート表と対応表が両方向で一致し、理由と操作が空でないこと。
    #[test]
    fn audit_map_matches_route_table() {
        let routes: BTreeSet<(&str, &str)> = super::super::route_table()
            .iter()
            .flat_map(|d| d.methods.iter().map(|m| (*m, d.path)))
            .filter(|(m, _)| *m != "GET")
            .collect();
        let mut listed = BTreeSet::new();
        for (method, path, rule) in AUDIT_ROWS {
            assert!(
                listed.insert((*method, *path)),
                "{method} {path} が 2 行ある: {HOW} の片方を消す"
            );
            match rule {
                Records(actions) | RecordsEach(actions) => assert!(
                    !actions.is_empty(),
                    "{method} {path} の Records が空: {HOW} に、残す AuditAction を書く"
                ),
                NotRecorded(why) => assert!(
                    !why.trim().is_empty(),
                    "{method} {path} の理由が空: {HOW} に、監査に残さない理由を書く"
                ),
            }
        }
        let missing: Vec<_> = routes.difference(&listed).collect();
        assert!(
            missing.is_empty(),
            "監査の対応表に無い操作: {missing:?}。{HOW} に \
             (メソッド, パス, Records(&[残す AuditAction])) か \
             (メソッド, パス, NotRecorded(\"残さない理由\")) を足す"
        );
        let stale: Vec<_> = listed.difference(&routes).collect();
        assert!(
            stale.is_empty(),
            "ルート表に無い操作が監査の対応表に残っている: {stale:?}。{HOW} から消す"
        );
    }
}
