//! 名前と id の長さの上限。

use super::ValidationError;
use crate::ir::WorkflowIr;

/// 誤りの文言に入れる名前の長さの上限（文字数）。
pub(super) const MAX_SHOWN_CHARS: usize = 100;

/// 誤りの文言に入れる名前を [`MAX_SHOWN_CHARS`] までに縮める。
pub(super) fn shorten(s: &str) -> std::borrow::Cow<'_, str> {
    match s.char_indices().nth(MAX_SHOWN_CHARS) {
        Some((end, _)) => format!("{}…", &s[..end]).into(),
        None => s.into(),
    }
}

/// ノード id と parent の長さの上限（バイト・超えたらこの誤りだけを返す。形の決まりの 64 文字は V2 が確かめる）。
const MAX_NODE_ID_BYTES: usize = 1024;

/// ノード id と parent の長さの上限の誤り。
pub(super) fn id_length_errors(ir: &WorkflowIr) -> Vec<ValidationError> {
    let too_long = |s: &&str| s.len() > MAX_NODE_ID_BYTES;
    let err = |code: &str, what: &str, id: &str| {
        ValidationError::new(
            code,
            format!("{what} が長すぎます（64 文字まで）: {}", shorten(id)),
        )
    };
    let mut errors = Vec::new();
    for n in &ir.nodes {
        if let Some(id) = Some(n.id.as_str()).filter(too_long) {
            errors.push(err("ir.bad_node_id", "ノード id", id));
        }
        if let Some(parent) = n.parent.as_deref().filter(too_long) {
            errors.push(err("ir.bad_region", "parent", parent));
        }
    }
    errors
}

#[cfg(test)]
mod tests {
    use super::super::{validate, Catalog};
    use super::*;
    use serde_json::json;

    /// ノード id は、形の決まりを超えたものも、長さの上限を超えたものも `ir.bad_node_id` で断る。
    #[test]
    fn node_ids_are_limited_in_length() {
        let errs = |len: usize| {
            let ir = json!({ "ir_version": 1, "name": "wf", "edges": [],
                "nodes": [{ "id": "n".repeat(len), "type": "control.join", "params": {} }] });
            validate(&ir, &Catalog::default()).err().unwrap_or_default()
        };
        assert!(errs(64).is_empty());
        for len in [65, MAX_NODE_ID_BYTES, MAX_NODE_ID_BYTES + 1] {
            let e = errs(len);
            assert_eq!(e.len(), 1, "{len}: {e:?}");
            assert_eq!(e[0].code, "ir.bad_node_id");
        }
        for len in [MAX_NODE_ID_BYTES, MAX_NODE_ID_BYTES + 1] {
            let ir = json!({ "ir_version": 1, "name": "wf", "edges": [], "nodes": [
                { "id": "a", "type": "control.join", "parent": "p".repeat(len), "params": {} }] });
            let e = validate(&ir, &Catalog::default()).unwrap_err();
            assert_eq!(e.len(), 1, "{len}: {e:?}");
            assert_eq!(e[0].code, "ir.bad_region");
        }
    }

    /// 誤りの文に入れる名前は上限の長さまでで、超えた分は省く。
    #[test]
    fn shown_names_are_limited_in_length() {
        let at = "名".repeat(MAX_SHOWN_CHARS);
        assert_eq!(shorten(&at), at);
        assert_eq!(shorten(&format!("{at}前")), format!("{at}…"));
    }
}
