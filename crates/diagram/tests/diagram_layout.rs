//! 配置の計算: 形の違う図・題材の違う図・特別な形・誤りの扱い。条件は、配置とは別の `inspect` で座標から確かめる。

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::cast_precision_loss,
    clippy::many_single_char_names
)]

#[path = "common/figures.rs"]
mod figures;
#[path = "common/inspect.rs"]
mod inspect;

use diagram::{
    Arrangement, CheckedDiagram, Direction, Layout, LayoutError, LayoutOptions, Side, Size,
    SizeTarget, Sizes,
};
use figures::{edge, examples, shapes, sizes, Figure, GAP};
use inspect::{looks, problems};

const ALL: [Arrangement; 3] = [
    Arrangement::TopToBottom,
    Arrangement::LeftToRight,
    Arrangement::Free,
];

/// 配置して、全部の条件を確かめる。
fn lay(name: &str, d: &CheckedDiagram, sizes: &Sizes, options: &LayoutOptions) -> Layout {
    let l = d
        .layout(sizes, options)
        .unwrap_or_else(|e| panic!("{name}: {e}"));
    let bad = problems(d, sizes, options, &l);
    assert!(bad.is_empty(), "{name} {:?}: {bad:?}", options.arrangement);
    // 版面に余裕があれば、枠の名前に線は重ならない。
    if options.max == LayoutOptions::new(options.arrangement, options.gap).max {
        assert_eq!(looks(&l).name_hits, 0, "{name} {:?}", options.arrangement);
    }
    l
}

fn lay_all(f: &Figure) -> [Layout; 3] {
    let d = f.checked();
    ALL.map(|a| lay(&f.name, &d, &sizes(&d), &LayoutOptions::new(a, GAP)))
}

fn shapes_hold(n: usize) {
    for f in shapes(n) {
        lay_all(&f);
        lay_all(&f.without_texts());
    }
}

#[test]
fn shapes_of_12_and_20_boxes_meet_every_condition() {
    shapes_hold(12);
    shapes_hold(20);
}

#[test]
fn shapes_of_40_boxes_meet_every_condition() {
    shapes_hold(40);
}

#[test]
fn shapes_at_the_limits_meet_every_condition() {
    assert_eq!(diagram::limits::MAX_NODES, 60);
    shapes_hold(60);
}

/// 題材の違う図では、ほかの線が文字や枠の名前を横切ることも無い。
#[test]
fn examples_of_different_subjects_are_laid_out_cleanly() {
    for f in examples() {
        for l in lay_all(&f) {
            let looks = looks(&l);
            assert_eq!(
                (looks.text_hits, looks.name_hits),
                (0, 0),
                "{} {looks:?}",
                f.name
            );
        }
    }
}

/// 一周の無い図では、向きに逆らう線は 1 本も無い（段の前後は `problems` が座標から確かめる）。
#[test]
fn figures_without_cycles_follow_the_direction_completely() {
    for f in shapes(40)
        .into_iter()
        .filter(|f| ["中心型", "鎖", "木", "網"].contains(&f.name.as_str()))
    {
        for l in lay_all(&f) {
            assert!(l.against_flow.is_empty(), "{}", f.name);
        }
    }
}

/// 一周する流れでは、最初の作業へ戻る線だけが逆らう。
#[test]
fn only_the_returning_line_goes_against_the_flow() {
    let flow = &examples()[1];
    let [down, right, free] = lay_all(flow);
    assert_eq!(down.against_flow, ["e5"]);
    assert_eq!(right.against_flow, ["e5"]);
    assert!(free.against_flow.is_empty());

    let ring = shapes(12).into_iter().find(|f| f.name == "輪").unwrap();
    assert_eq!(lay_all(&ring)[0].against_flow, ["e12"]);
}

