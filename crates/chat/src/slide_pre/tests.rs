//! コード（pre）の高さ・幅・後ろの部品の検出の単体テスト。寸法は描いて測った値。

use super::*;

fn slide(body: &str) -> String {
    format!(r#"<section class="layout-content">{body}</section>"#)
}

const HEAD: &str = r#"<p class="eyebrow">TypeScript 例 2/2</p><h2>決済の再送は冪等性キーで同じ操作に束ねる</h2><p class="lead">タイムアウト時、決済が完了していて応答だけ失われた可能性があります。同じ論理操作には同じキーを再利用し、再試行ごとに新しいキーを作らないのが要点です。</p>"#;

fn code(lines: usize) -> String {
    let body: Vec<String> = (0..lines)
        .map(|i| format!("  const v{i} = await step({i});"))
        .collect();
    format!("<pre><code>{}</code></pre>", body.join("\n"))
}

#[test]
fn rejects_blocks_after_the_code() {
    let html = slide(&format!(
        r#"{HEAD}{}<div class="cols"><div><h3>サーバー側</h3><p>キーを保存する。</p></div><div><h3>境界条件</h3><p>有効期間を決める。</p></div></div><p class="takeaway">キーは再試行をまたいで保持する。</p>"#,
        code(9)
    ));
    let problems = pre_problems(&html);
    assert_eq!(
        problems,
        vec![PreProblem::After {
            first: "const v0 = await step(0);".into(),
            name: "div.cols".into()
        }]
    );
    let Err(ToolError::Invalid(m)) =
        reject_pre_problems(&[("slides の 6 枚目".into(), problems[0].clone())])
    else {
        panic!("差し戻すはず");
    };
    assert!(
        m.contains("slides の 6 枚目のコード「const v0 = await step(0);」の後ろに div.cols"),
        "{m}"
    );
    assert!(
        m.contains("結論の帯（p.takeaway）と注記（p.footnote）だけ"),
        "{m}"
    );
}

#[test]
fn keeps_code_with_only_a_band_and_footnote_after_it() {
    let html = slide(&format!(
        r#"{HEAD}{}<p class="takeaway">キーは再試行をまたいで保持する。</p><p class="footnote">request は説明用。</p>"#,
        code(8)
    ));
    assert!(pre_problems(&html).is_empty(), "{:?}", pre_problems(&html));
}

#[test]
fn rejects_code_taller_than_the_room_left() {
    // 見出し 1 行・導入文 2 行・帯 1 行で、収まるのは 10 行まで。描いて測ると、縮められたコードの切れ
    // （scrollHeight − clientHeight）は 10 行で 6px（下の内側の余白 16px の中）、11 行で 30px（11 行目が切れる）。
    // 帯の前の 32px と下の 28px の空きはコードより縮みにくい。
    let band = |n| {
        slide(&format!(
            r#"{HEAD}{}<p class="takeaway">再試行をまたいで保持する。</p>"#,
            code(n)
        ))
    };
    let problems = pre_problems(&band(11));
    let [PreProblem::Tall { lines, fit, .. }] = problems.as_slice() else {
        panic!("{problems:?}");
    };
    assert_eq!((*lines, *fit), (11, 10));
    assert!(pre_problems(&band(10)).is_empty());
    // 帯が無ければ 15 行まで（15 行で 2px・16 行で 26px）、注記があれば 14 行まで（14 行で 10px）。
    assert!(pre_problems(&slide(&format!("{HEAD}{}", code(15)))).is_empty());
    assert!(matches!(
        pre_problems(&slide(&format!("{HEAD}{}", code(16)))).as_slice(),
        [PreProblem::Tall { fit: 15, .. }]
    ));
    let note = |n| {
        slide(&format!(
            r#"{HEAD}{}<p class="footnote">説明用。</p>"#,
            code(n)
        ))
    };
    assert!(pre_problems(&note(14)).is_empty());
    assert!(matches!(
        pre_problems(&note(15)).as_slice(),
        [PreProblem::Tall { fit: 14, .. }]
    ));
    // 帯と注記の両方なら 9 行まで（9 行で 14px・10 行で 38px）。
    let both = |n| {
        slide(&format!(
            r#"{HEAD}{}<p class="takeaway">再試行をまたいで保持する。</p><p class="footnote">注</p>"#,
            code(n)
        ))
    };
    assert!(pre_problems(&both(9)).is_empty());
    assert!(matches!(
        pre_problems(&both(10)).as_slice(),
        [PreProblem::Tall { fit: 9, .. }]
    ));
    // 見出しを <br> で 2 行にすると、その分減る（15 行で 14px・16 行で 38px）。
    let two = |n| {
        slide(&format!(
            r#"<h2>前半<br>後半</h2><p class="lead">導入。</p>{}"#,
            code(n)
        ))
    };
    assert!(
        pre_problems(&two(15)).is_empty(),
        "{:?}",
        pre_problems(&two(15))
    );
    assert!(
        matches!(
            pre_problems(&two(16)).as_slice(),
            [PreProblem::Tall { fit: 15, .. }]
        ),
        "{:?}",
        pre_problems(&two(16))
    );
}

#[test]
fn rejects_lines_wider_than_the_slide() {
    let long = format!(
        "<pre><code>const x = {};\nok();</code></pre>",
        "a".repeat(120)
    );
    let problems = pre_problems(&slide(&format!("<h2>例</h2>{long}")));
    assert!(
        matches!(problems.as_slice(), [PreProblem::Wide { chars: 131, .. }]),
        "{problems:?}"
    );
    // 和文のコメントは全角の幅で数える。
    let ja = format!("<pre><code>x = 1  # {}</code></pre>", "説明".repeat(36));
    assert!(matches!(
        pre_problems(&slide(&format!("<h2>例</h2>{ja}"))).as_slice(),
        [PreProblem::Wide { .. }]
    ));
    let ok = format!("<pre><code>x = 1  # {}</code></pre>", "説明".repeat(20));
    assert!(pre_problems(&slide(&format!("<h2>例</h2>{ok}"))).is_empty());
}

#[test]
fn ignores_other_layouts_unknown_blocks_and_entities() {
    let split = format!(
        r#"<section class="layout-split"><div>{}</div></section>"#,
        code(30)
    );
    assert!(pre_problems(&split).is_empty());
    // 高さを見積もれない部品が前にあるときは、高さでは差し戻さない（後ろの部品は差し戻す）。
    let table = slide(&format!(
        "<h2>例</h2><table><tr><td>a</td></tr></table>{}",
        code(30)
    ));
    assert!(pre_problems(&table).is_empty());
    // 文字参照は 1 字に数え、前後の空の行は数えない。
    let entities = slide(&format!(
        "<h2>例</h2><pre><code>\nif (a &lt; b &amp;&amp; c) {{\n{}\n}}\n</code></pre>",
        "x".repeat(100)
    ));
    assert!(
        pre_problems(&entities).is_empty(),
        "{:?}",
        pre_problems(&entities)
    );
    assert_eq!(
        code_lines("\nif (a &lt; b) {\n}\n"),
        vec!["if (a x b) {", "}"]
    );
}

#[test]
fn new_problems_skip_ones_already_in_the_deck() {
    let bad = slide(&format!(r#"<h2>例</h2>{}<ul><li>説明</li></ul>"#, code(3)));
    let deck = serde_json::json!({ "slides": [{ "id": "s1", "html": bad }] }).to_string();
    let found = pre_problems_of([("ops の 1 番目".to_string(), bad.as_str())]);
    assert_eq!(found.len(), 1);
    let replace_s1: HashMap<String, String> =
        HashMap::from([("ops の 1 番目".to_string(), "s1".to_string())]);
    assert!(new_pre_problems(found.clone(), &replace_s1, &deck).is_empty());
    let empty = serde_json::json!({ "slides": [] }).to_string();
    assert_eq!(
        new_pre_problems(found.clone(), &replace_s1, &empty).len(),
        1
    );
    // 足す操作は、デッキに同じコードの問題があっても差し戻す（足すたびに通さない）。
    assert_eq!(
        new_pre_problems(found.clone(), &HashMap::new(), &deck).len(),
        1
    );
    // 別のスライドを置き換えるときも、そのスライドの元の問題とだけ比べる。
    let deck2 = serde_json::json!({ "slides": [
        { "id": "s1", "html": bad },
        { "id": "s2", "html": slide("<h2>例</h2><p>説明</p>") }
    ] })
    .to_string();
    let replace_s2: HashMap<String, String> =
        HashMap::from([("ops の 1 番目".to_string(), "s2".to_string())]);
    assert_eq!(
        new_pre_problems(found.clone(), &replace_s2, &deck2).len(),
        1
    );
    // 同じ id のスライドが 2 枚あれば、置き換える最初の 1 枚の元の問題とだけ比べる。
    let dup = serde_json::json!({ "slides": [
        { "id": "s1", "html": slide("<h2>例</h2><p>説明</p>") },
        { "id": "s1", "html": bad }
    ] })
    .to_string();
    assert_eq!(new_pre_problems(found.clone(), &replace_s1, &dup).len(), 1);
    // 同じ操作の 2 つの問題を、元の 1 つで両方は通さない。
    let twice = vec![found[0].clone(), found[0].clone()];
    assert_eq!(new_pre_problems(twice, &replace_s1, &deck).len(), 1);
    // 元から高すぎるコードは、はみ出しを減らす編集なら通し、増やす編集なら差し戻す。
    let tall = |n| slide(&format!("{HEAD}{}", code(n)));
    let deck = serde_json::json!({ "slides": [{ "id": "s1", "html": tall(20) }] }).to_string();
    let edit = |n| {
        let html = tall(n);
        new_pre_problems(
            pre_problems_of([("ops の 1 番目".to_string(), html.as_str())]),
            &replace_s1,
            &deck,
        )
    };
    assert!(edit(18).is_empty());
    assert!(edit(20).is_empty());
    assert_eq!(edit(22).len(), 1);
}

#[test]
fn counts_blank_lines_h3_spacing_and_folds_source_newlines() {
    // `<code>` の直後の改行は 1 行の高さを取る（`pre` の直後の改行 1 つと終わりの改行 1 つは取らない）。
    assert_eq!(code_lines("<code>\na\nb</code>").len(), 3);
    assert_eq!(code_lines("\na\nb\n").len(), 2);
    assert_eq!(code_lines("<code>a\nb\n\n</code>").len(), 3);
    let blank = slide(&format!(
        "<h2>例</h2><pre><code>{}visible();</code></pre>",
        "\n".repeat(30)
    ));
    assert!(
        matches!(
            pre_problems(&blank).as_slice(),
            [PreProblem::Tall { lines: 31, .. }]
        ),
        "{:?}",
        pre_problems(&blank)
    );
    // 見出しの直後の小見出しには上の間が付かない（17 行で切れ 5px・18 行で 29px）。段落の後なら付く
    // （14 行は収まり、15 行で 23px）。
    let h3 = |n| slide(&format!("<h2>例</h2><h3>小見出し</h3>{}", code(n)));
    assert!(
        pre_problems(&h3(17)).is_empty(),
        "{:?}",
        pre_problems(&h3(17))
    );
    assert!(matches!(
        pre_problems(&h3(18)).as_slice(),
        [PreProblem::Tall { fit: 17, .. }]
    ));
    let after_p = |n| {
        slide(&format!(
            "<h2>例</h2><p>説明。</p><h3>小見出し</h3>{}",
            code(n)
        ))
    };
    assert!(pre_problems(&after_p(14)).is_empty());
    assert!(matches!(
        pre_problems(&after_p(15)).as_slice(),
        [PreProblem::Tall { fit: 14, .. }]
    ));
    // 素の段落の下の間は 10px（見出し・導入文・段落の後の 15 行は切れ 12px で収まり、16 行で 36px 切れる）。
    let lead_p = |n| {
        slide(&format!(
            "<h2>例</h2><p class=\"lead\">導入。</p><p>説明。</p>{}",
            code(n)
        ))
    };
    assert!(
        pre_problems(&lead_p(15)).is_empty(),
        "{:?}",
        pre_problems(&lead_p(15))
    );
    assert!(matches!(
        pre_problems(&lead_p(16)).as_slice(),
        [PreProblem::Tall { fit: 15, .. }]
    ));
    // 導入文のソースの改行は空白に畳まれる（行を増やさない）。
    let folded = slide(&format!(
        "<h2>例</h2><p class=\"lead\">短い説明。\n続き。</p>{}",
        code(16)
    ));
    let spaced = slide(&format!(
        "<h2>例</h2><p class=\"lead\">短い説明。 続き。</p>{}",
        code(16)
    ));
    assert_eq!(pre_problems(&folded), pre_problems(&spaced));
}

#[test]
fn edits_compare_widths_not_character_counts() {
    let wide = |line: &str| {
        slide(&format!(
            "<h2>例</h2><pre><code>const x = 1;\n{line}</code></pre>"
        ))
    };
    let deck = serde_json::json!({ "slides": [{ "id": "s1", "html": wide(&"a".repeat(120)) }] })
        .to_string();
    let replace_s1: HashMap<String, String> =
        HashMap::from([("ops の 1 番目".to_string(), "s1".to_string())]);
    let edit = |line: String| {
        let html = wide(&line);
        new_pre_problems(
            pre_problems_of([("ops の 1 番目".to_string(), html.as_str())]),
            &replace_s1,
            &deck,
        )
    };
    assert!(edit("a".repeat(115)).is_empty());
    // 字の数は減っても、全角にして幅が増えたら差し戻す。
    assert_eq!(edit("あ".repeat(80)).len(), 1);
}

#[test]
fn tabs_advance_to_the_next_tab_stop() {
    // タブは次の 8 字ごとの位置まで進む（描いて測ると、`1234567\t` を 12 回と `x` の行は欧字 97 字分）。
    assert_eq!(mono_width("1234567\t"), 8 * 62);
    assert_eq!(mono_width("\t\t"), 16 * 62);
    assert_eq!(mono_width("あ\tx"), 9 * 62);
    let tabs = slide(&format!(
        "<h2>例</h2><pre><code>{}x</code></pre>",
        "1234567\t".repeat(12)
    ));
    assert!(pre_problems(&tabs).is_empty(), "{:?}", pre_problems(&tabs));
}

#[test]
fn splits_the_shrink_between_blocks_and_reads_labels_and_lone_leads() {
    // コードが 2 つあると、縮む高さは行の数に比べて分かれる。描いて測ると、見出し・小見出しの後の 8 行 2 つは
    // どちらも 14px の切れ（下の内側の余白の中）、9 行 2 つは 38px。2 行と 15 行では 15 行の方が 46px 切れる。
    let two = |a: usize, b: usize| {
        slide(&format!(
            "<h2>短い見出し</h2><h3>小見出し</h3>{}{}",
            code(a),
            code(b)
        ))
    };
    assert!(
        pre_problems(&two(8, 8)).is_empty(),
        "{:?}",
        pre_problems(&two(8, 8))
    );
    assert!(matches!(
        pre_problems(&two(9, 9)).as_slice(),
        [PreProblem::Tall {
            lines: 18,
            fit: 16,
            ..
        }]
    ));
    assert!(matches!(
        pre_problems(&two(2, 15)).as_slice(),
        [PreProblem::Tall { lines: 17, .. }]
    ));
    // 見出しの直後でない導入文は 20px（全角 55 字で 2 行）。描いて測ると 15 行で 1px、16 行で 25px 切れる。
    let lead = |n| {
        slide(&format!(
            r#"<h2>短い見出し</h2><p class="eyebrow">章</p><p class="lead">{}</p>{}"#,
            "あ".repeat(55),
            code(n)
        ))
    };
    assert!(
        pre_problems(&lead(15)).is_empty(),
        "{:?}",
        pre_problems(&lead(15))
    );
    assert!(matches!(
        pre_problems(&lead(16)).as_slice(),
        [PreProblem::Tall { fit: 15, .. }]
    ));
    // 見出しの直後でない章ラベルは高さを取る（15 行で 10px、16 行で 34px 切れる）。
    let label = |n| {
        slide(&format!(
            r#"<h2>短い見出し</h2><p class="lead">短い説明</p><p class="eyebrow">章</p>{}"#,
            code(n)
        ))
    };
    assert!(
        pre_problems(&label(15)).is_empty(),
        "{:?}",
        pre_problems(&label(15))
    );
    assert!(matches!(
        pre_problems(&label(16)).as_slice(),
        [PreProblem::Tall { fit: 15, .. }]
    ));
}

#[test]
fn folds_runs_of_spaces_and_counts_wide_letters_in_text() {
    // 改行と字下げで整えた導入文は、空白が 1 つに畳まれて 1 行（描いて測ると、コード 16 行で切れ 0、17 行で 17px）。
    let indented = |n| {
        slide(&format!(
            "<h2>短い見出し</h2><p class=\"lead\">{}\n        {}</p>{}",
            "あ".repeat(30),
            "あ".repeat(29),
            code(n)
        ))
    };
    assert!(
        pre_problems(&indented(16)).is_empty(),
        "{:?}",
        pre_problems(&indented(16))
    );
    assert!(matches!(
        pre_problems(&indented(17)).as_slice(),
        [PreProblem::Tall { fit: 16, .. }]
    ));
    // 幅の広い欧字（W）の多い導入文は 2 行になる（15 行で 2px、16 行で 26px 切れる）。
    let wide = |n| {
        slide(&format!(
            "<h2>短い見出し</h2><p class=\"lead\">{}</p>{}",
            "WWW ".repeat(24),
            code(n)
        ))
    };
    assert!(
        pre_problems(&wide(15)).is_empty(),
        "{:?}",
        pre_problems(&wide(15))
    );
    assert!(matches!(
        pre_problems(&wide(16)).as_slice(),
        [PreProblem::Tall { fit: 15, .. }]
    ));
}

#[test]
fn counts_blank_lines_made_by_line_breaks_at_the_ends_of_text() {
    // 描いて測ると、先頭の <br> 2 つの見出しは 3 行（コード 15 行で 6px、16 行で 30px 切れる）、終わりの <br> 2 つは
    // 2 行（17 行で 10px、18 行で 34px。空白の後の <br> も同じ）、終わりの <br> 1 つは行を足さない（19 行で 13px、20 行で 37px）。
    let heading = |h2: &str, n| slide(&format!("<h2>{h2}</h2>{}", code(n)));
    for (h2, fit) in [
        ("<br><br>例", 15),
        ("例<br><br>", 17),
        (" <br>例", 17),
        ("例<br>", 19),
        ("例<br> ", 19),
    ] {
        assert!(
            pre_problems(&heading(h2, fit)).is_empty(),
            "{h2}: {:?}",
            pre_problems(&heading(h2, fit))
        );
        assert!(
            matches!(
                pre_problems(&heading(h2, fit + 1)).as_slice(),
                [PreProblem::Tall { fit: f, .. }] if *f == fit
            ),
            "{h2}: {:?}",
            pre_problems(&heading(h2, fit + 1))
        );
    }
}

#[test]
fn counts_accented_letters_as_narrow_and_symbols_as_wide() {
    // 描いて測ると、é の 110 字は 914px（a は 825px）で収まり、140 字は 1163px で切れる。結合文字は幅を取らない。
    // ① は 1em で、69 字は 1035px、70 字は 1050px（本文の幅 1048px を越える）。
    let line = |text: String| slide(&format!("<h2>例</h2><pre><code>{text}</code></pre>"));
    assert!(pre_problems(&line("é".repeat(110))).is_empty());
    assert!(pre_problems(&line("e\u{301}".repeat(110))).is_empty());
    assert!(matches!(
        pre_problems(&line("é".repeat(140))).as_slice(),
        [PreProblem::Wide { .. }]
    ));
    assert!(pre_problems(&line("①".repeat(69))).is_empty());
    assert!(matches!(
        pre_problems(&line("①".repeat(70))).as_slice(),
        [PreProblem::Wide { .. }]
    ));
    assert_eq!(mono_width("λé"), 2 * 62);
    assert_eq!(mono_width("→あ"), 200);
}

#[test]
fn measures_height_even_with_a_wide_line() {
    // 幅の問題があっても高さは測る（元から幅の問題があるスライドに行を足す編集を、高さで差し戻す）。
    let wide = "a".repeat(120);
    let code_of = |n: usize| {
        let mut lines = vec!["const x = 1;".to_string(), wide.clone()];
        lines.extend((0..n).map(|i| format!("const v{i} = {i};")));
        slide(&format!(
            "<h2>例</h2><pre><code>{}</code></pre>",
            lines.join("\n")
        ))
    };
    let deck = serde_json::json!({ "slides": [{ "id": "s1", "html": code_of(1) }] }).to_string();
    let replace_s1: HashMap<String, String> =
        HashMap::from([("ops の 1 番目".to_string(), "s1".to_string())]);
    let edit = |n| {
        let html = code_of(n);
        new_pre_problems(
            pre_problems_of([("ops の 1 番目".to_string(), html.as_str())]),
            &replace_s1,
            &deck,
        )
    };
    assert!(edit(1).is_empty());
    let added = edit(100);
    assert!(
        matches!(added.as_slice(), [(_, PreProblem::Tall { lines: 102, .. })]),
        "{added:?}"
    );
}

#[test]
fn reads_br_as_a_line_break_and_quoted_gt_inside_tags() {
    // <br> で分けたコードの行は、1 行に続けて数えない。
    let lines: Vec<String> = (0..10).map(|i| format!("const v{i} = {i};")).collect();
    let br = slide(&format!(
        "<h2>例</h2><pre><code>{}</code></pre>",
        lines.join("<br>")
    ));
    assert!(pre_problems(&br).is_empty(), "{:?}", pre_problems(&br));
    assert_eq!(code_lines("a;<br>b;<BR/>c;").len(), 3);
    // 引用符の中の `>` でタグを切らない（class を落として帯を後ろの部品と読まない）。
    let quoted = slide(&format!(
        r#"<h2>例</h2>{}<p style="--k:'>'" class="takeaway">結論。</p>"#,
        code(5)
    ));
    assert!(
        pre_problems(&quoted).is_empty(),
        "{:?}",
        pre_problems(&quoted)
    );
    let section = format!(
        r#"<section style="--k:'>'" class="layout-content"><h2>例</h2>{}<ul><li>説明</li></ul></section>"#,
        code(3)
    );
    assert!(matches!(
        pre_problems(&section).as_slice(),
        [PreProblem::After { .. }]
    ));
}

#[test]
fn compares_the_shrink_of_the_longest_block_and_ignores_trailing_spaces() {
    // 9 行 2 つ（描いて測ると 38px 切れる）を 2 行と 15 行（46px）に付け替える編集は、越えた行の数（どちらも 2）が
    // 同じでも、最も長いコードの縮みが増えるので差し戻す。同じ行の割り振りのままなら通す。
    let two = |a: usize, b: usize| {
        slide(&format!(
            "<h2>短い見出し</h2><h3>小見出し</h3>{}{}",
            code(a),
            code(b)
        ))
    };
    let over = |html: &str| match pre_problems(html).as_slice() {
        [PreProblem::Tall { over, .. }] => *over,
        other => panic!("{other:?}"),
    };
    assert!(over(&two(2, 15)) > over(&two(9, 9)));
    let deck = serde_json::json!({ "slides": [{ "id": "s1", "html": two(9, 9) }] }).to_string();
    let replace_s1: HashMap<String, String> =
        HashMap::from([("ops の 1 番目".to_string(), "s1".to_string())]);
    let edit = |html: String| {
        new_pre_problems(
            pre_problems_of([("ops の 1 番目".to_string(), html.as_str())]),
            &replace_s1,
            &deck,
        )
    };
    assert!(edit(two(9, 9)).is_empty());
    let moved = edit(two(2, 15));
    assert!(
        matches!(moved.as_slice(), [(_, PreProblem::Tall { lines: 17, .. })]),
        "{moved:?}"
    );
    // 行末の空白は見えないので、幅の問題にしない（空白の後に字があれば幅で切れる）。
    let line = |text: String| slide(&format!("<h2>例</h2><pre><code>{text}</code></pre>"));
    let spaces = " ".repeat(120);
    assert!(
        pre_problems(&line(format!("ok();{spaces}"))).is_empty(),
        "{:?}",
        pre_problems(&line(format!("ok();{spaces}")))
    );
    assert!(pre_problems(&line(format!("ok();{spaces}\t\n"))).is_empty());
    assert!(matches!(
        pre_problems(&line(format!("ok();{spaces}x"))).as_slice(),
        [PreProblem::Wide { chars: 126, .. }]
    ));
}
