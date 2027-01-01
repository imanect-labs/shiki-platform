//! 自律エージェントの承認 3 モード（#350）。
//!
//! Claude Code の権限モード（default / acceptEdits / bypassPermissions）に対応する 3 値を
//! thread 単位で持ち、既定は**承認必須**。モード→[`ApprovalPolicy`] の写像と、実行時の
//! 実効モード決定（org キャップ・設定者と実行者の一致検査）は**このファイルに集約**する。
//!
//! 不変条件:
//! - skill はモード（承認ポリシ）を緩められない（`opts.approval` に触れない・Task 6.9 の
//!   `apply_never_relaxes_approval_policy` を維持）。モード変更はユーザー（API）と org のみ。
//! - **緩和は実行者本人の同意に限る**: run はメッセージ投入時点のモードをスナップショットし
//!   （発話者はモードを見て投稿する＝同意）、実行中のモード変更は「厳格化は誰でも・緩和は
//!   run の actor が設定した場合のみ」有効（共有スレッドの別編集者が他人の権限で走る run の
//!   承認を緩められない・confused-deputy 防御）。
//! - org キャップ（`tenant.allow_autonomous_bypass=false`）下では bypass を選べない。API は
//!   明示エラーで弾き、実行時に残っていた bypass は承認必須へクランプして警告イベントを出す
//!   （黙って実行を続けない・黙って降格もしない）。

use agent_core::{ApprovalPolicy, ToolName};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

/// 自律 run の承認モード（thread 単位・実行中トグル可・#350）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum AutonomousMode {
    /// 承認必須（既定）: 全ての破壊系ツールが承認カードで止まる（= `deny_all` 相当）。
    #[default]
    RequireApproval,
    /// オート: 版管理で復元可能な書込と、隔離サンドボックス内のシェルを自動承認。不可逆・高影響
    /// （fs_delete / office.live_edit / drive.move）は承認を維持する。
    Auto,
    /// 全自動（危険）: 全ての要確認ツールを自動承認（= `allow_all`）。明示オプトインで、
    /// org 管理者ポリシで禁止できる。
    Bypass,
}