/// 逆らう線はどれも、向きどおりの線だけで戻れる一周の一部になっている（避けられたのに逆らった線は無い）。
#[test]
fn every_line_against_the_flow_closes_a_cycle() {
    for f in shapes(20) {
        let l = &lay_all(&f)[0];
        let forward: Vec<(&str, &str)> =
            f.d.edges
                .iter()
                .filter(|e| e.direction == Direction::OneWay && !l.against_flow.contains(&e.id))
                .map(|e| (e.from.as_str(), e.to.as_str()))
                .collect();
        for id in &l.against_flow {
            let e = f.d.edges.iter().find(|e| &e.id == id).unwrap();
            let mut seen = vec![e.to.as_str()];
            let mut i = 0;
            while i < seen.len() {
                let more = forward
                    .iter()
                    .filter(|x| x.0 == seen[i] && !seen.contains(&x.1));
                let more: Vec<&str> = more.map(|x| x.1).collect();
                seen.extend(more);
                i += 1;
            }
            assert!(seen.contains(&e.from.as_str()), "{} {id}", f.name);
        }
    }
}

#[test]
fn empty_and_single_box_figures_are_laid_out() {
    for l in lay_all(&Figure::new("空", 0, &[])) {
        assert!(l.nodes.is_empty() && l.edges.is_empty());
    }
    for l in lay_all(&Figure::new("1 個", 1, &[])) {
        assert_eq!(l.nodes.len(), 1);
    }
    lay_all(&Figure::new("1 個の輪", 1, &[(0, 0), (0, 0), (0, 0)]));
}

#[test]
fn loops_parallel_lines_and_islands_are_laid_out() {
    lay_all(&Figure::new(
        "同じ 2 箱の間の線",
        2,
        &[(0, 1), (1, 0), (0, 1), (0, 1), (1, 0), (0, 1), (0, 1)],
    ));
    lay_all(&Figure::new(
        "自分への線",
        3,
        &[(0, 0), (0, 1), (1, 1), (1, 1), (1, 2), (2, 0)],
    ));
    lay_all(&Figure::new("線の無い箱だけ", 17, &[]));
    lay_all(&Figure::new(
        "離れた固まり",
        9,
        &[(0, 1), (1, 2), (3, 4), (4, 5), (5, 3), (6, 6)],
    ));
    let empty_group =
        Figure::new("空の枠", 3, &[(0, 1)]).grouped(&[("空", vec![]), ("中身あり", vec![1, 2])]);
    for l in lay_all(&empty_group) {
        let ids: Vec<&str> = l.groups.iter().map(|g| g.id.as_str()).collect();
        assert_eq!(ids, ["g2"]);
    }
}

/// 箱・線・枠の順番を入れ替えても、もう一度計算しても、結果の文字列が 1 文字も変わらない。
#[test]
fn result_does_not_depend_on_the_input_order() {
    let mut figures = examples();
    figures.extend(shapes(20));
    let mut dice = figures::Dice(7);
    for f in figures {
        let d = f.checked();
        let mut other = f.d.clone();
        for i in (1..other.nodes.len()).rev() {
            other.nodes.swap(i, dice.roll(i + 1));
        }
        for i in (1..other.edges.len()).rev() {
            other.edges.swap(i, dice.roll(i + 1));
        }
        other.groups.reverse();
        let other = other.check().unwrap();
        for a in ALL {
            let mut options = LayoutOptions::new(a, GAP);
            options.center = Some("n2".into());
            let first = format!("{:?}", d.layout(&sizes(&d), &options));
            assert_eq!(first, format!("{:?}", d.layout(&sizes(&d), &options)));
            assert_eq!(
                first,
                format!("{:?}", other.layout(&sizes(&other), &options)),
                "{}",
                f.name
            );
        }
    }
}

/// 自由では、中心にした箱が版面の中ほどに来る。向きを選ぶと、段は変わらず、左右（上下）だけ真ん中に寄る。
#[test]
fn center_box_is_placed_in_the_middle() {
    let links: Vec<_> = (1..13)
        .map(|i| (4, if i <= 4 { i - 1 } else { i }))
        .collect();
    let d = Figure::new("中心", 13, &links).one_way().checked();
    let place = |a: Arrangement| {
        let mut options = LayoutOptions::new(a, GAP);
        options.center = Some("n5".into());
        let l = lay("中心", &d, &sizes(&d), &options);
        let r = l.nodes.iter().find(|n| n.id == "n5").unwrap().rect;
        let (x, y) = (r.x + r.width / 2.0, r.y + r.height / 2.0);
        (x / l.size.width, y / l.size.height)
    };
    let middle = |v: f64| (0.3..0.7).contains(&v);
    let (x, y) = place(Arrangement::Free);
    assert!(middle(x) && middle(y), "{x} {y}");
    let (x, y) = place(Arrangement::TopToBottom);
    assert!(middle(x) && y < 0.3, "{x} {y}");
    let (x, y) = place(Arrangement::LeftToRight);
    assert!(x < 0.3 && middle(y), "{x} {y}");
}

