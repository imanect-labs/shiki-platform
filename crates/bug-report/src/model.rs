use crate::Error;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum BugReportStatus {
    Draft,
    PendingApproval,
    Queued,
    Held,
    Rejected,
    Cancelled,
    Sending,
    Sent,
    Failed,
    DeliveryUnknown,
}
impl BugReportStatus {
    /// 配送遷移は PR2 の内部 worker 用。利用者向けサービスからは実行不能。
    pub fn permits(self, next: Self) -> bool {
        use BugReportStatus::{
            Cancelled, DeliveryUnknown, Draft, Failed, Held, PendingApproval, Queued, Rejected,
            Sending, Sent,
        };
        matches!(
            (self, next),
            (Draft, PendingApproval | Queued | Held | Cancelled)
                | (PendingApproval, Queued | Rejected | Cancelled | Held)
                | (Queued, Sending | Cancelled | Held | PendingApproval)
                | (Sending, Sent | Failed | DeliveryUnknown)
                | (Failed, Queued)
                | (DeliveryUnknown, Sent | Failed)
                | (Held, Draft | Cancelled)
                | (Rejected, Draft)
        )
    }
}

/// 本文を共有しない報告に自動で入れる題名。
const CATEGORY_ONLY_TITLE: &str = "不具合報告（カテゴリのみ）";