impl AutonomousMode {
    /// DB / API で共通の文字列表現。
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            AutonomousMode::RequireApproval => "require_approval",
            AutonomousMode::Auto => "auto",
            AutonomousMode::Bypass => "bypass",
        }
    }

    /// 文字列から閉集合へ（未知は None・fail-closed）。
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "require_approval" => Some(AutonomousMode::RequireApproval),
            "auto" => Some(AutonomousMode::Auto),
            "bypass" => Some(AutonomousMode::Bypass),
            _ => None,
        }
    }

    /// 許可の広さ（順序: 承認必須 < オート < 全自動）。実行中トグルの緩和/厳格化判定に使う。
    const fn permissiveness(self) -> u8 {
        match self {
            AutonomousMode::RequireApproval => 0,
            AutonomousMode::Auto => 1,
            AutonomousMode::Bypass => 2,
        }
    }

    /// モード→承認ポリシの写像（**単一の定義箇所**・#350）。
    ///
    /// read-only（web_search / web_fetch / web_translate / browser / doc_search）はどのモードでも止まらない（#350 決定）。
    /// doc_search 等は `requires_confirmation=false` で素通りし、egress の 3 つは自律版の
    /// 承認ゲート対象（Task 5.6）のため全モードで事前許可に含める（web_translate は
    /// docs/agent/web-translate.md §10 の決定 4）。
    #[must_use]
    pub fn approval_policy(self) -> ApprovalPolicy {
        /// 全モード共通の事前許可（read-only egress・#350 決定）。
        const READ_ONLY: [ToolName; 4] = [
            ToolName::WebSearch,
            ToolName::WebFetch,
            ToolName::WebTranslate,
            // 読む操作だけ。持ち出しになり得る操作はツール自身が拒否する（docs/agent/browser.md §6.1）。
            ToolName::Browser,
        ];
        /// オートで自動承認する「版管理で復元可能な書込」。不可逆・高影響（fs_delete /
        /// office.live_edit=開いているセッションへの即時注入）は含めない。
        /// 新規作成（csv.write / save_document / save_sheet・#381）は既存データを壊さず
        /// 削除で戻せるため、csv.write と同じ扱いにする。移動・名前変更（drive.move・#942）は
        /// 含めない: 共有フォルダへ移すと閲覧・RAG の可視範囲が広がって移し戻しても開示は取り消せず、
        /// ルートへ移すと継承していた権限が外れて戻せなくなることがある（human 決定）。全自動（bypass）は
        /// 他の不可逆ツールと同じく `allow_all` で自動承認する（明示オプトイン・org で禁止可）。
        /// Office Engine の編集（office.excel_edit / office.word_edit・#725）は office.edit と同じく
        /// 保存で新しい版になり版履歴から戻せるため含める（human 決定）。含めないと、オートでも
        /// 既存の Excel・Word の編集が承認カードで止まり、誰も押さなければ却下扱いで畳まれる。
        /// 見本からの作成（pptx.create）は含めない: 資料から引いた値と表を、資料とは見られる人の違う
        /// フォルダへ書き写すため、消しても開示は取り消せない。中身を人が見て 1 枚ごとに承認する（FR-8）。
        /// 全自動は drive.move と同じく自動承認する。
        const VERSIONED_WRITES: [ToolName; 11] = [
            ToolName::FsWrite,
            ToolName::FsEdit,
            ToolName::DocumentEdit,
            ToolName::SlideEdit,
            ToolName::CsvPatch,
            ToolName::CsvWrite,
            ToolName::OfficeEdit,
            ToolName::OfficeExcelEdit,
            ToolName::OfficeWordEdit,
            ToolName::SaveDocument,
            ToolName::SaveSheet,
        ];
        /// オートで自動承認する隔離実行。shell は gVisor の使い捨てサンドボックス内で走り、
        /// 届くのはその run の `/workspace` と egress 許可先だけで、ユーザーのドライブ・文書は
        /// 直接書き換えられない（code_interpreter と同じ境界）。止めると、オートでも計算・変換の
        /// 途中で承認カードが出て、誰も押さなければ却下扱いで run が止まる（human 決定・2026-11-15）。
        const ISOLATED_EXEC: [ToolName; 1] = [ToolName::Shell];
        match self {
            AutonomousMode::RequireApproval => {
                ApprovalPolicy::auto(READ_ONLY.iter().map(|t| t.as_str().to_string()))
            }
            AutonomousMode::Auto => ApprovalPolicy::auto(
                READ_ONLY
                    .iter()
                    .chain(VERSIONED_WRITES.iter())
                    .chain(ISOLATED_EXEC.iter())
                    .map(|t| t.as_str().to_string()),
            ),
            AutonomousMode::Bypass => ApprovalPolicy::allow_all(),
        }
    }
}

/// **システム領域ワークスペース**（#392）で事前許可する書込ツール。
///
/// 自動生成の `agent-workspace-<thread>` はドライブに見えず RAG にも載らない使い捨ての作業領域で、
/// `WorkspaceStore` が構造的にその直下へ封じ込めている（ユーザーの既存文書へは到達できない）。
/// 「作業メモを書くたびに人間の同意を取る」対象ではないため、モードに関係なく事前許可する
/// （`save_note`/`save_slide`/`save_csv` の下書きが確認ゲート不要なのと同じ扱い）。
///
/// **`fs_delete` は含めない**（証拠の消去は不可逆側）。明示的にフォルダを選んだ run では
/// この事前許可を**足さない**（可視・索引される場所なので従来どおり承認カードで止める）。
const SYSTEM_WORKSPACE_WRITES: [ToolName; 3] =
    [ToolName::FsWrite, ToolName::FsAppend, ToolName::FsEdit];

/// システム領域ワークスペースで事前許可するツール名（[`SYSTEM_WORKSPACE_WRITES`]）。
#[must_use]
pub fn system_workspace_writes() -> Vec<String> {
    SYSTEM_WORKSPACE_WRITES
        .iter()
        .map(|t| t.as_str().to_string())
        .collect()
}

/// 実効モードのクランプ理由（黙って降格せず、警告イベント/エラーで明示する・#350）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModeClamp {
    /// org 管理者ポリシで bypass（全自動）が禁止されている。
    OrgBypassForbidden,
    /// 実行中の緩和が run の actor 以外による設定だったため、スナップショットへ戻した。
    RelaxedByOtherUser,
}