/// どの箱を中心に選んでも、版面の中ほど（端から 2 割より内側）に来る。選ばなければ、端に来る箱もある。
#[test]
fn any_box_can_be_the_center_of_a_free_figure() {
    for f in shapes(20) {
        if !["鎖", "輪", "木", "離れた固まり"].contains(&f.name.as_str()) {
            continue;
        }
        let d = f.checked();
        let s = sizes(&d);
        let near = |id: &str, center: Option<String>| {
            let mut options = LayoutOptions::new(Arrangement::Free, GAP);
            options.center = center;
            let l = lay(&f.name, &d, &s, &options);
            let r = l.nodes.iter().find(|n| n.id == id).unwrap().rect;
            let x = (r.x + r.width / 2.0) / l.size.width;
            let y = (r.y + r.height / 2.0) / l.size.height;
            (0.2..=0.8).contains(&x) && (0.2..=0.8).contains(&y)
        };
        let ids: Vec<String> = (1..=20).map(|i| format!("n{i}")).collect();
        for id in &ids {
            assert!(near(id, Some(id.clone())), "{} {id}", f.name);
        }
        assert!(ids.iter().any(|id| !near(id, None)), "{}", f.name);
    }
}

/// 小さい箱に線が集まると、間隔は詰まるが、1 点には重ならず、詰まったことが結果に出る。
#[test]
fn crowded_sides_are_reported_and_ports_stay_apart() {
    let links: Vec<_> = (1..60).map(|i| (0, i)).collect();
    let f = Figure::new("小さい箱に集まる", 60, &links);
    let d = f.checked();
    let mut s = sizes(&d);
    s.nodes.insert(
        "n1".into(),
        Size {
            width: 20.0,
            height: 10.0,
        },
    );
    for a in ALL {
        let l = lay(&f.name, &d, &s, &LayoutOptions::new(a, GAP));
        assert!(!l.crowded.is_empty());
        assert!(l
            .crowded
            .iter()
            .all(|c| c.node_id == "n1" && c.gap > 0.0 && c.gap < GAP));
        // 1 つの辺に寄せず、4 辺に散らす。
        let sides: std::collections::BTreeSet<Side> = l
            .edges
            .iter()
            .map(|e| {
                if e.from.node_id == "n1" {
                    e.from.side
                } else {
                    e.to.side
                }
            })
            .collect();
        assert_eq!(sides.len(), 4);
    }
    // 広い箱なら詰まらない。
    s.nodes.insert(
        "n1".into(),
        Size {
            width: 800.0,
            height: 600.0,
        },
    );
    let l = lay(&f.name, &d, &s, &LayoutOptions::new(Arrangement::Free, GAP));
    assert!(l.crowded.is_empty(), "{:?}", l.crowded);
}

/// 空いている辺があるうちは、つなぎ口を詰めない。
#[test]
fn free_sides_are_used_before_ports_are_squeezed() {
    let small = Size {
        width: 24.0,
        height: 24.0,
    };
    // 24 の辺には、角を空けて 12 の間隔で 2 本ずつ入る。4 辺で 8 本。
    for lines in 1..=5 {
        let links = vec![(0, 1); lines];
        let f = Figure::new("小さい 2 箱", 2, &links)
            .one_way()
            .without_texts();
        let d = f.checked();
        let mut s = sizes(&d);
        s.nodes.values_mut().for_each(|n| *n = small);
        for a in ALL {
            let l = lay(&f.name, &d, &s, &LayoutOptions::new(a, GAP));
            assert!(l.crowded.is_empty(), "{lines} 本 {a:?}: {:?}", l.crowded);
        }
    }
    // 中心の箱のまわりに 8 本。
    let links: Vec<_> = (1..9).map(|i| (0, i)).collect();
    let f = Figure::new("小さい中心", 9, &links).without_texts();
    let d = f.checked();
    let mut s = sizes(&d);
    s.nodes.insert("n1".into(), small);
    for a in ALL {
        let l = lay(&f.name, &d, &s, &LayoutOptions::new(a, GAP));
        assert!(l.crowded.is_empty(), "{a:?}: {:?}", l.crowded);
    }
}

