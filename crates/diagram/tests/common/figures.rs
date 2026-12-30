//! 配置を試す、架空の図。

#![allow(dead_code)]

use diagram::{AliasCandidate, CheckedDiagram, Diagram, Direction, Edge, Group, Node, Size, Sizes};

/// 決まった種から、いつも同じ並びの数を出す（SplitMix64）。
pub(crate) struct Dice(pub(crate) u64);

impl Dice {
    pub(crate) fn roll(&mut self, below: usize) -> usize {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        usize::try_from((z ^ (z >> 31)) % below as u64).unwrap()
    }

    pub(crate) fn pick<T: Copy, const N: usize>(&mut self, from: [T; N]) -> T {
        from[self.roll(N)]
    }
}

pub(crate) struct Figure {
    pub(crate) name: String,
    pub(crate) d: Diagram,
}

const NAMES: [&str; 12] = [
    "受付",
    "北町の会",
    "森商店",
    "高台の集会所",
    "佐野",
    "見回り班",
    "港の倉庫",
    "帳簿の係",
    "西の工房",
    "配達",
    "青葉図書室",
    "小川",
];
const TEXTS: [&str; 8] = [
    "承認",
    "毎週届ける",
    "",
    "開業資金を貸した",
    "相談",
    "",
    "月末にまとめて送る",
    "同級生",
];

pub(crate) fn node(i: usize, name: impl Into<String>) -> Node {
    Node {
        id: format!("n{i}"),
        name: name.into(),
        kind: None,
        attributes: Vec::new(),
        group: None,
        evidence: Vec::new(),
    }
}

pub(crate) fn edge(i: usize, from: usize, to: usize, direction: Direction, text: &str) -> Edge {
    Edge {
        id: format!("e{i}"),
        from: format!("n{from}"),
        to: format!("n{to}"),
        direction,
        text: text.into(),
        sentence: "{from}から{to}へつながる".into(),
        evidence: Vec::new(),
    }
}

impl Figure {
    /// 箱 `n` 個と、線（始点, 終点）。名前と線の文は決まった順に付ける。
    pub(crate) fn new(name: &str, n: usize, links: &[(usize, usize)]) -> Self {
        let nodes = (0..n)
            .map(|i| node(i + 1, format!("{}{}", NAMES[i % NAMES.len()], i + 1)))
            .collect();
        let edges = links
            .iter()
            .enumerate()
            .map(|(i, &(a, b))| {
                let direction = match i % 7 {
                    5 => Direction::TwoWay,
                    6 => Direction::Undirected,
                    _ => Direction::OneWay,
                };
                edge(i + 1, a + 1, b + 1, direction, TEXTS[i % TEXTS.len()])
            })
            .collect();
        Self {
            name: name.into(),
            d: Diagram {
                groups: Vec::new(),
                nodes,
                edges,
                alias_candidates: Vec::<AliasCandidate>::new(),
            },
        }
    }

    /// 枠: （名前, 属する箱の番号）。
    pub(crate) fn grouped(mut self, groups: &[(&str, Vec<usize>)]) -> Self {
        for (k, (name, members)) in groups.iter().enumerate() {
            let id = format!("g{}", k + 1);
            for &m in members {
                self.d.nodes[m].group = Some(id.clone());
            }
            self.d.groups.push(Group {
                id,
                name: (*name).into(),
            });
        }
        self
    }

    pub(crate) fn one_way(mut self) -> Self {
        self.d
            .edges
            .iter_mut()
            .for_each(|e| e.direction = Direction::OneWay);
        self
    }

    pub(crate) fn without_texts(mut self) -> Self {
        self.d.edges.iter_mut().for_each(|e| e.text.clear());
        self
    }

    pub(crate) fn checked(&self) -> CheckedDiagram {
        self.d
            .clone()
            .check()
            .unwrap_or_else(|e| panic!("{}: {e}", self.name))
    }
}

pub(crate) const GAP: f64 = 12.0;

/// 1 行の文字の大きさ（全角 1 字を `font`、半角をその半分とみなす）。
pub(crate) fn text_size(s: &str, font: f64) -> Size {
    let units: u32 = s.chars().map(|c| if c.is_ascii() { 1 } else { 2 }).sum();
    Size {
        width: f64::from(units.max(1)) * font / 2.0 + 4.0,
        height: font * 1.3,
    }
}

/// 名前が 1 行で入る箱と、線の文・枠の名前の大きさ。
pub(crate) fn sizes(d: &CheckedDiagram) -> Sizes {
    let src = d.diagram();
    let mut out = Sizes::default();
    for n in &src.nodes {
        let width = (text_size(&n.name, 14.0).width + 24.0).max(96.0);
        out.nodes.insert(
            n.id.clone(),
            Size {
                width,
                height: 44.0,
            },
        );
    }
    for t in d.edge_texts() {
        if !t.text.is_empty() {
            out.edge_texts
                .insert(t.edge_id.to_owned(), text_size(&t.text, 11.0));
        }
    }
    for g in &src.groups {
        out.group_names
            .insert(g.id.clone(), text_size(&g.name, 12.0));
    }
    out
}

