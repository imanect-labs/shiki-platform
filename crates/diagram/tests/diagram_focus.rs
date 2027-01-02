//! 線の多い図を分ける・絞る、線の文字の言葉、確認用の SVG。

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
#[path = "common/svg.rs"]
mod svg;

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write;

use diagram::{
    AliasCandidate, Arrangement, CheckedDiagram, Direction, LayoutError, LayoutOptions, PartLimit,
    Size,
};
use figures::{busy, edge, examples, shapes, sizes, Figure, GAP};

const ALL: [(Arrangement, &str); 3] = [
    (Arrangement::TopToBottom, "上から下"),
    (Arrangement::LeftToRight, "左から右"),
    (Arrangement::Free, "自由"),
];

/// 線の数だけを抑える（箱の数では分けない）。
fn up_to(edges: usize) -> PartLimit {
    PartLimit { nodes: 60, edges }
}

fn ids(d: &CheckedDiagram) -> (Vec<&str>, Vec<&str>) {
    let d = d.diagram();
    (
        d.nodes.iter().map(|n| n.id.as_str()).collect(),
        d.edges.iter().map(|e| e.id.as_str()).collect(),
    )
}

#[test]
fn around_keeps_only_the_lines_of_one_box() {
    let mut f = Figure::new("絞る", 6, &[(0, 1), (2, 0), (1, 2), (0, 0), (3, 4)])
        .grouped(&[("残る枠", vec![1]), ("消える枠", vec![3])]);
    let pair = |a: &str, b: &str| AliasCandidate {
        first: a.into(),
        second: b.into(),
    };
    f.d.alias_candidates = vec![pair("n1", "n2"), pair("n1", "n5")];
    let d = f.checked();
    let near = d.around("n1").unwrap();
    assert_eq!(ids(&near), (vec!["n1", "n2", "n3"], vec!["e1", "e2", "e4"]));
    assert_eq!(near.diagram().groups.len(), 1);
    assert_eq!(near.diagram().alias_candidates, [pair("n1", "n2")]);
    // 絞った図も、検査を通る形のまま。
    assert_eq!(near.diagram().clone().check().unwrap(), near);
    assert_eq!(ids(&d.around("n6").unwrap()), (vec!["n6"], vec![]));
    assert!(d.around("n7").is_none());
}

#[test]
fn split_shows_every_line_exactly_once() {
    let mut figures = shapes(40);
    figures.push(busy());
    for f in figures {
        let d = f.checked();
        for max in [1, 8, 12] {
            let parts = d.split(up_to(max)).unwrap();
            let mut lines = Vec::new();
            let mut nodes = BTreeSet::new();
            for p in &parts {
                let (n, e) = ids(&p.diagram);
                nodes.extend(n.iter().copied());
                lines.extend(e.iter().copied());
                assert_eq!(p.diagram.diagram().clone().check().unwrap(), p.diagram);
                assert!(e.len() <= max, "{}", f.name);
                match &p.center {
                    Some(c) => assert!(n.contains(&c.as_str())),
                    None => assert!(e.is_empty()),
                }
            }
            lines.sort_unstable();
            let mut all = ids(&d).1;
            all.sort_unstable();
            assert_eq!(lines, all, "{}", f.name);
            assert_eq!(nodes.len(), 40.min(d.diagram().nodes.len()), "{}", f.name);
        }
    }
}

#[test]
fn small_figures_are_not_split() {
    let d = Figure::new("小さい", 4, &[(0, 1), (0, 2)]).checked();
    let parts = d.split(up_to(2)).unwrap();
    assert_eq!(parts.len(), 1);
    assert_eq!(parts[0].diagram, d);
    assert_eq!(parts[0].center.as_deref(), Some("n1"));
    // 離れた固まりがあっても、線の無い箱があっても、本数が収まれば分けない。
    let islands = Figure::new("離れた固まり", 5, &[(0, 1), (2, 3)]).checked();
    let parts = islands.split(up_to(10)).unwrap();
    assert_eq!((parts.len(), &parts[0].diagram), (1, &islands));
    let alone = Figure::new("線が無い", 3, &[])
        .checked()
        .split(up_to(5))
        .unwrap();
    assert_eq!((alone.len(), &alone[0].center), (1, &None));
    assert!(Figure::new("空", 0, &[])
        .checked()
        .split(up_to(5))
        .unwrap()
        .is_empty());
}