#[test]
fn unusable_sizes_are_rejected() {
    let d = examples()[0].checked();
    let options = LayoutOptions::new(Arrangement::Free, GAP);
    let good = sizes(&d);
    type Pick = fn(&mut Sizes) -> &mut std::collections::BTreeMap<String, Size>;
    let kinds: [(SizeTarget, &str, Pick); 3] = [
        (SizeTarget::Node, "n3", |s| &mut s.nodes),
        (SizeTarget::EdgeText, "e5", |s| &mut s.edge_texts),
        (SizeTarget::GroupName, "g2", |s| &mut s.group_names),
    ];
    for (what, id, of) in kinds {
        let mut s = good.clone();
        of(&mut s).remove(id).expect("大きさがある");
        let missing = LayoutError::MissingSize {
            what,
            id: id.into(),
        };
        assert_eq!(d.layout(&s, &options), Err(missing.clone()));
        assert!(missing.to_string().contains(id));
        for v in [0.0, -1.0, f64::INFINITY, f64::NEG_INFINITY, f64::NAN, 1e9] {
            for size in [
                Size {
                    width: v,
                    height: 10.0,
                },
                Size {
                    width: 10.0,
                    height: v,
                },
            ] {
                let mut s = good.clone();
                of(&mut s).insert(id.into(), size);
                let error = d.layout(&s, &options).unwrap_err();
                assert!(error.to_string().contains(id));
                let LayoutError::InvalidSize {
                    what: got, id: at, ..
                } = error
                else {
                    panic!("{error:?}");
                };
                assert_eq!((got, at.as_str()), (what, id));
            }
        }
    }
}

/// 文字が空の線・箱の無い枠・図に無い ID の大きさは要らない。
#[test]
fn unused_sizes_are_not_required_or_checked() {
    let f = Figure::new("空", 2, &[(0, 1)])
        .without_texts()
        .grouped(&[("空の枠", vec![])]);
    let d = f.checked();
    let mut s = sizes(&d);
    s.group_names.clear();
    assert!(s.edge_texts.is_empty());
    s.nodes.insert(
        "other".into(),
        Size {
            width: f64::NAN,
            height: 0.0,
        },
    );
    lay(&f.name, &d, &s, &LayoutOptions::new(Arrangement::Free, GAP));
}

#[test]
fn unusable_options_are_rejected() {
    let d = examples()[0].checked();
    let s = sizes(&d);
    for v in [0.0, -1.0, f64::INFINITY, f64::NAN] {
        assert_eq!(
            d.layout(&s, &LayoutOptions::new(Arrangement::Free, v)),
            Err(LayoutError::InvalidOptions)
        );
        let mut options = LayoutOptions::new(Arrangement::Free, GAP);
        options.max.height = v;
        assert_eq!(d.layout(&s, &options), Err(LayoutError::InvalidOptions));
    }
    // 間隔に比べて大きすぎる上限は、小数の誤差でつなぎ口が重なり得るので断る。
    let mut options = LayoutOptions::new(Arrangement::Free, GAP);
    options.max.width = GAP * LayoutOptions::MOST_GAPS * 1.01;
    assert_eq!(d.layout(&s, &options), Err(LayoutError::InvalidOptions));
    let mut options = LayoutOptions::new(Arrangement::Free, GAP);
    options.center = Some("n99".into());
    let error = d.layout(&s, &options).unwrap_err();
    assert_eq!(error, LayoutError::UnknownCenter { id: "n99".into() });
    assert!(error.to_string().contains("n99"));
    // 渡された値がどんな文字列でも、表示は 1 行に短く整える。
    let id = format!("a\nb{}", "長".repeat(500));
    options.center = Some(id.clone());
    let error = d.layout(&s, &options).unwrap_err();
    assert_eq!(error, LayoutError::UnknownCenter { id });
    let shown = error.to_string();
    assert!(
        !shown.contains('\n') && shown.chars().count() < 80,
        "{shown}"
    );
    assert!(!LayoutError::InvalidOptions.to_string().is_empty());
}