/// 形の違う図（どれも箱が `n` 個）。
pub(crate) fn shapes(n: usize) -> Vec<Figure> {
    let mut dice = Dice(n as u64);
    let hub: Vec<_> = (1..n)
        .map(|i| if i % 3 == 0 { (i, 0) } else { (0, i) })
        .collect();
    let chain: Vec<_> = (1..n).map(|i| (i - 1, i)).collect();
    let tree: Vec<_> = (1..n).map(|i| ((i - 1) / 3, i)).collect();
    let mut ring = chain.clone();
    ring.push((n - 1, 0));
    let dense: Vec<_> = (0..(n * 2).min(120))
        .map(|i| {
            let a = i % n;
            (a, (a + 1 + dice.roll(n - 1)) % n)
        })
        .collect();
    // 近くどうしがつながる網と、離れた固まり。
    let mut mesh: Vec<_> = (1..n).map(|i| (i - 1 - dice.roll(i.min(4)), i)).collect();
    mesh.extend(
        (0..n / 3)
            .map(|i| (i, i + 2 + dice.roll(3)))
            .filter(|e| e.1 < n),
    );
    let islands: Vec<_> = (1..n)
        .filter(|i| i % 5 != 0)
        .map(|i| (i - 1 - dice.roll(i % 5), i))
        .collect();
    let thirds = |names: [&'static str; 3]| {
        let k = n / 4;
        [0, 1, 2].map(|g| (names[g], (g * k..(g + 1) * k).collect::<Vec<_>>()))
    };
    let mixed: Vec<(&str, Vec<usize>)> = (0..4)
        .map(|g| {
            (
                ["東", "西の人たち", "南", "北の作業場"][g],
                (0..n).filter(|i| i % 5 == g).collect(),
            )
        })
        .collect();
    vec![
        Figure::new("中心型", n, &hub),
        Figure::new("鎖", n, &chain),
        Figure::new("木", n, &tree).one_way(),
        Figure::new("輪", n, &ring).one_way(),
        Figure::new("密", n, &dense),
        Figure::new("網", n, &mesh),
        Figure::new("離れた固まり", n, &islands),
        Figure::new("枠つきの網", n, &mesh).grouped(&thirds([
            "製造部",
            "営業部",
            "外の協力者の集まり",
        ])),
        Figure::new("枠つきの木", n, &tree)
            .grouped(&mixed)
            .without_texts(),
    ]
}

fn labelled(name: &str, names: &[&str], lines: &[(usize, usize, Direction, &str)]) -> Figure {
    Figure {
        name: name.into(),
        d: Diagram {
            groups: Vec::new(),
            nodes: names
                .iter()
                .enumerate()
                .map(|(i, s)| node(i + 1, *s))
                .collect(),
            edges: lines
                .iter()
                .enumerate()
                .map(|(i, &(a, b, way, text))| edge(i + 1, a, b, way, text))
                .collect(),
            alias_candidates: Vec::new(),
        },
    }
}

/// 題材の違う架空の図（組織図・業務の流れ・システム構成・人の関係）。線の両端は 1 から数えた箱の番号。
pub(crate) fn examples() -> Vec<Figure> {
    use Direction::{OneWay as To, TwoWay as Both, Undirected as With};
    vec![
        labelled(
            "組織図",
            &[
                "社長",
                "製造部長",
                "営業部長",
                "総務部長",
                "組立課",
                "検査課",
                "東営業所",
                "西営業所",
                "経理係",
                "監査役",
            ],
            &[
                (1, 2, To, ""),
                (1, 3, To, ""),
                (1, 4, To, ""),
                (2, 5, To, ""),
                (2, 6, To, "兼任"),
                (3, 7, To, ""),
                (3, 8, To, ""),
                (4, 9, To, ""),
                (2, 3, With, "週 1 回の会議"),
                (10, 1, To, "監査"),
            ],
        )
        .grouped(&[("製造部", vec![1, 4, 5]), ("営業部", vec![2, 6, 7])]),
        labelled(
            "業務の流れ",
            &[
                "申請",
                "内容の確認",
                "不備があるか",
                "差し戻し",
                "金額の判定",
                "課長の承認",
                "部長の承認",
                "支払い",
                "記録",
            ],
            &[
                (1, 2, To, ""),
                (2, 2, To, "毎朝くり返す"),
                (2, 3, To, ""),
                (3, 4, To, "はい"),
                (4, 1, To, "直して出し直す"),
                (3, 5, To, "いいえ"),
                (5, 6, To, "10 万円未満"),
                (5, 7, To, "10 万円以上"),
                (6, 8, To, "承認"),
                (7, 8, To, "承認"),
                (6, 4, To, "却下"),
                (8, 9, To, ""),
            ],
        )
        .grouped(&[("申請する人", vec![0, 3]), ("経理", vec![1, 2, 7, 8])]),
        labelled(
            "システム構成",
            &[
                "利用者の端末",
                "受付サーバー",
                "認証サーバー",
                "業務サーバー",
                "台帳データベース",
                "控えの保管庫",
                "通知サーバー",
                "監視",
            ],
            &[
                (1, 2, To, "HTTPS"),
                (2, 3, Both, "本人の確認"),
                (2, 4, To, "要求"),
                (4, 5, Both, "読み書き"),
                (5, 6, To, "毎晩 1 回"),
                (4, 7, To, "知らせる"),
                (7, 1, To, "お知らせ"),
                (8, 2, With, ""),
                (8, 4, With, ""),
                (8, 5, With, ""),
            ],
        )
        .grouped(&[("社内の網", vec![1, 2, 3, 4]), ("外の網", vec![0, 6])]),
        busy(),
    ]
}

