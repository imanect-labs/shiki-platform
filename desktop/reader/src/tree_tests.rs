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
        sealed: kind == Kind::Password,
        identity: Vec::new(),
    }
}

fn at(mut raw: Raw, x: i32, y: i32, width: i32, height: i32) -> Raw {
    raw.rect = Some(Rect {
        x,
        y,
        width,
        height,
    });
    raw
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
fn tabs_that_hold_their_page_are_not_taken_for_documents() {
    // 選ばれたタブが、ページの中身を子に持つ（WPF）。ページは見出しの下にある。
    let page = |close: Option<i32>| {
        let mut nodes = vec![
            (None, at(raw(Kind::Tab, "Printer"), 0, 0, 80, 20)),
            (None, at(raw(Kind::Tab, "General"), 80, 0, 80, 20)),
            (Some(0), at(raw(Kind::Other, ""), 0, 19, 400, 300)),
            (
                Some(2),
                at(raw(Kind::Button, "Add printer"), 10, 40, 90, 20),
            ),
            (
                Some(2),
                at(raw(Kind::TextBox, "Printer name"), 10, 70, 90, 20),
            ),
        ];
        if let Some(x) = close {
            nodes.push((Some(0), at(raw(Kind::Button, "x"), x, 4, 16, 12)));
        }
        names(tree("", nodes), Depth::Names, &Limits::default()).0
    };
    assert_eq!(
        page(None),
        ["Printer", "Add printer", "Printer name", "General"]
    );
    // 見出しに閉じるボタンがあれば文書のタブなので、ページの中の同じ名前も伏せる。見出しの端から、はみ出していても
    // 同じ（80 は見出しの右端）。
    for x in [60, 74, 79, -15] {
        assert_eq!(page(Some(x)), ["", "", "", "x", ""], "{x}");
    }
    // 見出しから離れていれば、ページのボタン。
    assert_eq!(page(Some(200))[0], "Printer");
}

#[test]
fn tabs_are_withheld_when_the_rest_of_the_strip_is_unread() {
    // （並びの親, 読み残しのある所）。並びが窓の直下にあるときも同じ。
    for strip in [None, Some(0)] {
        let mut tree = Tree::default();
        let mut queue = Queue::new(());
        let node = |parent, kind, name: &str| Node {
            parent,
            order: 0,
            raw: raw(kind, name),
            handle: (),
        };
        let mut nodes = vec![node(None, Kind::Other, "")];
        nodes.push(node(strip, Kind::Tab, "MARK"));
        let next = match strip {
            None => Next::Beside(()),
            Some(n) => Next::Inside(n, ()),
        };
        let batch = Batch {
            nodes,
            next: vec![next],
            late: false,
            missing: false,
        };
        tree.add(None, batch, &mut queue, &mut Vec::new(), 9);
        let (got, _) = names(tree, Depth::Names, &Limits::default());
        assert_eq!(got, [""], "{strip:?}");
    }
}

#[test]
fn nothing_inside_an_unconfirmed_field_is_returned() {
    let mut field = raw(Kind::TextBox, "code");
    field.sealed = true;
    let nodes = vec![
        (None, field),
        (Some(0), raw(Kind::Text, "TYPED-MARK")),
        (Some(0), raw(Kind::Other, "")),
        (Some(2), raw(Kind::Text, "TYPED-MARK")),
    ];
    let (got, _) = names(tree("", nodes), Depth::Contents, &Limits::default());
    assert_eq!(got, ["code"]);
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