/// 線の無い箱は、分けたときも落とさず、最後の 1 枚にまとめる。
#[test]
fn boxes_without_lines_go_to_the_last_part() {
    let d = Figure::new("線の無い箱", 6, &[(0, 1), (0, 2), (3, 2)]).checked();
    let parts = d.split(up_to(2)).unwrap();
    let last = parts.last().unwrap();
    assert_eq!(
        (&last.center, ids(&last.diagram)),
        (&None, (vec!["n5", "n6"], vec![]))
    );
    let before = &parts[..parts.len() - 1];
    assert!(before
        .iter()
        .all(|p| p.center.is_some() && !ids(&p.diagram).0.contains(&"n5")));
}

/// 版面に収まらない図も、分ければ必ず小さくなる（同じ 2 箱の間の多数の線・線の無い多数の箱）。
#[test]
fn figures_too_large_for_the_page_can_be_split_until_they_fit() {
    let parallel = Figure::new("2 箱の間の 30 本", 2, &[(0, 1); 30]);
    let alone = Figure::new("線の無い 20 個", 20, &[]);
    for f in [parallel, alone] {
        let d = f.checked();
        let s = sizes(&d);
        let mut options = LayoutOptions::new(Arrangement::Free, GAP);
        options.max = Size {
            width: 400.0,
            height: 300.0,
        };
        let error = d.layout(&s, &options).unwrap_err();
        assert!(matches!(error, LayoutError::TooLarge { .. }));
        let parts = d.split(PartLimit { nodes: 4, edges: 2 }).unwrap();
        let (mut nodes, mut lines) = (BTreeSet::new(), 0);
        for p in &parts {
            let (n, e) = ids(&p.diagram);
            assert!(n.len() <= 4 && e.len() <= 2);
            nodes.extend(n.iter().map(|id| (*id).to_owned()));
            lines += e.len();
            p.diagram.layout(&s, &options).unwrap();
        }
        assert_eq!(
            (nodes.len(), lines),
            (d.diagram().nodes.len(), d.diagram().edges.len())
        );
    }
}

/// 満たせる上限はそのまま守り、全部を残せない上限は、要る最小の上限を添えて断る。
#[test]
fn part_limits_are_kept_exactly_or_refused() {
    let limit = |nodes, edges| PartLimit { nodes, edges };
    let refused = |f: &Figure, max: PartLimit, least: PartLimit| {
        let error = f.checked().split(max).unwrap_err();
        assert_eq!(error.least, least);
        assert!(error
            .to_string()
            .contains(&format!("箱 {} 個・線 {} 本", least.nodes, least.edges)));
        assert!(f.checked().split(least).is_ok());
    };
    // 線が無ければ、箱 1 個・線 0 本ずつに分けられ、1 枚なら収まる版面に収まる。
    let alone = Figure::new("孤立した 2 個", 2, &[]);
    let d = alone.checked();
    let mut options = LayoutOptions::new(Arrangement::Free, GAP);
    options.max = Size {
        width: 150.0,
        height: 100.0,
    };
    assert!(d.layout(&sizes(&d), &options).is_err());
    let parts = d.split(limit(1, 0)).unwrap();
    assert_eq!(parts.len(), 2);
    for p in &parts {
        assert_eq!(p.diagram.diagram().nodes.len(), 1);
        p.diagram.layout(&sizes(&d), &options).unwrap();
    }
    refused(&alone, limit(0, 0), limit(1, 0));
    // 自分への線だけなら、箱は 1 個でよい。
    let loops = Figure::new("自分への線", 2, &[(0, 0), (0, 0), (1, 1)]);
    assert_eq!(loops.checked().split(limit(1, 1)).unwrap().len(), 3);
    refused(&loops, limit(1, 0), limit(1, 1));
    // 別の箱を結ぶ線があれば、箱 2 個・線 1 本が要る。
    let line = Figure::new("線 1 本", 2, &[(0, 1)]);
    refused(&line, limit(2, 0), limit(2, 1));
    refused(&line, limit(1, 1), limit(2, 1));
    // 図が空なら、分けるものが無い。
    assert_eq!(
        Figure::new("空", 0, &[]).checked().split(limit(0, 0)),
        Ok(Vec::new())
    );
}

