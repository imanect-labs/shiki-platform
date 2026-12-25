//! 公式スキルの「こう頼めます」（ストアでの見せ方）。
//!
//! スキルの本体（手順書・使うツール）は `sdk/first-party-skills/` にあり、署名つきの import でレジストリに載る
//! （配布の経路はここでは持たない）。ここは名前で結んで、ストアに出す例文・分類・読むもの・外へ送るものだけを持つ。
//! レジストリに無い名前の案内は、画面が出さない（入っていないスキルを入っているように見せない）。

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::search::matches_query;
use crate::CatalogError;

/// 公式スキル 1 つの案内。
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct SkillGuide {
    /// レジストリの名前（`sdk/first-party-skills/<name>`）。
    pub name: String,
    pub title: String,
    pub summary: String,
    /// 目的（書く・調べる・確かめる・つなぐ）。
    pub category: String,
    /// 「こう頼めます」の例文（チャットにそのまま送れる文）。
    pub examples: Vec<String>,
    /// 読むもの（例: 渡したファイル・Web ページ）。
    #[serde(default)]
    pub reads: Vec<String>,
    /// 外へ送るもの（無ければ空）。
    #[serde(default)]
    pub sends: Vec<String>,
}

impl SkillGuide {
    pub fn matches(&self, q: &str) -> bool {
        let mut fields: Vec<&str> = vec![&self.name, &self.title, &self.summary, &self.category];
        fields.extend(self.examples.iter().map(String::as_str));
        matches_query(&fields, q)
    }
}

pub(crate) fn load(json: &str) -> Result<Vec<SkillGuide>, CatalogError> {
    let guides: Vec<SkillGuide> = serde_json::from_str(json)
        .map_err(|e| CatalogError::Invalid(format!("skill-guides.json: {e}")))?;
    for g in &guides {
        if g.examples.is_empty() {
            return Err(CatalogError::Invalid(format!(
                "{}: 例文がありません",
                g.name
            )));
        }
    }
    Ok(guides)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loads_and_matches() {
        let g = load(r#"[{"name":"minutes","title":"議事録まとめ","summary":"s","category":"書く","examples":["この会議メモを議事録にして"]}]"#).unwrap();
        assert!(g[0].matches("議事録"));
        assert!(g[0].matches("会議メモ"));
        assert!(!g[0].matches("翻訳"));
        assert!(
            load(r#"[{"name":"x","title":"t","summary":"s","category":"c","examples":[]}]"#)
                .is_err()
        );
        assert!(load("{").is_err());
    }
}