/// 版面の上限を超えたら、縮めずに、件数と要る大きさを返す。ちょうどの大きさなら収まる。
#[test]
fn too_large_figures_are_refused_with_counts_and_never_shrunk() {
    let f = shapes(40).remove(4);
    let d = f.checked();
    let s = sizes(&d);
    for a in ALL {
        let mut options = LayoutOptions::new(a, GAP);
        let l = lay(&f.name, &d, &s, &options);
        options.max = l.size;
        assert_eq!(lay(&f.name, &d, &s, &options), l);
        // 通り道を変えても入らない狭さにする（少しだけ狭いなら、変えて収めることがある）。
        options.max.width = l.size.width / 3.0;
        let error = d.layout(&s, &options).unwrap_err();
        assert_eq!(
            error,
            LayoutError::TooLarge {
                nodes: 40,
                edges: 80,
                needed: l.size,
                max: options.max
            }
        );
        assert!(error.to_string().contains("箱 40 個・線 80 本は多すぎて"));
    }
}

/// 版面に入らなければ、線を出す辺や箱の並べ方を変えて収める。
#[test]
fn other_routes_and_places_are_tried_before_giving_up() {
    let size = |width, height| Size { width, height };
    // 箱より長い文字の付いた、自分への線。上下の辺から出すと列が広がり、左右から出せば収まる。
    let mut f = Figure::new("自分への線", 1, &[]);
    f.d.edges = vec![edge(1, 1, 1, Direction::TwoWay, "長い文字")];
    let d = f.checked();
    let mut s = Sizes::default();
    s.nodes.insert("n1".into(), size(32.0, 48.0));
    s.edge_texts.insert("e1".into(), size(158.0, 14.3));
    for a in ALL {
        let mut options = LayoutOptions::new(a, GAP);
        options.max = size(280.0, 160.0);
        let l = lay(&f.name, &d, &s, &options);
        assert!(l.crowded.is_empty(), "{a:?}: {:?}", l.crowded);
    }
    // 自分への線 2 本。2 本とも替えて、はじめて収まる。
    let cases = [
        (
            Arrangement::TopToBottom,
            size(32.0, 48.0),
            [size(80.0, 15.0); 2],
            size(262.0, 144.0),
        ),
        (
            Arrangement::LeftToRight,
            size(101.0, 37.0),
            [size(130.0, 23.0), size(146.0, 28.0)],
            size(260.0, 240.0),
        ),
    ];
    for (a, node, texts, max) in cases {
        let mut f = Figure::new("自分への線 2 本", 1, &[]);
        f.d.edges = [1, 2]
            .map(|i| edge(i, 1, 1, Direction::OneWay, "文字"))
            .to_vec();
        let mut s = Sizes::default();
        s.nodes.insert("n1".into(), node);
        s.edge_texts = ["e1", "e2"]
            .map(String::from)
            .into_iter()
            .zip(texts)
            .collect();
        let mut options = LayoutOptions::new(a, GAP);
        options.max = max;
        let l = lay(&f.name, &f.checked(), &s, &options);
        assert!(l.crowded.is_empty(), "{a:?}: {:?}", l.crowded);
    }
    // 箱 2 個を結ぶ線。横長の版面でも縦長の版面でも収まる。
    let d = Figure::new("2 個", 2, &[(0, 1)]).without_texts().checked();
    let s = sizes(&d);
    for max in [size(350.0, 100.0), size(200.0, 180.0)] {
        let mut options = LayoutOptions::new(Arrangement::Free, GAP);
        options.max = max;
        lay("2 個", &d, &s, &options);
    }
}

