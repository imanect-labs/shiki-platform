//! 別名の候補。候補を挙げるだけで、箱は決して統合しない（同じ人かどうかは人が決める）。

use std::collections::{BTreeMap, BTreeSet};

use crate::check::CheckedDiagram;
use crate::model::Node;

/// AI が挙げた組のほかに、何を候補に足すか。図が何を表すかを知っている呼び出し側が選ぶ。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AliasRule {
    /// 足さない（AI が挙げた組だけ）。
    ProposedOnly,
    /// 名前の片方がもう片方の先頭と一致する組も足す（「阿部」と「阿部涼」。同じ名前の別の箱も含む）。
    ///
    /// **人物の図のときだけ選ぶ。** 業務の流れなどでは「申請」と「申請内容の確認」のような別のものまで挙がる。
    NamePrefix,
}

/// 候補の出どころ。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AliasOrigin {
    /// AI が挙げた。
    Proposed,
    /// 名前の先頭が一致する（[`AliasRule::NamePrefix`]）。
    NamePrefix,
}

/// 同じ人や物かもしれない箱の組。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AliasPair<'d> {
    pub first: &'d Node,
    pub second: &'d Node,
    pub origin: AliasOrigin,
}

impl CheckedDiagram {
    /// 別名の候補: AI が挙げた組（書かれた順）に、`rule` で選んだ組（箱の順）を足したもの。
    ///
    /// 同じ組は、箱の順が逆でも 1 回だけ返す。空白・全角半角の違いは [`quote_match::normalize`] で揃えて比べる。
    pub fn alias_candidates(&self, rule: AliasRule) -> Vec<AliasPair<'_>> {
        let d = self.diagram();
        let by_id: BTreeMap<&str, &Node> = d.nodes.iter().map(|n| (n.id.as_str(), n)).collect();
        let proposed = d.alias_candidates.iter().filter_map(|a| {
            Some(AliasPair {
                first: by_id.get(a.first.as_str())?,
                second: by_id.get(a.second.as_str())?,
                origin: AliasOrigin::Proposed,
            })
        });

        let compared = match rule {
            AliasRule::ProposedOnly => &[][..],
            AliasRule::NamePrefix => &d.nodes[..],
        };
        let names: Vec<(&Node, String)> = compared
            .iter()
            .map(|n| (n, quote_match::normalize(&n.name)))
            .filter(|(_, name)| !name.is_empty())
            .collect();
        let same_start = names.iter().enumerate().flat_map(|(i, (first, a))| {
            names[i + 1..]
                .iter()
                .filter(move |(_, b)| a.starts_with(b.as_str()) || b.starts_with(a.as_str()))
                .map(move |(second, _)| AliasPair {
                    first,
                    second,
                    origin: AliasOrigin::NamePrefix,
                })
        });

        let mut seen: BTreeSet<(&str, &str)> = BTreeSet::new();
        proposed
            .chain(same_start)
            .filter(|p| {
                let (a, b) = (p.first.id.as_str(), p.second.id.as_str());
                seen.insert((a.min(b), a.max(b)))
            })
            .collect()
    }
}
