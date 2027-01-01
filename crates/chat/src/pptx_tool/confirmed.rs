//! 検査に通って確定した中身。承認の画面が表示し、承認の後はここからそのまま作る。
//!
//! 画面（`web/src/components/chat/pptx-approval-summary.tsx`）が読む形でもあるので、項目を変えたら合わせる。

use std::collections::BTreeSet;

use office::pptx::{
    NamedValue, PptxCheck, PptxContent, PptxSources, SlotPicture, SlotTable, SlotText,
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::numbers::numbers;

/// 値の出どころ。会話から写した値は、AI の書き写しなので画面で分けて見せる。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Origin {
    Data,
    Conversation,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(super) struct ConfirmedText {
    pub slot: String,
    pub text: String,
    /// 資料の値にも会話の値にも無い数字（知らせるだけで、止めない）。
    pub unsourced: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(super) struct ConfirmedValue {
    pub name: String,
    pub value: String,
    /// 値を入れた後の、紙の上の文（入る箇所ごと）。
    pub shown: Vec<String>,
    pub origin: Origin,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(super) struct ConfirmedPicture {
    pub slot: String,
    pub node_id: Uuid,
    pub alt: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(super) struct DataRef {
    pub node_id: Uuid,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(super) struct Confirmed {
    pub template_id: Uuid,
    pub page: i64,
    pub name: String,
    pub parent_id: Option<Uuid>,
    pub data: Option<DataRef>,
    pub texts: Vec<ConfirmedText>,
    pub values: Vec<ConfirmedValue>,
    pub tables: Vec<SlotTable>,
    pub pictures: Vec<ConfirmedPicture>,
    pub notes: Vec<String>,
    pub sources: PptxSources,
}

impl Confirmed {
    /// `from_data` は、資料の SQL から来た値の名前。
    pub(super) fn new(
        template_id: Uuid,
        name: String,
        parent_id: Option<Uuid>,
        data: Option<(Uuid, String)>,
        checked: PptxCheck,
        from_data: &BTreeSet<String>,
    ) -> Self {
        let PptxCheck {
            notes,
            content,
            sources,
            ..
        } = checked;
        let known: BTreeSet<String> = content
            .values
            .iter()
            .map(|v| v.value.as_str())
            .chain(
                content
                    .tables
                    .iter()
                    .flat_map(|t| t.rows.iter().flatten().map(String::as_str)),
            )
            .flat_map(numbers)
            .collect();
        Confirmed {
            template_id,
            page: content.page,
            name,
            parent_id,
            data: data.map(|(node_id, name)| DataRef { node_id, name }),
            texts: content
                .texts
                .into_iter()
                .map(|t| ConfirmedText {
                    unsourced: numbers(&t.text)
                        .into_iter()
                        .filter(|n| !known.contains(n))
                        .collect(),
                    slot: t.slot,
                    text: t.text,
                })
                .collect(),
            values: content
                .values
                .into_iter()
                .map(|v| ConfirmedValue {
                    origin: if from_data.contains(&v.name) {
                        Origin::Data
                    } else {
                        Origin::Conversation
                    },
                    name: v.name,
                    value: v.value,
                    shown: v.shown,
                })
                .collect(),
            tables: content.tables,
            pictures: content
                .pictures
                .into_iter()
                .map(|p| ConfirmedPicture {
                    slot: p.slot,
                    node_id: p.node_id,
                    alt: p.alt,
                })
                .collect(),
            notes,
            sources,
        }
    }

    /// 枠に入れる中身。
    pub(super) fn content(&self) -> PptxContent {
        PptxContent {
            page: self.page,
            texts: self
                .texts
                .iter()
                .map(|t| SlotText {
                    slot: t.slot.clone(),
                    text: t.text.clone(),
                })
                .collect(),
            tables: self.tables.clone(),
            values: self
                .values
                .iter()
                .map(|v| NamedValue {
                    name: v.name.clone(),
                    value: v.value.clone(),
                    shown: Vec::new(),
                })
                .collect(),
            pictures: self
                .pictures
                .iter()
                .map(|p| SlotPicture {
                    slot: p.slot.clone(),
                    node_id: p.node_id,
                    alt: p.alt.clone(),
                })
                .collect(),
        }
    }
}
