//! OS から受け取った木をためて、返してよい部品だけを選ぶ。OS に依らない。

use std::collections::VecDeque;

use crate::snapshot::{
    tidy, title_line, Actions, Checked, Depth, Element, Incomplete, Kind, Rect, RefId, Snapshot,
    END_CHARS,
};
use crate::{Error, Limits};

/// 名前と値の、1 つあたりの長さの上限。
const NAME_CHARS: usize = 200;
const VALUE_CHARS: usize = 2_000;
/// 1 回に読んで持っておく部品の数。返す数の上限（`Limits::elements`）とは別に、読む量そのものを抑える。
const MAX_SCANNED: usize = 10_000;

/// OS から受け取った部品 1 つ。名前を含むので `Debug` を付けない。
#[derive(Clone)]
pub(crate) struct Raw {
    pub kind: Kind,
    pub name: String,
    pub value: Option<String>,
    pub enabled: bool,
    pub visible: bool,
    pub checked: Option<Checked>,
    pub selected: Option<bool>,
    pub expanded: Option<bool>,
    pub rect: Option<Rect>,
    pub actions: Actions,
    /// 中が、人の書いた内容（一覧の項目・表のセル・文書など）。「名前だけ」では中を返さない。
    pub content: bool,
    /// OS が部品を見分けるための値。読み直したときに同じ部品を探すのに使う。
    pub identity: Vec<i32>,
}

pub(crate) struct Node<H> {
    /// 同じ `Batch` の中の親。`None` なら、読んだ場所の親。
    pub parent: Option<usize>,
    /// 兄弟の中の順番。
    pub order: usize,
    pub raw: Raw,
    pub handle: H,
}

/// 続きの読み場所。
pub(crate) enum Next<C> {
    /// 今読んだ `nodes[n]` の中。
    Inside(usize, C),
    /// 今と同じ親の続き。
    #[cfg_attr(not(any(windows, test)), allow(dead_code))]
    Beside(C),
}

/// 1 回の問い合わせで分かったこと。親は子より前に並べる。
pub(crate) struct Batch<H, C> {
    pub nodes: Vec<Node<H>>,
    pub next: Vec<Next<C>>,
    /// 時間が足りず、値などの一部を読まなかった。
    pub late: bool,
    /// 読んだ場所の中に、消えたか答えられない部品があった。
    pub missing: bool,
}

struct Kept {
    parent: Option<usize>,
    order: usize,
    level: usize,
    raw: Raw,
    /// まだ読んでいない中身の数。
    unread: usize,
}

/// 読んだ分をためる所。時間切れのときは、呼ぶ側がここから読めた分を取り出す。
#[derive(Default)]
pub(crate) struct Tree {
    nodes: Vec<Kept>,
    /// 見えていて操作できる部品の数。足すたびに数え、そのつど全部を見直さない。
    usable: usize,
    /// そのうち、「名前だけ」で返す種類のもの。
    usable_controls: usize,
    /// 窓の題名。読んでいる間に変わることがあるので、始めと終わりの 2 つを持つ。
    pub(crate) titles: Vec<String>,
    pub(crate) incomplete: Incomplete,
    /// 呼ぶ側が時間切れで持っていった後の、空の木。もう何も足さない。
    pub(crate) closed: bool,
}

/// 読む場所の待ち行列。枝を順番に少しずつ読み、長い一覧がほかの枝の時間を使い切らないようにする。
pub(crate) struct Queue<C>(VecDeque<(Option<usize>, C)>);

impl<C> Queue<C> {
    pub(crate) fn new(root: C) -> Self {
        Self(VecDeque::from([(None, root)]))
    }

    pub(crate) fn pop(&mut self) -> Option<(Option<usize>, C)> {
        self.0.pop_front()
    }
}

/// 返す部品と、その手がかり。
pub(crate) struct Picked {
    pub element: Element,
    /// 木に足した順の番号（OS の取っ手は、読む側がこの順で持っている）。
    pub node: usize,
    pub identity: Vec<i32>,
    pub fingerprint: u64,
}

