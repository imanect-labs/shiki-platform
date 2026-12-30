//! 判断の間だけ持つ木。PC・Drive・台帳を同じ形で持ち、操作を決めるたびに動かす。
//!
//! 親を番号で指すので、フォルダの移動は中身の件数に関わらず 1 回で済む。

use std::collections::HashMap;

use crate::names::fold;
use crate::path::RelPath;

/// 根（同期するフォルダそのもの）の番号。どの木でも 0。
pub(crate) const ROOT: usize = 0;

/// まだどの項目にも結び付いていない。
pub(crate) const UNOWNED: usize = usize::MAX;

#[derive(Debug)]
struct Node {
    parent: usize,
    name: Box<str>,
    folded: Box<str>,
    owner: usize,
    children: usize,
    /// 親が空かどうかを見るときに、数えない。
    ignored: bool,
}

#[derive(Debug)]
pub(crate) struct Tree {
    nodes: Vec<Node>,
    /// 親と、[`fold`] した名前 → そこにあるもの。PC で同じ場所に置けないものが同じ枠に入る。
    slots: HashMap<(usize, Box<str>), Vec<usize>>,
}

impl Tree {
    pub(crate) fn new() -> Self {
        let root = Node {
            parent: ROOT,
            name: "".into(),
            folded: "".into(),
            owner: ROOT,
            children: 0,
            ignored: false,
        };
        Self {
            nodes: vec![root],
            slots: HashMap::new(),
        }
    }

    /// 一覧から作る。返す番号は `paths` の順（1 から）。`paths` は親が先に並んでいて、[`crate::input::is_tree`]
    /// を満たすこと。
    pub(crate) fn build<'a>(paths: impl Iterator<Item = &'a RelPath>) -> Self {
        let mut tree = Self::new();
        let mut by_path: HashMap<&str, usize> = HashMap::new();
        for path in paths {
            let parent = path
                .parent()
                .and_then(|p| by_path.get(p))
                .copied()
                .unwrap_or(ROOT);
            let node = tree.add(parent, path.name(), UNOWNED);
            by_path.insert(path.as_str(), node);
        }
        tree
    }

    pub(crate) fn len(&self) -> usize {
        self.nodes.len()
    }

    pub(crate) fn add(&mut self, parent: usize, name: &str, owner: usize) -> usize {
        let folded: Box<str> = fold(name).into();
        let node = self.nodes.len();
        self.nodes.push(Node {
            parent,
            name: name.into(),
            folded,
            owner,
            children: 0,
            ignored: false,
        });
        self.attach(node);
        node
    }

    fn attach(&mut self, node: usize) {
        let (parent, folded) = (self.nodes[node].parent, self.nodes[node].folded.clone());
        self.slots.entry((parent, folded)).or_default().push(node);
        self.nodes[parent].children += usize::from(!self.nodes[node].ignored);
    }

    /// 木から外す。
    pub(crate) fn detach(&mut self, node: usize) {
        let (parent, folded) = (self.nodes[node].parent, self.nodes[node].folded.clone());
        if let Some(slot) = self.slots.get_mut(&(parent, folded)) {
            slot.retain(|n| *n != node);
        }
        self.nodes[parent].children -= usize::from(!self.nodes[node].ignored);
    }

    pub(crate) fn relocate(&mut self, node: usize, parent: usize, name: &str) {
        self.detach(node);
        self.nodes[node].parent = parent;
        self.nodes[node].name = name.into();
        self.nodes[node].folded = fold(name).into();
        self.attach(node);
    }

    /// 親が空かどうかを見るときに、数えないことにする。
    pub(crate) fn ignore(&mut self, node: usize) {
        self.detach(node);
        self.nodes[node].ignored = true;
        self.attach(node);
    }

    pub(crate) fn owner(&self, node: usize) -> usize {
        self.nodes[node].owner
    }

    pub(crate) fn set_owner(&mut self, node: usize, owner: usize) {
        self.nodes[node].owner = owner;
    }

    pub(crate) fn parent(&self, node: usize) -> usize {
        self.nodes[node].parent
    }

    pub(crate) fn name(&self, node: usize) -> &str {
        &self.nodes[node].name
    }

    pub(crate) fn is_empty(&self, node: usize) -> bool {
        self.nodes[node].children == 0
    }

    /// 枠の鍵。待ち合わせに使う。
    pub(crate) fn slot_of(&self, node: usize) -> (usize, Box<str>) {
        (self.nodes[node].parent, self.nodes[node].folded.clone())
    }

    /// 同じ枠にあるもの（大文字と小文字だけが違うものを含む）。
    pub(crate) fn in_slot(&self, parent: usize, name: &str) -> &[usize] {
        self.slots
            .get(&(parent, fold(name).into()))
            .map_or(&[], Vec::as_slice)
    }

    /// 名前がちょうど同じ子。
    pub(crate) fn child(&self, parent: usize, name: &str) -> Option<usize> {
        self.in_slot(parent, name)
            .iter()
            .copied()
            .find(|n| self.name(*n) == name)
    }

    pub(crate) fn path(&self, node: usize) -> RelPath {
        self.path_with(self.nodes[node].parent, self.name(node))
    }

    /// `parent` の中の `name` のパス。
    pub(crate) fn path_with(&self, parent: usize, name: &str) -> RelPath {
        let mut parts = vec![name];
        let mut at = parent;
        while at != ROOT {
            parts.push(self.name(at));
            at = self.nodes[at].parent;
        }
        parts.reverse();
        RelPath::from_parts(&parts)
    }
}
