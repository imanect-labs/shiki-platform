//! ストアの imanect 提供カタログ（#1482）。
//!
//! テンプレート（スライド・ノート・テーブル）・ワークフローのひな形・公式スキルの案内を、バイナリに同梱して出す。
//! テナントのデータに触れない読み取り専用の中身で、実行時に外から取らない（PIT-33）。作るのは呼ぶ人の権限で既存の
//! 作成の口（`POST /slides`・`/notes`・`/data/tables`・`/workflows`）が行い、ここは作るための中身を返すだけ
//! （認可の単一チョークポイントを迂回しない）。
//!
//! 同梱の中身の誤りは [`Catalog::bundled`] のテストで止める（テーブルの形は data の検証、IR は保存の検証を通す）。

mod search;
mod skill_guide;
mod template;
pub mod theme;
mod workflow;

use std::sync::OnceLock;

pub use search::matches_query;
pub use skill_guide::SkillGuide;
pub use template::{
    SlidePage, Template, TemplateBody, TemplateDetail, TemplateFormat, TemplatePreview,
    TemplateSummary,
};
pub use theme::Theme;
pub use workflow::{
    FlowTrigger, FlowTriggerKind, WorkflowTemplate, WorkflowTemplateDetail, WorkflowTemplateSummary,
};

/// 提供元の表示名。
pub const PUBLISHER: &str = "imanect";

/// 同梱の中身の誤り（テストで止める・起動では起きない）。
#[derive(Debug, thiserror::Error)]
pub enum CatalogError {
    #[error("同梱のカタログが不正です: {0}")]
    Invalid(String),
}

/// 同梱のテンプレート（説明・本文）。
macro_rules! template {
    ($dir:literal, $body:literal) => {
        (
            include_str!(concat!("../content/templates/", $dir, "/template.json")),
            include_str!(concat!("../content/templates/", $dir, "/", $body)),
        )
    };
    ($dir:literal) => {
        (
            include_str!(concat!("../content/templates/", $dir, "/template.json")),
            "",
        )
    };
}

/// 同梱のテンプレート（表示順）。
const TEMPLATES: &[(&str, &str)] = &[
    template!("proposal-deck", "body.html"),
    template!("quarterly-report", "body.html"),
    template!("project-kickoff", "body.html"),
    template!("meeting-minutes", "body.md"),
    template!("weekly-report", "body.md"),
    template!("project-brief", "body.md"),
    template!("deal-pipeline"),
    template!("budget-tracker"),
    template!("inquiry-log"),
    // スライドの追加分（#2048）。「すべて」の先頭 6 件はスライド 3・ノート 3 のまま見せたいので末尾に置く。
    template!("company-profile", "body.html"),
    template!("monthly-report", "body.html"),
    template!("training-session", "body.html"),
    template!("project-retrospective", "body.html"),
];

/// 同梱のワークフローのひな形（表示順）。
const WORKFLOWS: &[&str] = &[
    include_str!("../content/workflows/weekly-report-draft.json"),
    include_str!("../content/workflows/contract-batch-review.json"),
    include_str!("../content/workflows/inquiry-reply-draft.json"),
    include_str!("../content/workflows/contract-check.json"),
    include_str!("../content/workflows/minutes-summary.json"),
];

/// 公式スキルの案内。
const SKILL_GUIDES: &str = include_str!("../content/skill-guides.json");

/// ストアのカタログ。
#[derive(Debug)]
pub struct Catalog {
    templates: Vec<Template>,
    workflows: Vec<WorkflowTemplate>,
    skill_guides: Vec<SkillGuide>,
}

impl Catalog {
    /// 同梱のカタログ（初回に読み込み、以後は同じものを返す）。
    ///
    /// 中身はコンパイル時に決まり、読み込めることはテストで固定する。読み込めなければ空のカタログを返し、
    /// ログに残す（ストア以外を巻き込んで起動を止めない）。
    pub fn bundled() -> &'static Catalog {
        static CATALOG: OnceLock<Catalog> = OnceLock::new();
        CATALOG.get_or_init(|| {
            Catalog::load().unwrap_or_else(|e| {
                tracing::error!(error = %e, "ストアの同梱カタログを読み込めません（空のカタログで続けます）");
                Catalog {
                    templates: Vec::new(),
                    workflows: Vec::new(),
                    skill_guides: Vec::new(),
                }
            })
        })
    }

    /// 同梱の中身を読み込む（ID の重なりも誤り）。
    pub fn load() -> Result<Catalog, CatalogError> {
        let templates = TEMPLATES
            .iter()
            .map(|(meta, body)| Template::load(meta, body))
            .collect::<Result<Vec<_>, _>>()?;
        let workflows = WORKFLOWS
            .iter()
            .map(|json| WorkflowTemplate::load(json))
            .collect::<Result<Vec<_>, _>>()?;
        let skill_guides = skill_guide::load(SKILL_GUIDES)?;
        ensure_unique(templates.iter().map(Template::id))?;
        ensure_unique(workflows.iter().map(WorkflowTemplate::id))?;
        ensure_unique(skill_guides.iter().map(|g| g.name.as_str()))?;
        Ok(Catalog {
            templates,
            workflows,
            skill_guides,
        })
    }

    /// テンプレートの一覧（形式と検索語で絞る）。
    pub fn templates(&self, format: Option<TemplateFormat>, q: &str) -> Vec<TemplateSummary> {
        self.templates
            .iter()
            .filter(|t| format.is_none_or(|f| t.format() == f))
            .filter(|t| t.matches(q))
            .map(Template::summary)
            .collect()
    }

    /// テンプレートの詳細（スライドは配色を当てる）。
    pub fn template(&self, id: &str, theme: Option<&str>) -> Option<TemplateDetail> {
        self.templates
            .iter()
            .find(|t| t.id() == id)
            .map(|t| t.detail(theme))
    }

    /// ワークフローのひな形の一覧（検索語で絞る）。
    pub fn workflows(&self, q: &str) -> Vec<WorkflowTemplateSummary> {
        self.workflows
            .iter()
            .filter(|w| w.matches(q))
            .map(WorkflowTemplate::summary)
            .collect()
    }

    /// ワークフローのひな形の詳細（IR つき）。
    pub fn workflow(&self, id: &str) -> Option<WorkflowTemplateDetail> {
        self.workflows
            .iter()
            .find(|w| w.id() == id)
            .map(WorkflowTemplate::detail)
    }

    /// 公式スキルの案内（検索語で絞る）。
    pub fn skill_guides(&self, q: &str) -> Vec<SkillGuide> {
        self.skill_guides
            .iter()
            .filter(|g| g.matches(q))
            .cloned()
            .collect()
    }

    /// 同梱のワークフローのひな形（テストで IR を検証する）。
    pub fn workflow_templates(&self) -> &[WorkflowTemplate] {
        &self.workflows
    }
}

fn ensure_unique<'a>(ids: impl Iterator<Item = &'a str>) -> Result<(), CatalogError> {
    let mut seen = std::collections::HashSet::new();
    for id in ids {
        if !seen.insert(id) {
            return Err(CatalogError::Invalid(format!("ID が重なっています: {id}")));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ensure_unique_detects_duplicates() {
        assert!(ensure_unique(["a", "b"].into_iter()).is_ok());
        assert!(ensure_unique(["a", "a"].into_iter()).is_err());
    }
}