/// 枠の名前を置く所が線でふさがっていれば、場所を足して、線と重ならないようにする。
#[test]
fn frame_names_get_their_own_room_when_lines_are_in_the_way() {
    // 枠の中の 1 個の箱に、上から 6 本の線が入る。名前は箱より長い。
    let links: Vec<_> = (1..7).map(|i| (i, 0)).collect();
    let f = Figure::new("名前の場所", 7, &links)
        .one_way()
        .without_texts()
        .grouped(&[("箱より長い名前の付いた枠", vec![0])]);
    let d = f.checked();
    let s = sizes(&d);
    let mut options = LayoutOptions::new(Arrangement::TopToBottom, GAP);
    let l = lay(&f.name, &d, &s, &options);
    assert!(l.groups[0].name.width > s.nodes["n1"].width);
    // 場所を足す余裕が無ければ、断らずに、足さない配置を返す。
    options.max.width = l.size.width - 1.0;
    let tight = lay(&f.name, &d, &s, &options);
    assert!(tight.size.width < l.size.width);
    // 重なったことは、結果で分かる。
    assert!(l.crossed_names.is_empty());
    assert_eq!(tight.crossed_names, ["g1"]);

    // 2 つの枠のうち 1 つにだけ足せる版面なら、足せる方には足す。
    let d = Figure::new("枠 2 つ", 4, &[(0, 1), (2, 3)])
        .one_way()
        .without_texts()
        .grouped(&[("甲", vec![1]), ("乙", vec![3])])
        .checked();
    let mut s = sizes(&d);
    for name in s.group_names.values_mut() {
        *name = Size {
            width: 180.0,
            height: 16.0,
        };
    }
    options.max = Size {
        width: 650.0,
        height: 250.0,
    };
    let l = lay("枠 2 つ", &d, &s, &options);
    assert_eq!(l.crossed_names.len(), 1, "{:?}", l.size);
}

/// 名前のすぐ脇を線が通るだけなら、横切る枠として載せない。
#[test]
fn frame_names_beside_a_line_are_not_reported_as_crossed() {
    let size = |width, height| Size { width, height };
    let one = Figure::new("脇を通る線", 2, &[(0, 1)]).grouped(&[("甲", vec![1])]);
    let two = Figure::new("脇を通る線 2 本", 4, &[(0, 1), (2, 3)])
        .grouped(&[("甲", vec![1]), ("乙", vec![3])]);
    for (f, name, max) in [
        (one, size(52.0, 16.0), size(156.0, 300.0)),
        (two, size(64.0, 16.0), size(350.0, 250.0)),
    ] {
        let d = f.one_way().without_texts().checked();
        let mut s = sizes(&d);
        s.group_names.values_mut().for_each(|n| *n = name);
        let mut options = LayoutOptions::new(Arrangement::TopToBottom, GAP);
        options.max = max;
        let l = lay("脇を通る線", &d, &s, &options);
        assert_eq!(looks(&l).name_hits, 0);
        assert!(l.crossed_names.is_empty(), "{max:?} {:?}", l.crossed_names);
    }
}

/// 小さすぎる箱は断る。受け入れるいちばん小さい箱なら、上限の数の線を集めても、つなぎ口は 1 点に重ならない。
#[test]
fn boxes_too_small_to_separate_ports_are_refused() {
    let links: Vec<_> = (1..60)
        .map(|i| (0, i))
        .chain(std::iter::repeat_n((0, 0), 61))
        .collect();
    let d = Figure::new("極小の箱", 60, &links)
        .without_texts()
        .checked();
    let mut s = sizes(&d);
    let options = LayoutOptions::new(Arrangement::Free, GAP);
    let least = GAP * LayoutOptions::LEAST_GAPS;
    let mut set = |side: f64| {
        let size = Size {
            width: side,
            height: side,
        };
        s.nodes.insert("n1".into(), size);
        s.clone()
    };
    let l = d.layout(&set(least), &options).unwrap();
    let least_gap = l
        .crowded
        .iter()
        .map(|c| c.gap)
        .fold(f64::INFINITY, f64::min);
    assert!(least_gap > least * 1e-3, "{least_gap}");
    for side in [least * 0.99, 1e-14, f64::MIN_POSITIVE] {
        let error = d.layout(&set(side), &options).unwrap_err();
        assert!(matches!(
            error,
            LayoutError::InvalidSize {
                what: SizeTarget::Node,
                ..
            }
        ));
    }
}

