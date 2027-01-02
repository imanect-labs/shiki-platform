//! 保存先の書き方（省略・トップ・フォルダー指定）。
//!
//! 「場所を書かなかった」と「ドライブのトップを選んだ」は、`Option<Uuid>` ではどちらも `None` になり区別できない。
//! 保存の入口はこの型で受け、実際にどこへ入れるかは
//! `StorageService::resolve_destination` の 1 か所だけで決める。

use serde::{Deserialize, Deserializer};
use uuid::Uuid;

/// ファイルの保存先。
///
/// JSON では `"root"` がトップ、`null` と省略（フィールドに `#[serde(default)]` を付ける）が省略、UUID がフォルダー。
/// それ以外は誤りにする。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SaveDestination {
    /// 保存先が書かれていない。
    #[default]
    Omitted,
    /// ドライブのトップを選んだ。
    Top,
    /// このフォルダーを選んだ。
    Folder(Uuid),
}

impl SaveDestination {
    /// トップの明示を表す文字。
    pub const TOP: &'static str = "root";

    /// すでに決まっている置き場所（`node.parent_id`）。`None` は省略ではなくトップ。
    #[must_use]
    pub fn at(parent_id: Option<Uuid>) -> Self {
        parent_id.map_or(SaveDestination::Top, SaveDestination::Folder)
    }
}

/// トップの明示を表せない入力から作る。`None` は省略（JSON の `null` と同じ）。置き場所が決まっているときは
/// [`SaveDestination::at`] を使う。
impl From<Option<Uuid>> for SaveDestination {
    fn from(parent_id: Option<Uuid>) -> Self {
        parent_id.map_or(SaveDestination::Omitted, SaveDestination::Folder)
    }
}

impl<'de> Deserialize<'de> for SaveDestination {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        match Option::<String>::deserialize(d)?.as_deref() {
            None => Ok(SaveDestination::Omitted),
            Some(Self::TOP) => Ok(SaveDestination::Top),
            Some(s) => Uuid::parse_str(s)
                .map(SaveDestination::Folder)
                .map_err(serde::de::Error::custom),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::StorageService;
    use serde_json::json;

    #[derive(Deserialize)]
    struct Req {
        #[serde(default)]
        parent_id: SaveDestination,
    }

    /// 省略と `null` は省略、`"root"` はトップ、UUID はフォルダーとして読み、ほかの文字は断る。
    #[test]
    fn json_tells_omitted_from_top() {
        let id = Uuid::new_v4();
        for (raw, want) in [
            (json!({}), SaveDestination::Omitted),
            (json!({ "parent_id": null }), SaveDestination::Omitted),
            (json!({ "parent_id": "root" }), SaveDestination::Top),
            (json!({ "parent_id": id }), SaveDestination::Folder(id)),
        ] {
            assert_eq!(serde_json::from_value::<Req>(raw).unwrap().parent_id, want);
        }
        for bad in [json!(""), json!("top"), json!(1)] {
            assert!(serde_json::from_value::<Req>(json!({ "parent_id": bad })).is_err());
        }
    }

    /// 書かれていない `None` は省略、決まっている置き場所の `None` はトップ。
    #[test]
    fn none_is_omitted_unless_it_is_a_known_place() {
        let id = Uuid::new_v4();
        assert_eq!(SaveDestination::from(None), SaveDestination::Omitted);
        assert_eq!(SaveDestination::at(None), SaveDestination::Top);
        assert_eq!(SaveDestination::from(Some(id)), SaveDestination::Folder(id));
        assert_eq!(SaveDestination::at(Some(id)), SaveDestination::Folder(id));
    }

    /// 省略もトップもドライブのトップに入る。
    #[test]
    fn omitted_and_top_both_resolve_to_the_top() {
        let id = Uuid::new_v4();
        for (dest, want) in [
            (SaveDestination::Omitted, None),
            (SaveDestination::Top, None),
            (SaveDestination::Folder(id), Some(id)),
        ] {
            assert_eq!(StorageService::resolve_destination(dest), want);
        }
    }
}