/// 添付・会話参照・任意環境 JSON は受け取らない閉じた DTO。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ReportContent {
    pub category: Category,
    pub title: String,
    pub symptom: String,
    pub steps_tried: String,
    pub expected_behavior: String,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum Category {
    Bug,
    Usage,
    Other,
    /// 機能の要望。種別だけでは意味を成さないため、本文を共有できるときだけ受け付ける。
    FeatureRequest,
}
impl Category {
    /// 本文の共有（組織の許可と本人の同意）が無ければ受け付けない種別か。
    pub fn requires_content(self) -> bool {
        matches!(self, Self::FeatureRequest)
    }
}
impl ReportContent {
    pub fn validate(&self) -> Result<(), Error> {
        // 何も書いていない要望は、共有の設定と合わせてサービスが理由を分けて断る。
        if self.problem().is_some()
            || serde_json::to_vec(self).map_err(|_| Error::Invalid)?.len() > 16 * 1024
        {
            return Err(Error::Invalid);
        }
        Ok(())
    }
    /// 受け付けられない欄と理由（最初の 1 つ）。画面が欄の近くに出すために分ける。
    pub fn problem(&self) -> Option<(ReportField, ReportProblem)> {
        let fields = [
            (ReportField::Title, &self.title, 200),
            (ReportField::Symptom, &self.symptom, 2000),
            (ReportField::StepsTried, &self.steps_tried, 2000),
            (ReportField::ExpectedBehavior, &self.expected_behavior, 2000),
        ];
        if self.title.trim().is_empty() && !self.lacks_required_content() {
            return Some((ReportField::Title, ReportProblem::Empty));
        }
        fields
            .into_iter()
            .find_map(|(field, text, limit)| text_problem(text, limit).map(|p| (field, p)))
    }
    /// 本文が要る種別なのに、利用者が何も書いていないか。自動で入った題名は書いたものに数えない。
    pub(crate) fn lacks_required_content(&self) -> bool {
        self.category.requires_content()
            && matches!(self.title.trim(), "" | CATEGORY_ONLY_TITLE)
            && [&self.symptom, &self.steps_tried, &self.expected_behavior]
                .iter()
                .all(|text| text.trim().is_empty())
    }
    pub(crate) fn metadata_only(&self) -> Self {
        Self {
            category: self.category,
            title: CATEGORY_ONLY_TITLE.into(),
            symptom: String::new(),
            steps_tried: String::new(),
            expected_behavior: String::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct BugReportPolicy {
    pub enabled: bool,
    pub require_approval: bool,
    pub allow_content_sharing: bool,
    pub rev: i64,
}
impl Default for BugReportPolicy {
    fn default() -> Self {
        Self {
            enabled: true,
            require_approval: true,
            allow_content_sharing: false,
            rev: 0,
        }
    }
}
#[derive(Debug, Clone, Serialize, Deserialize, utoipa::ToSchema)]
pub struct BugReport {
    pub id: Uuid,
    pub reporter_id: String,
    pub status: BugReportStatus,
    pub rev: i64,
    pub submission_rev: i64,
    pub content: ReportContent,
}
#[derive(Debug, Clone, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
pub enum Command {
    Submit {
        policy_rev: i64,
        /// 未指定は同意とみなさない。断る理由を種別で分けるため、未指定のまま受け取る。
        consent: Option<bool>,
        notice_version: String,
    },
    Approve,
    Retry,
    Reject {
        reason: String,
    },
    Cancel,
    Reopen,
}

impl BugReportPolicy {
    /// 宛先が有効でも policy と本人の確認が先行する。disabled は常に held。
    pub fn submitted_status(&self, destination_available: bool) -> BugReportStatus {
        if !destination_available {
            BugReportStatus::Held
        } else if self.require_approval {
            BugReportStatus::PendingApproval
        } else {
            BugReportStatus::Queued
        }
    }
}

/// 一覧には本文を含めない。
#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct ReportSummary {
    pub id: Uuid,
    pub status: BugReportStatus,
    pub rev: i64,
    pub title: String,
    pub category: Category,
}
#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct ReportPage {
    pub items: Vec<ReportSummary>,
    pub next_cursor: Option<Uuid>,
}
#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct ReportDetail {
    pub report: BugReport,
    pub submission: Option<SubmissionDetail>,
}
#[derive(Debug, Deserialize, Serialize, utoipa::ToSchema)]
pub struct SubmissionDetail {
    pub content: ReportContent,
    pub content_consent: bool,
    pub sink_profile_id: String,
    pub sink_config_version: i64,
    pub notice_version: String,
    pub policy_rev: i64,
    pub consent_at: String,
    pub approved_by: Option<String>,
    pub approved_at: Option<String>,
    pub rejected_by: Option<String>,
    pub rejected_at: Option<String>,
    pub rejection_reason: Option<String>,
}
#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct ReporterPolicy {
    pub policy: BugReportPolicy,
    pub destination_available: bool,
    pub destination_version: Option<i64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ReportField {
    Title,
    Symptom,
    StepsTried,
    ExpectedBehavior,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReportProblem {
    Empty,
    TooLong { limit: usize },
    Secret,
    Link,
    Markup,
    Control,
}
impl ReportProblem {
    /// 利用者に見せる理由（欄の名前は画面が前に付ける）。
    pub fn message(self) -> String {
        match self {
            Self::Empty => "書いてください。".into(),
            Self::TooLong { limit } => format!("{limit}文字までにしてください。"),
            Self::Secret => "パスワードや API キーのような文字は書けません。".into(),
            Self::Link => "URL は書けません。".into(),
            Self::Markup => "「<」「>」と画像の記法は書けません。".into(),
            Self::Control => "使えない文字が入っています。書き直してください。".into(),
        }
    }
}
fn text_problem(text: &str, limit: usize) -> Option<ReportProblem> {
    if text.chars().count() > limit {
        return Some(ReportProblem::TooLong { limit });
    }
    if ["ghp_", "github_pat_", "-----BEGIN", "Bearer "]
        .iter()
        .any(|prefix| text.contains(prefix))
        || contains_api_key(text)
    {
        return Some(ReportProblem::Secret);
    }
    if text.contains("://") || text.contains("www.") {
        return Some(ReportProblem::Link);
    }
    if text.contains(['<', '>']) || text.contains("![") {
        return Some(ReportProblem::Markup);
    }
    text.chars()
        .any(|c| c.is_control() && c != '\n' && c != '\t')
        .then_some(ReportProblem::Control)
}

// キーの開始境界と接尾部の長さを確認し、disk-full 等の通常語を除外する。
fn contains_api_key(text: &str) -> bool {
    text.match_indices("sk-").any(|(index, _)| {
        let boundary = text[..index]
            .chars()
            .next_back()
            .is_none_or(|c| !c.is_ascii_alphanumeric() && c != '_' && c != '-');
        let length = text[index + 3..]
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
            .count();
        boundary && length >= 10
    })
}