/// 小数の単位（インチなど）でも、要る大きさと上限を、表示で見分けられる。
#[test]
fn too_large_message_keeps_fractions() {
    let d = Figure::new("小数", 1, &[]).checked();
    let mut s = sizes(&d);
    s.nodes.insert(
        "n1".into(),
        Size {
            width: 1.5,
            height: 1.5,
        },
    );
    let mut options = LayoutOptions::new(Arrangement::Free, 0.1);
    let needed = lay("小数", &d, &s, &options).size;
    options.max = Size {
        width: 1.55,
        height: 1.525,
    };
    let shown = d.layout(&s, &options).unwrap_err().to_string();
    for v in [needed.width, needed.height, 1.55, 1.525] {
        assert!(shown.contains(&v.to_string()), "{v}: {shown}");
    }
}

/// 単位を変えても（全部を同じ倍率にしても）、並びは同じで、大きさだけが変わる。
#[test]
fn result_scales_with_the_unit() {
    let d = examples()[1].checked();
    let s = sizes(&d);
    let times = |size: &mut Size| {
        size.width *= 8.0;
        size.height *= 8.0;
    };
    let mut large = s.clone();
    large.nodes.values_mut().for_each(times);
    large.edge_texts.values_mut().for_each(times);
    large.group_names.values_mut().for_each(times);
    for a in ALL {
        let small = lay("元", &d, &s, &LayoutOptions::new(a, GAP));
        let large = lay("8 倍", &d, &large, &LayoutOptions::new(a, GAP * 8.0));
        assert!((small.size.width * 8.0 - large.size.width).abs() < 1e-6);
        for (x, y) in small.edges.iter().zip(&large.edges) {
            assert_eq!((x.from.side, x.to.side), (y.from.side, y.to.side));
        }
    }
}

/// 長い文字（上限の 40 字）と、文字より小さい箱でも、文字は縮まず、重ならない。
#[test]
fn long_texts_keep_their_size() {
    let mut f = Figure::new("長い文字", 4, &[]);
    let long = "長".repeat(diagram::limits::MAX_EDGE_TEXT_CHARS);
    for (i, (a, b)) in [(1, 2), (2, 3), (1, 3), (3, 4), (1, 1), (2, 1)]
        .into_iter()
        .enumerate()
    {
        f.d.edges.push(edge(i + 1, a, b, Direction::OneWay, &long));
    }
    let d = f.checked();
    let s = sizes(&d);
    for a in ALL {
        let l = lay(&f.name, &d, &s, &LayoutOptions::new(a, GAP));
        for e in &l.edges {
            let (t, want) = (e.text.unwrap(), s.edge_texts[&e.id]);
            assert_eq!((t.width, t.height), (want.width, want.height));
        }
    }
}

/// 検査そのものの確かめ。結果をわざと壊すと、条件ごとに見つかる。
#[test]
fn inspection_finds_broken_layouts() {
    let d = examples()[1].checked();
    let s = sizes(&d);
    let options = LayoutOptions::new(Arrangement::TopToBottom, GAP);
    let good = lay("元", &d, &s, &options);
    type Break = fn(&mut Layout);
    let cases: [(&str, Break); 10] = [
        ("重なる", |l| l.nodes[1].rect = l.nodes[0].rect),
        ("はみ出す", |l| l.nodes[0].rect.x = -50.0),
        ("大きさが変わった", |l| l.nodes[0].rect.width *= 0.5),
        ("の上を通る", |l| {
            let r = l.nodes[8].rect;
            l.edges[0].points[1].y = r.y + 5.0;
            l.edges[0].points[2].y = r.y + 5.0;
            l.edges[0].points[2].x = r.right() + 5.0;
        }),
        ("斜め", |l| l.edges[0].points[1].x += 3.0),
        ("文字が箱", |l| l.edges[1].text = Some(l.nodes[3].rect)),
        ("内外が違う", |l| l.groups[0].rect.height = 60.0),
        ("つなぎ口が重なる", |l| {
            l.edges[4].from = l.edges[2].to.clone();
        }),
        ("申告と違う", |l| l.against_flow.clear()),
        ("同じ所を通る", |l| {
            l.edges[1].points = l.edges[0].points.clone();
        }),
    ];
    for (word, spoil) in cases {
        let mut l = good.clone();
        spoil(&mut l);
        let bad = problems(&d, &s, &options, &l);
        assert!(bad.iter().any(|b| b.contains(word)), "{word}: {bad:?}");
    }
}