pub(crate) struct Finished {
    pub title: Option<String>,
    pub picked: Vec<Picked>,
    pub omitted: usize,
    pub incomplete: Incomplete,
}

impl Finished {
    pub(crate) fn snapshot(&self, generation: u32, depth: Depth) -> Snapshot {
        Snapshot {
            generation,
            depth,
            title: self.title.clone(),
            elements: self.picked.iter().map(|p| p.element.clone()).collect(),
            omitted: self.omitted,
            incomplete: self.incomplete,
        }
    }
}

impl Tree {
    pub(crate) fn closed() -> Self {
        Self {
            closed: true,
            ..Self::default()
        }
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    /// 読み場所 `at`（待ち行列から出したもの）の結果を足す。OS の取っ手は `handles` に、同じ順で足す。
    pub(crate) fn add<H, C>(
        &mut self,
        at: Option<usize>,
        batch: Batch<H, C>,
        queue: &mut Queue<C>,
        handles: &mut Vec<H>,
        max_depth: usize,
    ) {
        self.done(at);
        self.incomplete.time |= batch.late;
        if batch.missing {
            self.incomplete.missing = true;
            self.unknown(at);
        }
        // `batch` の中の番号 → 木の中の番号。深すぎて捨てたものは `None`。
        let mut places = Vec::with_capacity(batch.nodes.len());
        for node in batch.nodes {
            let parent = match node.parent.map(|n| places[n]) {
                Some(None) => {
                    places.push(None);
                    continue;
                }
                Some(parent) => parent,
                None => at,
            };
            let level = parent.map_or(0, |p| self.nodes[p].level + 1);
            if level >= max_depth {
                self.incomplete.depth = true;
                self.unknown(parent);
                places.push(None);
                continue;
            }
            places.push(Some(self.nodes.len()));
            if node.raw.visible && node.raw.enabled && node.raw.actions.any() {
                self.usable += 1;
                self.usable_controls += usize::from(node.raw.kind.is_control());
            }
            self.nodes.push(Kept {
                parent,
                order: node.order,
                level,
                raw: node.raw,
                unread: 0,
            });
            handles.push(node.handle);
        }
        for next in batch.next {
            let (parent, cursor) = match next {
                Next::Inside(n, cursor) => match places[n] {
                    Some(place) => (Some(place), cursor),
                    None => continue,
                },
                Next::Beside(cursor) => (at, cursor),
            };
            if let Some(p) = parent {
                self.nodes[p].unread += 1;
            }
            queue.0.push_back((parent, cursor));
        }
    }

    /// `at` の中に、分からないままの部品がある。以後 `unread` は 0 に戻らない。
    fn unknown(&mut self, at: Option<usize>) {
        if let Some(p) = at {
            self.nodes[p].unread += 1;
        }
    }

    fn done(&mut self, at: Option<usize>) {
        if let Some(p) = at {
            self.nodes[p].unread = self.nodes[p].unread.saturating_sub(1);
        }
    }

    /// 上限まで集まったか。操作できる部品だけで数える（それ以外は、後から来た操作できる部品に席を譲る）。
    /// 操作できる部品が少ない窓でも、読む部品の総数に限りを設ける。
    pub(crate) fn is_full(&self, depth: Depth, limits: &Limits) -> bool {
        let usable = match depth {
            Depth::Names => self.usable_controls,
            Depth::Contents => self.usable,
        };
        usable > limits.elements || self.nodes.len() >= MAX_SCANNED
    }

    /// 返してよい部品を選び、画面の並び順にする。番号は 1 からの連番。`last` は、この後に振り直すかもしれない
    /// 番号のうち、いちばん長いもの（文字数の上限は、その長さで数える）。
    pub(crate) fn finish(mut self, depth: Depth, limits: &Limits, last: RefId) -> Finished {
        // 名前を伏せる判断には、切る前の題名を使う。
        let whole: Vec<_> = self.titles.iter().map(|t| tidy(t, usize::MAX)).collect();
        let title = (depth == Depth::Contents)
            .then(|| tidy(self.titles.last().map_or("", |t| t), NAME_CHARS))
            .and_then(|title| self.fit_title(title, limits.chars));
        let order = self.reading_order();
        let withheld = match depth {
            Depth::Names => self.withheld(&whole),
            Depth::Contents => vec![false; self.nodes.len()],
        };

        let mut omitted = 0;
        let mut candidates = Vec::new();
        // 中を返さない枝。親は子より前にあるので、順に決めていける。
        let mut hidden = vec![false; self.nodes.len()];
        for &n in &order {
            let node = &self.nodes[n];
            let inside = node.parent.is_some_and(|p| hidden[p]);
            hidden[n] = inside
                || node.raw.kind == Kind::Password
                || (depth == Depth::Names && node.raw.content);
            if inside || !node.raw.visible {
                continue;
            }
            let wanted = match depth {
                Depth::Names => node.raw.kind.is_control(),
                Depth::Contents => match node.raw.kind {
                    Kind::Other => false,
                    // 中身の無い文と、ボタンの名前を繰り返すだけの文は、読む側の手間になるだけ。
                    Kind::Text => !node.raw.name.trim().is_empty() && !self.repeats_parent(n),
                    _ => true,
                },
            };
            if wanted {
                candidates.push(n);
            } else if depth == Depth::Names && node.raw.kind.is_item() {
                omitted += 1;
            }
        }

        // 操作できる部品に先に席を割り当て、残りにほかのものを入れる。
        let mut first = candidates.clone();
        first.sort_by_key(|&n| {
            let raw = &self.nodes[n].raw;
            !(raw.enabled && raw.actions.any())
        });
        let mut keep = vec![false; self.nodes.len()];
        let mut count = 0;
        // 題名の行と「途中まで」の行の分を、先に取っておく。
        let mut chars = END_CHARS;
        if let Some(title) = &title {
            chars += title_line(title).chars().count();
        }
        for n in first {
            if count == limits.elements {
                self.incomplete.elements = true;
                break;
            }
            let element = element(&self.nodes[n].raw, withheld[n], depth, last);
            let length = element.line().chars().count() + 1;
            if chars + length > limits.chars {
                self.incomplete.chars = true;
                continue;
            }
            chars += length;
            count += 1;
            keep[n] = true;
        }

        let mut picked = Vec::with_capacity(count);
        for n in candidates.into_iter().filter(|&n| keep[n]) {
            let node = &mut self.nodes[n];
            let id = RefId {
                generation: last.generation,
                index: u32::try_from(picked.len() + 1).unwrap_or(u32::MAX),
            };
            picked.push(Picked {
                element: element(&node.raw, withheld[n], depth, id),
                node: n,
                identity: std::mem::take(&mut node.raw.identity),
                fingerprint: fingerprint(&node.raw),
            });
        }
        Finished {
            title,
            picked,
            omitted,
            incomplete: self.incomplete,
        }
    }

    /// 題名の行が上限に収まるまで、題名を後ろから切る。1 字も入らなければ `None`。
    fn fit_title(&mut self, mut title: String, limit: usize) -> Option<String> {
        while title_line(&title).chars().count() + END_CHARS > limit {
            self.incomplete.chars = true;
            title.pop()?;
        }
        Some(title)
    }

    /// 親 → 子の順に、兄弟は `order` の順に並べる。
    fn reading_order(&self) -> Vec<usize> {
        let mut children = vec![Vec::new(); self.nodes.len()];
        let mut roots = Vec::new();
        for (n, node) in self.nodes.iter().enumerate() {
            match node.parent {
                Some(p) => children[p].push(n),
                None => roots.push(n),
            }
        }
        for list in children.iter_mut().chain([&mut roots]) {
            list.sort_by_key(|&n| std::cmp::Reverse(self.nodes[n].order));
        }
        let mut order = Vec::with_capacity(self.nodes.len());
        let mut stack = roots;
        while let Some(n) = stack.pop() {
            order.push(n);
            stack.append(&mut children[n]);
        }
        order
    }

    /// ボタンの中の、同じ文だけの部品か。
    fn repeats_parent(&self, n: usize) -> bool {
        let node = &self.nodes[n];
        node.parent.is_some_and(|p| {
            let parent = &self.nodes[p].raw;
            parent.kind != Kind::Other && parent.name == node.raw.name
        })
    }

    /// 名前を伏せる部品。窓の題名を含むものと、開いている文書の名前が出ているタブ。
    fn withheld(&self, titles: &[String]) -> Vec<bool> {
        let parts: Vec<_> = titles.iter().flat_map(|t| title_parts(t)).collect();
        let mut out: Vec<bool> = self
            .nodes
            .iter()
            .map(|node| {
                node.raw.kind.is_control() && {
                    let name = tidy(&node.raw.name, usize::MAX);
                    parts.iter().any(|part| name.contains(part.as_str()))
                        // 題名の方が、文書の名前に印などを足したものになっている場合。ふつうのボタンには広げない
                        // （「名前を付けて保存」の窓の「保存」まで伏せてしまう）。
                        || ((node.raw.kind == Kind::Tab || is_file_name(&name))
                            && !name.is_empty()
                            && titles.iter().any(|title| title.contains(&name)))
                }
            })
            .collect();

        // 部品を中に持つ、いちばん近いタブ（親は子より前にある）。
        let mut tabs: Vec<Option<usize>> = Vec::with_capacity(self.nodes.len());
        for (n, node) in self.nodes.iter().enumerate() {
            let outer = node.parent.and_then(|p| tabs[p]);
            tabs.push(if node.raw.kind == Kind::Tab {
                Some(n)
            } else {
                outer
            });
        }

        // 閉じるボタンの付いたタブは、開いている文書やページを表す。並びに 1 つでもあれば、並び全体を伏せる
        // （狭いタブは閉じるボタンを隠すことがある）。中をまだ読んでいないタブも、同じ扱いにする。
        let mut strips = std::collections::HashSet::new();
        for (n, node) in self.nodes.iter().enumerate() {
            // 中のどこか（入れ物の奥も含む）に読んでいない所があれば、そこに閉じるボタンがあるかもしれない。
            if let Some(tab) = tabs[n] {
                if node.raw.kind == Kind::Button || node.unread > 0 {
                    strips.insert(self.nodes[tab].parent);
                }
            }
        }
        for (n, node) in self.nodes.iter().enumerate() {
            let Some(tab) = tabs[n].filter(|&tab| strips.contains(&self.nodes[tab].parent)) else {
                continue;
            };
            // 「報告書.docx を閉じる」のように、中のボタンの名前にも文書の名前が入ることがある。
            if node.raw.kind == Kind::Tab
                || (node.raw.kind.is_control()
                    && overlaps(&node.raw.name, &self.nodes[tab].raw.name))
            {
                out[n] = true;
            }
        }
        out
    }
}

/// 文書のタブの中の部品の名前に、タブの名前の一部（続けて 3 字以上、短い名前なら全部）が入っているか。
/// タブの名前には「●」などの印が付き、ボタンの側では途中で切られることがあるので、全体の一致では足りない。
fn overlaps(name: &str, tab: &str) -> bool {
    const SHARED: usize = 3;
    let letters = |text: &str| -> Vec<char> {
        let text = tidy(text, NAME_CHARS).to_lowercase();
        text.chars().filter(|c| !c.is_whitespace()).collect()
    };
    let (name, tab) = (letters(name), letters(tab));
    let size = SHARED.min(tab.len());
    size > 0
        && tab
            .windows(size)
            .any(|part| name.windows(size).any(|other| other == part))
}

/// `報告書.docx` のように、拡張子の付いた名前か。
fn is_file_name(name: &str) -> bool {
    name.rsplit_once('.').is_some_and(|(stem, end)| {
        !stem.is_empty() && (1..=5).contains(&end.len()) && end.chars().all(char::is_alphanumeric)
    })
}

/// 窓の題名を、文書の名前やアプリの名前に分ける。どれがアプリの名前かは決まっていないので、全部を伏せる相手にする。
fn title_parts(title: &str) -> Vec<String> {
    let mut parts = vec![title];
    for mark in [" - ", " – ", " — ", " | "] {
        parts = parts.into_iter().flat_map(|p| p.split(mark)).collect();
    }
    parts
        .into_iter()
        .map(|p| p.trim_matches(|c: char| c == '*' || c == '●' || c.is_whitespace()))
        .filter(|p| p.chars().count() > 1)
        .map(str::to_owned)
        .collect()
}

pub(crate) fn element(raw: &Raw, withheld: bool, depth: Depth, id: RefId) -> Element {
    Element {
        id,
        kind: raw.kind,
        name: if withheld {
            String::new()
        } else {
            tidy(&raw.name, NAME_CHARS)
        },
        withheld,
        // OS 側で読まないようにしているが、ここでも落とす。
        value: raw
            .value
            .as_ref()
            .filter(|_| depth == Depth::Contents && raw.kind != Kind::Password)
            .map(|value| tidy(value, VALUE_CHARS)),
        enabled: raw.enabled,
        checked: raw.checked,
        selected: raw.selected,
        expanded: raw.expanded,
        rect: raw.rect,
        actions: raw.actions,
    }
}

/// 番号が指す部品が、別の物に変わっていないかを見るための値。
pub(crate) fn fingerprint(raw: &Raw) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::hash::DefaultHasher::new();
    raw.kind.hash(&mut hasher);
    raw.name.hash(&mut hasher);
    hasher.finish()
}

