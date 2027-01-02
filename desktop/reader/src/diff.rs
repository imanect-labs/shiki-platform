//! 前に読んだ世代から、増えた・消えた・変わった部品だけを取り出す。

use std::collections::HashMap;

use crate::snapshot::{Element, RefId, Snapshot};
use crate::tree::Picked;
use crate::Error;

/// 増えた部品と、その場所。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Added {
    /// この部品のすぐ前にある部品（新しい世代の番号）。`None` なら先頭。
    pub after: Option<RefId>,
    pub element: Element,
}

/// 前の世代からの変化。変わらなかった部品は連番を保ち、世代だけが進む（`d3.12` は `d4.12` になる）。
#[derive(Clone, PartialEq, Eq)]
pub struct Changes {
    pub from: u32,
    pub generation: u32,
    /// 消えた部品（前の世代の番号）。並びの中で動いた部品は、消えて増えたものとして返す。
    pub removed: Vec<RefId>,
    /// 名前・状態・位置などが変わった部品の、今の中身。
    pub changed: Vec<Element>,
    /// 画面の並び順。前から順に入れていけば、`after` は必ず先にある。
    pub added: Vec<Added>,
    /// 今の窓の題名（`Depth::Contents` だけ）と、中を返さなかった項目の数。
    pub title: Option<String>,
    pub omitted: usize,
}

impl std::fmt::Debug for Changes {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Changes")
            .field("from", &self.from)
            .field("generation", &self.generation)
            .field("removed", &self.removed.len())
            .field("changed", &self.changed.len())
            .field("added", &self.added.len())
            .finish_non_exhaustive()
    }
}

/// 読み直した結果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Update {
    Changes(Changes),
    /// 前か今のどちらかが途中までしか読めておらず、消えたのか読めなかったのか分からない。今の全部を返す。
    Full(Snapshot),
}

impl Changes {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.removed.is_empty() && self.changed.is_empty() && self.added.is_empty()
    }
}

impl Snapshot {
    /// 変化を重ねて、新しい世代にする。
    ///
    /// # Errors
    /// 別の世代からの変化なら `Error::Stale`。そのとき中身は変えない。
    pub fn apply(&mut self, changes: &Changes) -> Result<(), Error> {
        if changes.from != self.generation {
            return Err(Error::Stale);
        }
        let removed: std::collections::HashSet<_> = changes.removed.iter().collect();
        let changed: HashMap<u32, &Element> =
            changes.changed.iter().map(|e| (e.id.index, e)).collect();
        let mut added: HashMap<Option<RefId>, &Element> = changes
            .added
            .iter()
            .map(|a| (a.after, &a.element))
            .collect();

        let mut elements = Vec::with_capacity(self.elements.len() + changes.added.len());
        let mut follow = |elements: &mut Vec<Element>, mut last: Option<RefId>| {
            while let Some(element) = added.remove(&last) {
                last = Some(element.id);
                elements.push(element.clone());
            }
        };
        follow(&mut elements, None);
        for old in self.elements.drain(..) {
            if removed.contains(&old.id) {
                continue;
            }
            let mut element = changed.get(&old.id.index).map_or(old, |e| (*e).clone());
            element.id.generation = changes.generation;
            let id = element.id;
            elements.push(element);
            follow(&mut elements, Some(id));
        }
        self.elements = elements;
        self.generation = changes.generation;
        self.title.clone_from(&changes.title);
        self.omitted = changes.omitted;
        Ok(())
    }
}

/// `new` の番号を、`old` と同じ部品なら同じ連番に、そうでなければ `next_index` からの連番に振り直し、変化を返す。
pub(crate) fn compare(
    old: &[Picked],
    from: u32,
    new: &mut [Picked],
    generation: u32,
    next_index: &mut u32,
) -> Changes {
    let mut places: HashMap<(&[i32], crate::Kind), std::collections::VecDeque<usize>> =
        HashMap::new();
    for (n, p) in old.iter().enumerate() {
        places
            .entry((&p.identity, p.element.kind))
            .or_default()
            .push_back(n);
    }
    let pairs: Vec<Option<usize>> = new
        .iter()
        .map(|p| {
            places
                .get_mut(&(p.identity.as_slice(), p.element.kind))
                .and_then(std::collections::VecDeque::pop_front)
        })
        .collect();
    let stay = longest_increasing(&pairs);

    let mut changes = Changes {
        from,
        generation,
        removed: Vec::new(),
        changed: Vec::new(),
        added: Vec::new(),
        title: None,
        omitted: 0,
    };
    let mut kept = vec![false; old.len()];
    let mut last = None;
    for (n, p) in new.iter_mut().enumerate() {
        match pairs[n].filter(|_| stay[n]) {
            Some(o) => {
                kept[o] = true;
                p.element.id = RefId {
                    generation,
                    index: old[o].element.id.index,
                };
                if !p.element.same_content(&old[o].element) {
                    changes.changed.push(p.element.clone());
                }
            }
            None => {
                p.element.id = RefId {
                    generation,
                    index: *next_index,
                };
                *next_index = next_index.saturating_add(1);
                changes.added.push(Added {
                    after: last,
                    element: p.element.clone(),
                });
            }
        }
        last = Some(p.element.id);
    }
    changes.removed = old
        .iter()
        .zip(kept)
        .filter(|(_, kept)| !kept)
        .map(|(p, _)| p.element.id)
        .collect();
    changes
}