/// 箱と線の順番を入れ替えても、各ページに同じ箱と線が入る。
#[test]
fn split_does_not_depend_on_the_input_order() {
    let mut figures = shapes(20);
    figures.push(busy());
    figures.push(Figure::new(
        "中心と 3 個、孤立した 5 個",
        9,
        &[(0, 1), (0, 2), (0, 3)],
    ));
    let pages = |d: &CheckedDiagram, max| -> Vec<_> {
        let parts = d.split(max).unwrap();
        let sorted = |mut v: Vec<&str>| {
            v.sort_unstable();
            v.join(" ")
        };
        let page = |p: &diagram::Part| {
            let (nodes, edges) = ids(&p.diagram);
            (p.center.clone(), sorted(nodes), sorted(edges))
        };
        parts.iter().map(page).collect()
    };
    for f in figures {
        let mut other = f.d.clone();
        other.nodes.reverse();
        other.edges.reverse();
        other.groups.reverse();
        let other = other.check().unwrap();
        for max in [PartLimit { nodes: 3, edges: 2 }, up_to(8)] {
            assert_eq!(pages(&f.checked(), max), pages(&other, max), "{}", f.name);
        }
    }
}

/// 箱 15・線 27 の図を分けると、どの 1 枚でも線の交差は 1 つまでで、線の文字を横切る線は無い。
#[test]
fn split_parts_of_a_busy_figure_are_easy_to_follow() {
    let d = busy().checked();
    assert_eq!((d.diagram().nodes.len(), d.diagram().edges.len()), (15, 27));
    let s = sizes(&d);
    let parts = d.split(up_to(10)).unwrap();
    assert!(parts.len() <= 4, "{}", parts.len());
    for p in &parts {
        let mut options = LayoutOptions::new(Arrangement::Free, GAP);
        options.center.clone_from(&p.center);
        let l = p.diagram.layout(&s, &options).unwrap();
        let bad = inspect::problems(&p.diagram, &s, &options, &l);
        assert!(bad.is_empty(), "{bad:?}");
        let looks = inspect::looks(&l);
        assert!(looks.crossings <= 1 && looks.text_hits == 0, "{looks:?}");
    }
}

/// 線の文の印だけが箱の名前に替わり、印の無い「始点」「終点」は変わらない。
#[test]
fn marks_in_line_texts_become_box_names() {
    let mut f = Figure::new("印", 2, &[]);
    f.d.nodes[0].name = "佐野「旧姓」".into();
    // 名前に印と同じ字があっても、もう一度は替えない。
    f.d.nodes[1].name = "倉庫{from}".into();
    let cases = [
        ("{to}の分も立て替えた", "「倉庫{from}」の分も立て替えた"),
        ("{from}の承認後に送る", "「佐野『旧姓』」の承認後に送る"),
        (
            "{to}と{from}、{to}",
            "「倉庫{from}」と「佐野『旧姓』」、「倉庫{from}」",
        ),
        ("{from}{to}", "「佐野『旧姓』」「倉庫{from}」"),
        ("{{to}}", "{「倉庫{from}」}"),
        ("{form}と{from と{TO}", "{form}と{from と{TO}"),
        ("始点が終点に貸した", "始点が終点に貸した"),
        ("終点駅・最終点検・迂回終点", "終点駅・最終点検・迂回終点"),
        ("貸した", "貸した"),
        ("", ""),
    ];
    for (text, want) in cases {
        f.d.edges = vec![edge(1, 1, 2, Direction::OneWay, text)];
        let d = f.checked();
        assert_eq!(d.edge_texts()[0].text, want);
        // 大きさを測るのも描くのも、名前に替えた文。
        let l = d
            .layout(&sizes(&d), &LayoutOptions::new(Arrangement::Free, GAP))
            .unwrap();
        assert_eq!(l.edges[0].text.is_some(), !want.is_empty());
        assert!(svg::svg(&d, &l).contains(&svg::escape(want)));
    }
    // 線の向きを逆にすると、入る名前も逆になる。
    f.d.edges = vec![edge(1, 2, 1, Direction::OneWay, "{to}へ")];
    assert_eq!(f.checked().edge_texts()[0].text, "「佐野『旧姓』」へ");

    // 1 文でも、印の無い言葉は変わらない。
    f.d.edges[0].sentence = "{from}が{to}の終点駅を最終点検した".into();
    assert_eq!(
        f.checked().sentences()[0].text,
        "「倉庫{from}」が「佐野『旧姓』」の終点駅を最終点検した"
    );
    // AI への説明に、印の使い方と例がある。
    let schema = diagram::json_schema().to_string();
    assert!(schema.contains("{to}の分も立て替えた"));

    // 題材の図を描いた SVG に、「始点」「終点」は出ない。
    for f in examples() {
        let d = f.checked();
        let l = d
            .layout(&sizes(&d), &LayoutOptions::new(Arrangement::Free, GAP))
            .unwrap();
        let drawn = svg::svg(&d, &l);
        assert!(!drawn.contains("始点") && !drawn.contains("終点"));
    }
}