impl ModeClamp {
    /// UI へ出す説明（FailureRecovery イベントの detail）。
    #[must_use]
    pub const fn detail(self) -> &'static str {
        match self {
            ModeClamp::OrgBypassForbidden => {
                "全自動（bypass）モードは組織ポリシで禁止されているため、承認必須で実行します。\
                 モードを変更してください。"
            }
            ModeClamp::RelaxedByOtherUser => {
                "承認モードの緩和は実行者本人の設定のみ有効です。この実行は投稿時のモードで続行します。"
            }
        }
    }
}

/// 実効モードを決める純関数（#350・run 開始時と実行中の各承認判定で共通に使う）。
///
/// - `snapshot`: メッセージ投入時点のモード（発話者が同意した水準）。
/// - `current` / `set_by`: thread の現在モードとその設定者（実行中トグル）。
/// - 厳格化（current が snapshot より狭い）は誰の設定でも即時有効。
/// - 緩和は `set_by == actor` の場合のみ有効（他人が緩めても actor の run には効かない）。
/// - bypass は `bypass_allowed=false` なら承認必須へクランプ（fail-closed）。
#[must_use]
pub fn effective_mode(
    snapshot: AutonomousMode,
    current: AutonomousMode,
    set_by: Option<&str>,
    actor: &str,
    bypass_allowed: bool,
) -> (AutonomousMode, Option<ModeClamp>) {
    let mut clamp = None;
    let mut mode = if current.permissiveness() <= snapshot.permissiveness() || set_by == Some(actor)
    {
        current
    } else {
        clamp = Some(ModeClamp::RelaxedByOtherUser);
        snapshot
    };
    if mode == AutonomousMode::Bypass && !bypass_allowed {
        mode = AutonomousMode::RequireApproval;
        clamp = Some(ModeClamp::OrgBypassForbidden);
    }
    (mode, clamp)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mode_roundtrip_and_default() {
        for m in [
            AutonomousMode::RequireApproval,
            AutonomousMode::Auto,
            AutonomousMode::Bypass,
        ] {
            assert_eq!(AutonomousMode::parse(m.as_str()), Some(m));
        }
        assert_eq!(AutonomousMode::parse("bogus"), None);
        // 既定は承認必須（#350 の決定・オート固定からの転換）。
        assert_eq!(AutonomousMode::default(), AutonomousMode::RequireApproval);
    }

    /// システム領域ワークスペースの事前許可（#392）は「使い捨ての作業メモの書込」だけを開ける。
    ///
    /// 承認必須モードに足しても `fs_delete` / `shell` / `office.live_edit` は止まったままであること
    /// （緩めた範囲が広がっていないことの回帰）。
    #[test]
    fn system_workspace_pre_authorization_is_limited_to_workspace_writes() {
        let extra = system_workspace_writes();
        assert_eq!(extra.len(), 3, "fs_write / fs_append / fs_edit のみ");
        for tool in ["fs_write", "fs_append", "fs_edit"] {
            assert!(extra.contains(&tool.to_string()), "{tool} は事前許可に含む");
        }
        for tool in ["fs_delete", "shell", "office.live_edit", "csv.patch"] {
            assert!(
                !extra.contains(&tool.to_string()),
                "{tool} は事前許可に含めない"
            );
        }

        // 承認必須モードへ合成しても、不可逆・高影響は止まる。
        let mut policy = AutonomousMode::RequireApproval.approval_policy();
        policy.auto_approve.extend(extra);
        assert!(policy.is_pre_authorized("fs_write"));
        assert!(policy.is_pre_authorized("fs_append"));
        assert!(policy.is_pre_authorized("fs_edit"));
        for tool in ["fs_delete", "shell", "office.live_edit", "document.edit"] {
            assert!(
                !policy.is_pre_authorized(tool),
                "{tool} はシステム領域でも承認必須のまま"
            );
        }
    }

    #[test]
    fn require_approval_gates_all_destructive_tools() {
        let p = AutonomousMode::RequireApproval.approval_policy();
        for tool in [
            "fs_write",
            "fs_edit",
            "fs_delete",
            "shell",
            "document.edit",
            "slide.edit",
            "csv.patch",
            "csv.write",
            "office.edit",
            "office.excel_edit",
            "office.word_edit",
            "office.live_edit",
            "save_document",
            "save_sheet",
            "pptx.create",
            "drive.move",
        ] {
            assert!(!p.is_pre_authorized(tool), "{tool} は承認必須で止まること");
        }
        // read-only（egress）はどのモードでも止まらない（#350 決定）。
        assert!(p.is_pre_authorized("web_search"));
        assert!(p.is_pre_authorized("web_fetch"));
        assert!(p.is_pre_authorized("web_translate"));
        assert!(p.is_pre_authorized("browser"));
    }

    #[test]
    fn auto_allows_versioned_writes_but_keeps_irreversible_gated() {
        let p = AutonomousMode::Auto.approval_policy();
        for tool in [
            "fs_write",
            "fs_edit",
            "document.edit",
            "slide.edit",
            "csv.patch",
            "csv.write",
            "office.edit",
            "office.excel_edit",
            "office.word_edit",
            "save_document",
            "save_sheet",
            "shell",
        ] {
            assert!(p.is_pre_authorized(tool), "{tool} はオートで自動承認");
        }
        // drive.move は移動で可視範囲・継承権限が変わり取り消せないことがあるため承認維持（#942）。
        // 試運転（try_workflow・T04）は本人の権限で書込・送信・レコードの作成を本当に起こすので、オートでも承認を残す。
        for tool in [
            "fs_delete",
            "office.live_edit",
            "drive.move",
            // 資料の値を、見られる人の違うフォルダへ書き写しうる。
            "pptx.create",
            "try_workflow",
        ] {
            assert!(!p.is_pre_authorized(tool), "{tool} は不可逆のため承認維持");
        }
        assert!(!AutonomousMode::RequireApproval
            .approval_policy()
            .is_pre_authorized("try_workflow"));
    }

    #[test]
    fn bypass_allows_everything() {
        let p = AutonomousMode::Bypass.approval_policy();
        assert!(p.is_pre_authorized("shell"));
        assert!(p.is_pre_authorized("fs_delete"));
        // 全自動は試運転も承認カードなしで動かす（明示オプトインの既存の意味のまま・T04）。
        assert!(p.is_pre_authorized("try_workflow"));
    }

    #[test]
    fn effective_mode_honors_tightening_by_anyone() {
        // 他人による厳格化は即時有効（安全側は誰でも締められる）。
        let (m, clamp) = effective_mode(
            AutonomousMode::Bypass,
            AutonomousMode::RequireApproval,
            Some("bob"),
            "alice",
            true,
        );
        assert_eq!(m, AutonomousMode::RequireApproval);
        assert_eq!(clamp, None);
    }

    #[test]
    fn effective_mode_rejects_relaxation_by_other_user() {
        // 他人による緩和はスナップショットへ戻す（confused-deputy 防御）。
        let (m, clamp) = effective_mode(
            AutonomousMode::RequireApproval,
            AutonomousMode::Bypass,
            Some("bob"),
            "alice",
            true,
        );
        assert_eq!(m, AutonomousMode::RequireApproval);
        assert_eq!(clamp, Some(ModeClamp::RelaxedByOtherUser));
        // 本人による緩和は有効。
        let (m, clamp) = effective_mode(
            AutonomousMode::RequireApproval,
            AutonomousMode::Auto,
            Some("alice"),
            "alice",
            true,
        );
        assert_eq!(m, AutonomousMode::Auto);
        assert_eq!(clamp, None);
    }

    #[test]
    fn effective_mode_clamps_bypass_when_org_forbids() {
        // org キャップ下の bypass は承認必須へクランプ＋理由を返す（黙って降格しない）。
        let (m, clamp) = effective_mode(
            AutonomousMode::Bypass,
            AutonomousMode::Bypass,
            Some("alice"),
            "alice",
            false,
        );
        assert_eq!(m, AutonomousMode::RequireApproval);
        assert_eq!(clamp, Some(ModeClamp::OrgBypassForbidden));
    }
}