/// 並びの入れ替わりが最も少なくなるように、そのまま残す部品を選ぶ。
fn longest_increasing(pairs: &[Option<usize>]) -> Vec<bool> {
    // tails[k] = 長さ k+1 の増える列の、いちばん小さい終わり（pairs の中の場所）。
    let mut tails: Vec<usize> = Vec::new();
    let mut before = vec![None; pairs.len()];
    for (n, place) in pairs.iter().enumerate() {
        let Some(place) = place else { continue };
        let at = tails.partition_point(|&t| pairs[t].is_some_and(|p| p < *place));
        before[n] = at.checked_sub(1).map(|k| tails[k]);
        if at == tails.len() {
            tails.push(n);
        } else {
            tails[at] = n;
        }
    }
    let mut stay = vec![false; pairs.len()];
    let mut n = tails.last().copied();
    while let Some(at) = n {
        stay[at] = true;
        n = before[at];
    }
    stay
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tree::tests::raw;
    use crate::tree::{element, fingerprint};
    use crate::{Depth, Incomplete, Kind};

    fn picked(items: &[(i32, String)]) -> Vec<Picked> {
        items
            .iter()
            .enumerate()
            .map(|(n, (id, name))| {
                let raw = raw(Kind::Button, name);
                Picked {
                    element: element(
                        &raw,
                        false,
                        Depth::Names,
                        RefId {
                            generation: 0,
                            index: n as u32 + 1,
                        },
                    ),
                    node: n,
                    identity: vec![*id],
                    fingerprint: fingerprint(&raw),
                }
            })
            .collect()
    }

    fn snapshot(generation: u32, picked: &[Picked]) -> Snapshot {
        Snapshot {
            generation,
            depth: Depth::Names,
            title: None,
            elements: picked.iter().map(|p| p.element.clone()).collect(),
            omitted: 0,
            incomplete: Incomplete::default(),
        }
    }

    /// 小さな乱数（試験のためだけ。同じ種なら同じ並びになる）。
    struct Dice(u64);
    impl Dice {
        fn roll(&mut self, sides: usize) -> usize {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            usize::try_from(self.0 % sides as u64).unwrap()
        }
    }

    #[test]
    fn changes_on_top_of_the_old_equal_a_full_read() {
        for seed in 1..=500 {
            let mut dice = Dice(seed);
            let mut items: Vec<(i32, String)> = Vec::new();
            let mut old = picked(&items);
            let mut held = snapshot(1, &old);
            let mut next_index = 1;
            for generation in 2..12 {
                for _ in 0..dice.roll(6) {
                    let at = dice.roll(items.len() + 1);
                    match dice.roll(4) {
                        // 見分ける値が重なっていても、結果は正しくなければならない。
                        0 | 1 => items.insert(at, (dice.roll(12) as i32, "n".into())),
                        2 if at < items.len() => drop(items.remove(at)),
                        3 if at < items.len() => {
                            items[at].1 = format!("n{}", dice.roll(9));
                            let to = dice.roll(items.len());
                            items.swap(at, to);
                        }
                        _ => {}
                    }
                }
                let mut new = picked(&items);
                let full = snapshot(generation, &new);
                let changes = compare(&old, generation - 1, &mut new, generation, &mut next_index);
                held.apply(&changes).unwrap();
                assert!(held.same_content(&full), "種 {seed} 世代 {generation}");
                // 番号も、読む側が覚えているものと同じで、重ならない。
                assert_eq!(held, snapshot(generation, &new));
                let ids: std::collections::HashSet<_> =
                    held.elements.iter().map(|e| e.id).collect();
                assert_eq!(ids.len(), held.elements.len());
                old = new;
            }
        }
    }

    #[test]
    fn only_what_changed_is_returned() {
        let item = |id, name: &str| (id, name.to_owned());
        let old = picked(&[item(1, "a"), item(2, "b"), item(3, "c")]);
        let mut new = picked(&[item(1, "a"), item(9, "x"), item(3, "C")]);
        let changes = compare(&old, 1, &mut new, 2, &mut 4);
        assert_eq!(changes.removed, [old[1].element.id]);
        assert_eq!(changes.changed.len(), 1);
        assert_eq!(changes.added[0].element.id.to_string(), "d2.4");
        assert_eq!(changes.added[0].after.unwrap().to_string(), "d2.1");
        assert!(!format!("{changes:?}").contains('x'));

        let mut other = snapshot(7, &old);
        assert_eq!(other.apply(&changes), Err(Error::Stale));
        assert_eq!(other.elements.len(), 3);
    }
}