/// 名前や文に印付けの文字があっても、SVG の要素にならない。
#[test]
fn svg_escapes_every_text() {
    let mut f = Figure::new("埋め込み", 2, &[]).grouped(&[("</text><script>g</script>", vec![0])]);
    f.d.nodes[0].name = "<script>alert('x')</script>".into();
    f.d.nodes[1].name = "\" onload=\"x & y".into();
    f.d.edges = vec![edge(1, 1, 2, Direction::TwoWay, "</text><image href='x'/>")];
    let d = f.checked();
    let l = d
        .layout(&sizes(&d), &LayoutOptions::new(Arrangement::Free, GAP))
        .unwrap();
    let drawn = svg::svg(&d, &l);
    assert!(
        !drawn.contains("<script") && !drawn.contains("<image") && !drawn.contains("\" onload")
    );
    assert!(drawn.contains("&lt;script&gt;alert(&#39;x&#39;)&lt;/script&gt;"));
    assert_eq!(drawn.matches("<text").count(), 4);
    assert_eq!(drawn.matches("</text>").count(), 4);
}

/// 確認用の SVG を書き出す。`DIAGRAM_SVG_DIR=<場所>` を付けたときだけ動く。
#[test]
fn write_svg_files_when_asked() {
    let Ok(dir) = std::env::var("DIAGRAM_SVG_DIR") else {
        return;
    };
    std::fs::create_dir_all(&dir).unwrap();
    let write = |name: String, d: &CheckedDiagram, a: Arrangement, center: Option<String>| {
        let mut options = LayoutOptions::new(a, GAP);
        options.center = center;
        let l = d.layout(&sizes(d), &options).unwrap();
        std::fs::write(format!("{dir}/{name}.svg"), svg::svg(d, &l)).unwrap();
    };
    let mut figures = examples();
    for n in [20, 40] {
        figures.extend(shapes(n).into_iter().map(|mut f| {
            f.name = format!("{}{n}", f.name);
            f
        }));
    }
    for f in &figures {
        for (a, name) in ALL {
            write(format!("{}-{name}", f.name), &f.checked(), a, None);
        }
    }
    let d = busy().checked();
    for (i, p) in d.split(up_to(10)).unwrap().into_iter().enumerate() {
        write(
            format!("分けた図-{}", i + 1),
            &p.diagram,
            Arrangement::Free,
            p.center,
        );
    }
    let near = d.around("n6").unwrap();
    write(
        "絞った図".into(),
        &near,
        Arrangement::Free,
        Some("n6".into()),
    );
}

/// 計算時間の表を書き出す。`DIAGRAM_BENCH=<ファイル>` を付けたときだけ動く（release ビルドで測る）。
#[test]
fn write_timings_when_asked() {
    let Ok(file) = std::env::var("DIAGRAM_BENCH") else {
        return;
    };
    let mut worst: BTreeMap<(usize, usize, usize), (f64, String)> = BTreeMap::new();
    for n in [12, 20, 40, 60] {
        for f in shapes(n) {
            let d = f.checked();
            let s = sizes(&d);
            for (k, (a, _)) in ALL.into_iter().enumerate() {
                let options = LayoutOptions::new(a, GAP);
                let mut times: Vec<f64> = (0..15)
                    .map(|_| {
                        let start = std::time::Instant::now();
                        std::hint::black_box(d.layout(&s, &options).unwrap());
                        start.elapsed().as_secs_f64() * 1000.0
                    })
                    .collect();
                times.sort_by(f64::total_cmp);
                let entry = worst.entry((n, d.diagram().edges.len(), k)).or_default();
                if times[7] > entry.0 {
                    *entry = (times[7], f.name.clone());
                }
            }
        }
    }
    let mut out = String::from(
        "| 箱 | 線 | 向き | 中央値がいちばん長い形 | ミリ秒 |\n|---|---|---|---|---|\n",
    );
    for ((n, e, k), (ms, name)) in worst {
        writeln!(out, "| {n} | {e} | {} | {name} | {ms:.1} |", ALL[k].1).unwrap();
    }
    std::fs::write(file, out).unwrap();
}