/// 読んでいる途中の失敗。
pub(crate) enum StepError {
    /// その部品がもう無い。ほかは続けて読む。
    Gone,
    /// 相手が時間内に答えなかった。そこで止める。
    TimedOut,
    /// 全体をやめる（読まない相手の部品が混じっていた、など）。
    Fatal(Error),
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) fn raw(kind: Kind, name: &str) -> Raw {
        Raw {
            kind,
            name: name.into(),
            value: None,
            enabled: true,
            visible: true,
            checked: None,
            selected: None,
            expanded: None,
            rect: None,
            actions: Actions {
                press: kind.is_control(),
                ..Actions::default()
            },
            content: matches!(
                kind,
                Kind::ListItem | Kind::Cell | Kind::TextBox | Kind::Password | Kind::Document
            ),
            identity: Vec::new(),
        }
    }

    const LAST: RefId = RefId {
        generation: 1,
        index: 9,
    };

    /// （親, 部品）の並びから木を作る。
    fn tree(title: &str, nodes: Vec<(Option<usize>, Raw)>) -> Tree {
        let mut tree = Tree {
            titles: vec![title.into()],
            ..Tree::default()
        };
        let batch = Batch::<(), ()> {
            nodes: nodes
                .into_iter()
                .enumerate()
                .map(|(order, (parent, raw))| Node {
                    parent,
                    order,
                    raw,
                    handle: (),
                })
                .collect(),
            next: Vec::new(),
            late: false,
            missing: false,
        };
        tree.add(None, batch, &mut Queue::new(()), &mut Vec::new(), 64);
        tree
    }

    fn names(tree: Tree, depth: Depth, limits: &Limits) -> (Vec<String>, Finished) {
        let done = tree.finish(depth, limits, LAST);
        let names = done.picked.iter().map(|p| p.element.name.clone()).collect();
        (names, done)
    }

    #[test]
    fn names_only_never_returns_contents() {
        let mut masked = raw(Kind::Password, "code");
        masked.value = Some("HIDDEN-MARK".into());
        let mut field = raw(Kind::TextBox, "who");
        field.value = Some("VALUE-MARK".into());
        let nodes = vec![
            (None, raw(Kind::Button, "save")),
            (None, field),
            (Some(1), raw(Kind::Button, "VALUE-MARK")),
            (None, masked),
            (Some(3), raw(Kind::Text, "HIDDEN-MARK")),
            (None, raw(Kind::ListItem, "ITEM-MARK")),
            (Some(5), raw(Kind::Button, "delete ITEM-MARK")),
            (None, raw(Kind::Cell, "CELL-MARK")),
            (None, raw(Kind::Text, "BODY-MARK")),
            (Some(8), raw(Kind::Button, "more")),
            (None, raw(Kind::Link, "LINK-MARK")),
            (None, raw(Kind::Button, "close TITLE-MARK")),
        ];
        let limits = Limits::default();
        let (got, done) = names(
            tree("TITLE-MARK - App", nodes.clone()),
            Depth::Names,
            &limits,
        );
        assert_eq!(got, ["save", "who", "code", "more", ""]);
        assert_eq!(done.omitted, 2);
        let snap = done.snapshot(1, Depth::Names);
        assert!(!format!("{snap:?}{:?}{}", snap.elements, snap.text()).contains("MARK"));

        let (_, done) = names(tree("TITLE-MARK - App", nodes), Depth::Contents, &limits);
        let snap = done.snapshot(1, Depth::Contents);
        let text = snap.text();
        for mark in ["TITLE", "VALUE", "ITEM", "CELL", "BODY", "LINK"] {
            assert!(text.contains(&format!("{mark}-MARK")), "{mark}");
        }
        assert!(text.contains("type=password]"));
        assert!(!format!("{snap:?}{:?}", snap.elements).contains("MARK"));
    }

    #[test]
    fn document_tabs_are_withheld_and_setting_tabs_are_not() {
        let nodes = vec![
            (None, raw(Kind::Other, "strip")),
            (Some(0), raw(Kind::Tab, "PAGE-MARK")),
            (Some(1), raw(Kind::Button, "close")),
            (Some(0), raw(Kind::Tab, "OTHER-MARK")),
            (None, raw(Kind::Other, "settings")),
            (Some(4), raw(Kind::Tab, "general")),
        ];
        let limits = Limits::default();
        let (got, done) = names(tree("", nodes), Depth::Names, &limits);
        assert_eq!(got, ["", "close", "", "general"]);
        assert!(done.picked[0].element.withheld);
        assert!(!done.picked[3].element.withheld);
    }

    #[test]
    fn buttons_inside_a_document_tab_do_not_repeat_its_name() {
        for (tab, button) in [
            ("PAGE-MARK", "Close PAGE-MARK"),
            ("● 報告書MARK.docx", "報告書MARK.docx を閉じる"),
            ("PAGE-MARK - a very long name", "Close PAGE-MA…"),
            ("XY", "XY を閉じる"),
        ] {
            let nodes = vec![
                (None, raw(Kind::Tab, tab)),
                (Some(0), raw(Kind::Other, "")),
                (Some(1), raw(Kind::Button, button)),
                (None, raw(Kind::Button, "Save")),
            ];
            let (got, done) = names(tree("", nodes), Depth::Names, &Limits::default());
            assert_eq!(got, ["", "", "Save"], "{button}");
            let text = done.snapshot(1, Depth::Names).text();
            assert!(!text.contains("MARK") && !text.contains("XY"), "{text}");
        }
    }

    #[test]
    fn many_parts_that_cannot_be_used_stop_at_the_scan_limit() {
        let mut tree = Tree::default();
        let mut queue = Queue::new(());
        let limits = Limits::default();
        let mut count = 0;
        while !tree.is_full(Depth::Names, &limits) {
            let mut off = raw(Kind::Button, "off");
            off.enabled = false;
            let batch = Batch::<(), ()> {
                nodes: vec![Node {
                    parent: None,
                    order: count,
                    raw: off,
                    handle: (),
                }],
                next: Vec::new(),
                late: false,
                missing: false,
            };
            tree.add(None, batch, &mut queue, &mut Vec::new(), 64);
            count += 1;
        }
        assert_eq!(count, MAX_SCANNED);
    }

    #[test]
    fn a_tab_not_read_to_the_end_is_withheld() {
        let mut tree = Tree::default();
        let mut queue = Queue::new(());
        let batch = Batch {
            nodes: vec![Node {
                parent: None,
                order: 0,
                raw: raw(Kind::Tab, "MARK"),
                handle: (),
            }],
            next: vec![Next::Inside(0, ())],
            late: false,
            missing: false,
        };
        tree.add(None, batch, &mut queue, &mut Vec::new(), 64);
        let (got, _) = names(tree, Depth::Names, &Limits::default());
        assert_eq!(got, [""]);
    }

    #[test]
    fn controls_get_seats_before_the_rest_but_keep_their_order() {
        let mut off = raw(Kind::Button, "off");
        off.enabled = false;
        let nodes = vec![
            (None, off),
            (None, raw(Kind::Button, "a")),
            (None, raw(Kind::Button, "b")),
        ];
        let limits = Limits {
            elements: 2,
            ..Limits::default()
        };
        let (got, done) = names(tree("", nodes.clone()), Depth::Names, &limits);
        assert_eq!(got, ["a", "b"]);
        assert!(done.incomplete.elements);

        let limits = Limits {
            chars: 27,
            ..Limits::default()
        };
        let (got, done) = names(tree("", nodes), Depth::Names, &limits);
        assert_eq!(got, ["a"]);
        assert!(done.incomplete.chars);
    }

    #[test]
    fn a_long_title_still_withholds_names() {
        let page = "TITLE-MARK ".repeat(60);
        let title = format!("{page}- App");
        let close = raw(Kind::Button, &format!("close {page}"));
        let (got, _) = names(
            tree(&title, vec![(None, close)]),
            Depth::Names,
            &Limits::default(),
        );
        assert_eq!(got, [""]);
    }

    #[test]
    fn a_document_name_is_withheld_wherever_the_title_puts_it() {
        for (title, name) in [
            ("App | TITLE-MARK", "Share TITLE-MARK"),
            (
                "TITLE-MARK.doc [Compatibility Mode] - App",
                "TITLE-MARK.doc",
            ),
        ] {
            let nodes = vec![(None, raw(Kind::Button, name))];
            let (got, _) = names(tree(title, nodes), Depth::Names, &Limits::default());
            assert_eq!(got, [""], "{title}");
        }
        // 読んでいる間に題名が変わっても、前の題名と今の題名の両方を伏せる。
        let mut changed = tree(
            "OLD-MARK",
            vec![
                (None, raw(Kind::Button, "close OLD-MARK")),
                (None, raw(Kind::Button, "close NEW-MARK")),
            ],
        );
        changed.titles.push("NEW-MARK".into());
        let (got, _) = names(changed, Depth::Names, &Limits::default());
        assert_eq!(got, ["", ""]);
        let save = vec![(None, raw(Kind::Button, "Save"))];
        let (got, _) = names(tree("Save As", save), Depth::Names, &Limits::default());
        assert_eq!(got, ["Save"]);
    }

    #[test]
    fn a_tab_with_an_unread_part_deep_inside_is_withheld() {
        let node = |parent, kind, name: &str| Node {
            parent,
            order: 0,
            raw: raw(kind, name),
            handle: (),
        };
        // タブ → 入れ物 →（まだ読んでいない・深すぎて捨てた・答えなかった）。
        for case in 0..3 {
            let mut nodes = vec![
                node(None, Kind::Tab, "MARK"),
                node(Some(0), Kind::Other, ""),
            ];
            let mut next = vec![Next::Inside(1, ())];
            if case == 1 {
                nodes.push(node(Some(1), Kind::Button, "close"));
                next.clear();
            }
            let batch = Batch {
                nodes,
                next,
                late: false,
                missing: false,
            };
            let mut tree = Tree::default();
            let mut queue = Queue::new(());
            tree.add(None, batch, &mut queue, &mut Vec::new(), 2);
            if case == 2 {
                let gone = Batch::<(), ()> {
                    nodes: Vec::new(),
                    next: Vec::new(),
                    late: false,
                    missing: true,
                };
                tree.add(Some(1), gone, &mut queue, &mut Vec::new(), 2);
            }
            let (got, _) = names(tree, Depth::Names, &Limits::default());
            assert_eq!(got, [""], "{case}");
        }
    }

    #[test]
    fn a_tab_with_parts_cut_off_or_missing_is_withheld() {
        let node = |parent, kind, name: &str| Node {
            parent,
            order: 0,
            raw: raw(kind, name),
            handle: (),
        };
        // 深さの上限で、閉じるボタンを捨てた。
        let mut tree = Tree::default();
        let batch = Batch::<_, ()> {
            nodes: vec![
                node(None, Kind::Tab, "MARK"),
                node(Some(0), Kind::Button, "close"),
            ],
            next: Vec::new(),
            late: false,
            missing: false,
        };
        tree.add(None, batch, &mut Queue::new(()), &mut Vec::new(), 1);
        assert_eq!(names(tree, Depth::Names, &Limits::default()).0, [""]);

        // 中の部品が答えなかった。
        let mut tree = Tree::default();
        let mut queue = Queue::new(());
        let batch = Batch {
            nodes: vec![node(None, Kind::Tab, "MARK")],
            next: vec![Next::Inside(0, ())],
            late: false,
            missing: false,
        };
        tree.add(None, batch, &mut queue, &mut Vec::new(), 9);
        let gone = Batch::<(), ()> {
            nodes: Vec::new(),
            next: Vec::new(),
            late: false,
            missing: true,
        };
        tree.add(Some(0), gone, &mut queue, &mut Vec::new(), 9);
        let (got, done) = names(tree, Depth::Names, &Limits::default());
        assert_eq!(got, [""]);
        assert!(done.incomplete.missing);
    }

    #[test]
    fn the_text_stays_within_the_limit() {
        let nodes = (0..400).map(|_| (None, raw(Kind::Button, "ok"))).collect();
        let limits = Limits {
            chars: 3_000,
            ..Limits::default()
        };
        let last = RefId {
            generation: 12_345,
            index: 99_999,
        };
        let done = tree("title", nodes).finish(Depth::Contents, &limits, last);
        let text = done.snapshot(12_345, Depth::Contents).text();
        assert!(done.incomplete.chars && text.chars().count() <= 3_000);
    }

    #[test]
    fn a_long_title_is_cut_to_the_limit_too() {
        for (title, chars) in [
            ("t".repeat(100), 32),
            ("\"".repeat(100), 32),
            ("t".repeat(100), 9),
            ("t".repeat(100), 0),
        ] {
            let limits = Limits {
                chars,
                ..Limits::default()
            };
            let nodes = vec![(None, raw(Kind::Button, "ok"))];
            let (_, done) = names(tree(&title, nodes), Depth::Contents, &limits);
            let text = done.snapshot(1, Depth::Contents).text();
            assert!(done.incomplete.chars);
            // 「途中まで」の行だけは、上限がそれより短くても出す。
            assert!(
                text.chars().count() <= chars.max(END_CHARS),
                "{chars}: {text}"
            );
        }
    }

    #[test]
    fn empty_and_repeated_text_is_dropped() {
        let nodes = vec![
            (None, raw(Kind::Button, "save")),
            (Some(0), raw(Kind::Text, "save")),
            (None, raw(Kind::Text, " ")),
            (None, raw(Kind::Text, "body")),
        ];
        let (got, _) = names(tree("", nodes), Depth::Contents, &Limits::default());
        assert_eq!(got, ["save", "body"]);
    }

    #[test]
    fn hidden_parts_are_skipped() {
        let mut away = raw(Kind::Button, "away");
        away.visible = false;
        let (got, _) = names(
            tree("", vec![(None, away), (Some(0), raw(Kind::Button, "here"))]),
            Depth::Names,
            &Limits::default(),
        );
        assert_eq!(got, ["here"]);
    }

    #[test]
    fn every_part_of_the_title_is_withheld() {
        assert_eq!(title_parts("*plan.txt - Notepad"), ["plan.txt", "Notepad"]);
        assert_eq!(title_parts("Settings"), ["Settings"]);
        assert!(title_parts("").is_empty());
    }
}
