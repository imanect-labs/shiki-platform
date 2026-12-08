//! ワークフローのひな形（自分用にコピーして使う）。
//!
//! 同梱の形は `content/workflows/<id>.json`。IR は `POST /workflows` の `ir` にそのまま渡す形で、コピーした人の
//! 権限で保存の口（V1〜V7 の検証）を通る。有効にするまでは動かない（同意の計画 → 有効化は既存の口）。

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::search::matches_query;
use crate::{CatalogError, PUBLISHER};

/// きっかけの種類（IR の trigger の kind と同じ語）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum FlowTriggerKind {
    /// 決まった時刻。
    Schedule,
    /// 出来事（ファイルの追加など）。
    Event,
    /// 手で実行（ボタン・チャット）。
    Interactive,
}

/// きっかけ（種類と、人が読む説明）。
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct FlowTrigger {
    pub kind: FlowTriggerKind,
    /// 例: 「毎週月曜 9:00」
    pub label: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct WorkflowMeta {
    id: String,
    title: String,
    summary: String,
    description: String,
    category: String,
    #[serde(default)]
    tags: Vec<String>,
    trigger: FlowTrigger,
    steps: Vec<String>,
    result: String,
    #[serde(default)]
    connections: Vec<String>,
    #[serde(default)]
    setup: Vec<String>,
    ir: serde_json::Value,
}

/// 同梱のワークフローのひな形 1 件。
#[derive(Debug, Clone)]
pub struct WorkflowTemplate {
    meta: WorkflowMeta,
}

/// 一覧の 1 件（きっかけ → 手順 → 結果の流れ）。
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct WorkflowTemplateSummary {
    pub id: String,
    pub title: String,
    pub summary: String,
    pub category: String,
    pub tags: Vec<String>,
    pub publisher: &'static str,
    pub trigger: FlowTrigger,
    /// 手順（人が読む短い文）。
    pub steps: Vec<String>,
    /// 結果（何ができあがるか）。
    pub result: String,
    /// 使うもの（ドライブ・AI・通知など）。
    pub connections: Vec<String>,
    /// 宣言するスコープ（権限の天井・有効にするときに同意する）。
    pub declared_scopes: Vec<String>,
    /// コピーした後に自分で決めること。
    pub setup: Vec<String>,
    /// `POST /workflows` の `ir` にそのまま渡す IR（一覧の見本もこれを描く）。
    #[schema(value_type = Object)]
    pub ir: serde_json::Value,
}

/// 詳細（IR つき）。
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct WorkflowTemplateDetail {
    #[serde(flatten)]
    pub summary: WorkflowTemplateSummary,
    pub description: String,
}

impl WorkflowTemplate {
    pub(crate) fn load(json: &str) -> Result<Self, CatalogError> {
        let meta: WorkflowMeta = serde_json::from_str(json)
            .map_err(|e| CatalogError::Invalid(format!("workflow: {e}")))?;
        if !meta.ir.is_object() {
            return Err(CatalogError::Invalid(format!(
                "{}: ir がありません",
                meta.id
            )));
        }
        if meta.steps.is_empty() {
            return Err(CatalogError::Invalid(format!(
                "{}: 手順がありません",
                meta.id
            )));
        }
        Ok(WorkflowTemplate { meta })
    }

    pub fn id(&self) -> &str {
        &self.meta.id
    }

    /// IR（テストと詳細で使う）。
    pub fn ir(&self) -> &serde_json::Value {
        &self.meta.ir
    }

    /// 検索語に合うか（題・説明・分類・タグ・手順・使うもの）。
    pub fn matches(&self, q: &str) -> bool {
        let m = &self.meta;
        let mut fields: Vec<&str> = vec![
            &m.title,
            &m.summary,
            &m.description,
            &m.category,
            &m.result,
            &m.trigger.label,
        ];
        fields.extend(m.tags.iter().map(String::as_str));
        fields.extend(m.steps.iter().map(String::as_str));
        fields.extend(m.connections.iter().map(String::as_str));
        matches_query(&fields, q)
    }

    pub fn summary(&self) -> WorkflowTemplateSummary {
        let m = &self.meta;
        WorkflowTemplateSummary {
            id: m.id.clone(),
            title: m.title.clone(),
            summary: m.summary.clone(),
            category: m.category.clone(),
            tags: m.tags.clone(),
            publisher: PUBLISHER,
            trigger: m.trigger.clone(),
            steps: m.steps.clone(),
            result: m.result.clone(),
            connections: m.connections.clone(),
            declared_scopes: m.ir["declared_scopes"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(|s| s.as_str().map(str::to_string))
                        .collect()
                })
                .unwrap_or_default(),
            setup: m.setup.clone(),
            ir: m.ir.clone(),
        }
    }

    pub fn detail(&self) -> WorkflowTemplateDetail {
        WorkflowTemplateDetail {
            summary: self.summary(),
            description: self.meta.description.clone(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const META: &str = r#"{"id":"w","title":"週報","summary":"s","description":"d","category":"共通",
        "tags":["週報"],"trigger":{"kind":"schedule","label":"毎週月曜 9:00"},
        "steps":["先週のノートを集める","AI が下書き"],"result":"週報の下書き","connections":["ドライブ","AI"],
        "setup":["保存するフォルダ"],"ir":{"declared_scopes":["storage.read","llm.invoke"]}}"#;

    #[test]
    fn loads_and_summarizes() {
        let w = WorkflowTemplate::load(META).unwrap();
        let s = w.summary();
        assert_eq!(s.declared_scopes, vec!["storage.read", "llm.invoke"]);
        assert_eq!(s.trigger.kind, FlowTriggerKind::Schedule);
        assert_eq!(w.detail().summary.ir["declared_scopes"][0], "storage.read");
        assert!(w.matches("月曜"));
        assert!(w.matches("ドライブ 下書き"));
        assert!(!w.matches("契約"));
    }

    #[test]
    fn rejects_missing_ir_or_steps() {
        assert!(WorkflowTemplate::load(&META.replace(r#""ir":{"#, r#""ir":[],"x":{"#)).is_err());
        assert!(WorkflowTemplate::load(&META.replace(
            r#""steps":["先週のノートを集める","AI が下書き"]"#,
            r#""steps":[]"#
        ))
        .is_err());
        assert!(WorkflowTemplate::load("{}").is_err());
    }
}