/// 箱 15・線 27 の、線が多い図。
pub(crate) fn busy() -> Figure {
    use Direction::{OneWay as To, TwoWay as Both, Undirected as With};
    labelled(
        "線が多い人の関係",
        &[
            "阿部",
            "森",
            "佐野",
            "小川",
            "森商店",
            "北町の会",
            "高台の集会所",
            "青葉図書室",
            "港の倉庫",
            "西の工房",
            "見回り班",
            "配達の組",
            "帳簿の係",
            "花畑の会",
            "川辺の店",
        ],
        &[
            (1, 2, To, "開業資金を貸した"),
            (1, 2, With, "同級生"),
            (2, 5, To, "開いた"),
            (1, 6, To, "世話人"),
            (3, 6, To, "会計"),
            (4, 6, To, "会員"),
            (3, 4, With, "夫婦"),
            (5, 9, To, "荷物を預ける"),
            (12, 9, To, "集荷"),
            (12, 5, To, "毎朝届ける"),
            (10, 5, To, "品物をおろす"),
            (10, 15, To, "品物をおろす"),
            (15, 2, With, "いとこ"),
            (6, 7, To, "月 1 回借りる"),
            (14, 7, To, "週末に借りる"),
            (6, 14, Both, "手伝い合う"),
            (11, 6, To, "報告"),
            (11, 9, To, "見回り"),
            (11, 8, To, "見回り"),
            (13, 5, To, "帳簿をつける"),
            (13, 15, To, "帳簿をつける"),
            (3, 13, To, "仕事を頼む"),
            (1, 8, To, "本を贈った"),
            (4, 8, To, "勤める"),
            (4, 14, To, "代表"),
            (2, 10, To, "修理を頼む"),
            (1, 3, With, "幼なじみ"),
        ],
    )
}

/// 機械で作る図。つながりの多さ・固まりの数・枠・名前の長さ・箱の大きさ・間隔を、種から決める。
pub(crate) fn random(seed: u64) -> (Figure, Sizes, f64) {
    let mut dice = Dice(seed);
    let (fewest, more) = dice.pick([(1, 8), (8, 16), (20, 41)]);
    let n = fewest + dice.roll(more);
    let most = dice.pick([n + 2, 2 * n + 2, 121]);
    let edges = dice.roll(most).min(120);
    let clusters = 1 + dice.roll(5);
    let mut links = Vec::new();
    for _ in 0..edges {
        let a = dice.roll(n);
        // ほとんどは同じ固まりの中で結ぶ。同じ箱に戻る線も、同じ 2 箱の間の線も混ざる。
        let b = dice.roll(n);
        let near = b - b % clusters + a % clusters;
        links.push((
            a,
            if near < n && dice.roll(10) > 0 {
                near
            } else {
                b
            },
        ));
    }
    let mut f = Figure::new(&format!("種 {seed}"), n, &links);
    for e in &mut f.d.edges {
        e.direction = dice.pick([
            Direction::OneWay,
            Direction::OneWay,
            Direction::TwoWay,
            Direction::Undirected,
        ]);
        e.text = "あ".repeat(dice.pick([0, 0, 2, 5, 40]));
    }
    let groups = dice.roll(13);
    for k in 0..groups {
        let name = "枠".repeat(1 + dice.roll(20));
        f.d.groups.push(Group {
            id: format!("g{}", k + 1),
            name,
        });
    }
    if groups > 0 {
        let share = 1 + dice.roll(4);
        for node in &mut f.d.nodes {
            if dice.roll(4) < share {
                node.group = Some(format!("g{}", 1 + dice.roll(groups)));
            }
        }
    }
    let mut s = sizes(&f.checked());
    let (wide, tall) = (dice.pick([20, 150, 400]), dice.pick([12, 60, 300]));
    for size in s.nodes.values_mut() {
        size.width = 6.0 + dice.roll(wide) as f64;
        size.height = 6.0 + dice.roll(tall) as f64;
    }
    (f, s, dice.pick([2.0, 8.0, 12.5, 30.0]))
}
