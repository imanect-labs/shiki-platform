//! `context.rs` の単体テスト（1000 行の上限のため別ファイル）。

use super::*;

#[test]
fn image_bytes_are_not_counted_as_base64_text() {
    let messages = [Message {
        role: Role::User,
        content: vec![Block::Image {
            media_type: "image/png".into(),
            source_id: "file".into(),
            data: llm_gateway::ImageData("x".repeat(4 * 1024 * 1024).into()),
        }],
    }];
    assert_eq!(estimate_tokens(&messages), 4096);
    assert_eq!(estimate_prompt_tokens(&messages), 4096);
}

use llm_gateway::Block;

fn tool_result(content: &str, is_error: bool) -> Message {
    Message {
        role: Role::Tool,
        content: vec![Block::tool_result("t1", content, is_error)],
    }
}

#[test]
fn no_prune_under_limit() {
    let mut msgs = vec![tool_result(&"x".repeat(2000), false)];
    // soft_limit を高くすれば剪定しない。
    assert!(!prune_history(&mut msgs, 100_000, 0));
}

#[test]
fn prunes_old_large_tool_results_only() {
    let big = "y".repeat(4000);
    let mut msgs = vec![
        tool_result(&big, false), // 古い→畳む
        tool_result(&big, false), // 直近1件→残す
    ];
    let pruned = prune_history(&mut msgs, 1, 1);
    assert!(pruned);
    // 先頭は畳まれ、末尾は無傷。
    if let Block::ToolResult { content, .. } = &msgs[0].content[0] {
        assert!(is_folded(content));
        assert!(content.len() < big.len());
        // 畳んだ中身を「根拠が無い」と読み違えないよう、呼び直しを案内する（#1326）。
        assert!(content.contains("同じ引数で呼び直して"), "{content}");
        // 変更を伴うツールは呼び直させない（保存や追記が重なる）。
        assert!(
            content.contains("変更を伴うツールは呼び直さず"),
            "{content}"
        );
    } else {
        panic!("expected tool_result");
    }
    if let Block::ToolResult { content, .. } = &msgs[1].content[0] {
        assert_eq!(content.len(), big.len());
    }
}

#[test]
fn folded_tool_results_lists_only_folded_ids() {
    let big = "y".repeat(4000);
    let mut msgs = vec![
        Message {
            role: Role::Tool,
            content: vec![Block::tool_result("old", &big, false)],
        },
        Message {
            role: Role::Tool,
            content: vec![Block::tool_result("recent", &big, false)],
        },
    ];
    assert!(folded_tool_results(&msgs).is_empty());
    assert!(prune_history(&mut msgs, 1, 1));
    let folded = folded_tool_results(&msgs);
    assert_eq!(folded.len(), 1);
    assert_eq!(folded[0].tool_use_id, "old");
    assert_eq!(folded[0].intact_documents, 0);
}

#[test]
fn folded_tool_results_counts_documents_kept_whole_in_the_head() {
    // 先頭に丸ごと入る短い文書 1 件 → 切れ目にかかる長い文書 → 後ろの文書。
    let doc = |body: &str| {
        format!("[1] 関連度: 高\n<document>\n{body}\n</document>\n（file_id: f, 版 1）\n")
    };
    let content = format!("{}{}{}", doc("短い"), doc(&"長".repeat(2000)), doc("後ろ"));
    let mut msgs = vec![
        Message {
            role: Role::Tool,
            content: vec![Block::tool_result("s1", &content, false)],
        },
        Message::text(Role::User, "次"),
    ];
    assert!(prune_history(&mut msgs, 1, 1));
    let folded = folded_tool_results(&msgs);
    assert_eq!(folded.len(), 1);
    assert_eq!(folded[0].intact_documents, 1, "{folded:?}");
}

#[test]
fn document_cut_inside_its_id_line_is_not_intact() {
    let doc = "[1] 関連度: 高\n<document>\n本文\n</document>\n（file_id: f, 版 1）\n";
    assert_eq!(intact_documents(doc), 1);
    // ID 行の途中で切れた（行末の `）` と改行が無い）。
    let cut = &doc[..doc.find("版").unwrap_or(doc.len())];
    assert_eq!(intact_documents(cut), 0);
    // 閉じタグだけ補われた（ID 行が無い）。
    assert_eq!(intact_documents("<document>\n本文\n</document>"), 0);
}

#[test]
fn does_not_touch_text_or_tool_use() {
    let mut msgs = vec![
        Message::text(Role::Assistant, "z".repeat(5000)),
        Message {
            role: Role::Assistant,
            content: vec![Block::ToolUse {
                id: "i".into(),
                name: "shell".into(),
                input: serde_json::json!({"cmd": "a".repeat(5000)}),
            }],
        },
    ];
    let before = msgs.clone();
    prune_history(&mut msgs, 1, 0);
    assert_eq!(msgs, before); // text/tool_use は縮めない
}

#[test]
fn fold_is_idempotent() {
    let big = "e".repeat(4000);
    let mut msgs = vec![tool_result(&big, true)];
    assert!(prune_history(&mut msgs, 1, 0));
    let once = msgs.clone();
    // 2 回目は既に畳み込み済みなので変化しない。
    assert!(!prune_history(&mut msgs, 1, 0));
    assert_eq!(msgs, once);
}

#[test]
fn short_results_are_kept() {
    let mut msgs = vec![tool_result("short output", false)];
    assert!(!prune_history(&mut msgs, 1, 0));
}

#[test]
fn fold_respects_utf8_boundary() {
    let big = "あ".repeat(2000); // 3 bytes/char・KEEP_HEAD_BYTES 境界が文字途中
    let mut msgs = vec![tool_result(&big, false)];
    assert!(prune_history(&mut msgs, 1, 0));
    // パニックせず、頭は「あ」で始まる。
    if let Block::ToolResult { content, .. } = &msgs[0].content[0] {
        assert!(content.starts_with('あ'));
    }
}

/// 切れ目が封筒の内側なら、省略の注記の前で封筒を閉じる（注記を文書のデータに見せない・#1065）。
#[test]
fn fold_closes_an_envelope_cut_in_the_middle() {
    let big = format!(
        "前置き\n<document>\n出典: a.pdf\n\n{}\n</document>\n",
        "本文".repeat(600)
    );
    let mut msgs = vec![tool_result(&big, false)];
    assert!(prune_history(&mut msgs, 1, 0));
    if let Block::ToolResult { content, .. } = &msgs[0].content[0] {
        let close = content.find("</document>").unwrap();
        let mark = content.find(FOLD_MARK).unwrap();
        assert!(close < mark, "{content}");
        assert!(content.contains("出典: a.pdf"), "{content}");
    }
}

#[test]
fn prune_drops_old_reasoning_items_but_keeps_recent_ones() {
    let reasoning = || Block::Reasoning {
        provider: "openai_responses".into(),
        item: serde_json::json!({ "encrypted_content": "x".repeat(8_000) }),
    };
    let assistant = |blocks: Vec<Block>| Message {
        role: Role::Assistant,
        content: blocks,
    };
    let call = || Block::ToolUse {
        id: "c".into(),
        name: "t".into(),
        input: serde_json::json!({}),
    };
    let has_reasoning = |m: &Message| {
        m.content
            .iter()
            .any(|b| matches!(b, Block::Reasoning { .. }))
    };
    let fresh = || {
        vec![
            assistant(vec![reasoning(), call()]),
            assistant(vec![reasoning(), call()]),
        ]
    };

    let mut msgs = fresh();
    assert!(prune_history(&mut msgs, 100, 1));
    assert!(!has_reasoning(&msgs[0]));
    assert!(msgs[0]
        .content
        .iter()
        .any(|b| matches!(b, Block::ToolUse { .. })));
    // 直近（keep_recent）の推論は残す（続きのツールのターンで送り返す）。
    assert!(has_reasoning(&msgs[1]));

    // エージェントの剪定（ContextLimits）でも同じ（窓を知る・非常閾値を超える場合も直近は残す）。
    for window in [None, Some(3_000)] {
        let mut msgs = fresh();
        let l = ContextLimits::resolve(100, 1, window, None);
        assert!(l.apply(&mut msgs, &ContextGauge::default()));
        assert!(!has_reasoning(&msgs[0]), "window={window:?}");
        assert!(has_reasoning(&msgs[1]), "window={window:?}");
    }
}

fn limits(soft: usize, window: Option<u32>, max_out: Option<u32>) -> ContextLimits {
    ContextLimits::resolve(soft, 6, window, max_out)
}

#[test]
fn window_derives_soft_and_hard_from_usable_window() {
    // 32k 窓・出力 4k → 有効 28k、soft 16.8k、hard 23.8k。
    assert_eq!(
        limits(24_000, Some(32_000), Some(4_000)).window,
        Some(WindowLimits {
            soft: 16_800,
            hard: 23_800,
            effective: 28_000,
            step_results: 8_400,
        })
    );
    // 窓が出力上限以下（設定ミス）は「知らない」扱い。
    assert_eq!(limits(24_000, Some(4_000), Some(4_000)).window, None);
    assert_eq!(limits(24_000, None, Some(4_000)).window, None);
}

#[test]
fn large_window_never_delays_configured_pruning() {
    // 200k 窓でも、履歴が設定値（24k）を超えれば従来どおり畳む。
    let l = limits(24_000, Some(200_000), Some(4_000));
    let mut msgs: Vec<Message> = (0..8)
        .map(|_| tool_result(&"q".repeat(16_000), false))
        .collect();
    assert!(l.apply(&mut msgs, &ContextGauge::default()));
}

#[test]
fn disabled_ignores_window() {
    // 0 は明示的な無効化。窓があっても剪定しない。
    let off = limits(0, Some(32_000), None);
    assert_eq!(off.window, None);
    let mut msgs = vec![
        tool_result(&"x".repeat(400_000), false),
        tool_result("y", false),
    ];
    assert!(!off.apply(&mut msgs, &ContextGauge::default()));
}

#[test]
fn hard_limit_folds_recent_results_except_the_latest() {
    let big = "z".repeat(40_000); // ≒ 10k トークン
    let mut msgs: Vec<Message> = (0..4).map(|_| tool_result(&big, false)).collect();
    // 窓 30k（出力なし）→ soft 18k・hard 25.5k。keep_recent=6 では何も畳めず 40k のまま。
    let l = ContextLimits::resolve(24_000, 6, Some(30_000), None);
    assert!(l.apply(&mut msgs, &ContextGauge::default()));
    // 非常閾値で直前の 1 件以外を畳む。
    let folded: Vec<bool> = msgs
        .iter()
        .map(|m| matches!(&m.content[0], Block::ToolResult { content, .. } if is_folded(content)))
        .collect();
    assert_eq!(folded, vec![true, true, true, false]);
}

#[test]
fn hard_limit_keeps_the_last_tool_result_before_a_user_follow_up() {
    // 末尾がユーザー発話（「まとめて」）でも、その根拠である直前のツール結果は畳まない。
    let big = "z".repeat(40_000);
    let mut msgs: Vec<Message> = (0..3).map(|_| tool_result(&big, false)).collect();
    msgs.push(Message::text(Role::User, "まとめて"));
    let l = ContextLimits::resolve(24_000, 6, Some(30_000), None);
    assert!(l.apply(&mut msgs, &ContextGauge::default()));
    let folded: Vec<bool> = msgs
        .iter()
        .map(|m| matches!(&m.content[0], Block::ToolResult { content, .. } if is_folded(content)))
        .collect();
    assert_eq!(folded, vec![true, true, false, false]);
}

#[test]
fn hard_limit_folds_parallel_results_in_the_same_message() {
    // 並列 3 件の大きな結果が 1 つの Tool メッセージに入って溢れかけたら、最後の 1 件以外を畳む。
    let big = "p".repeat(40_000);
    let blocks = (0..3)
        .map(|i| Block::tool_result(format!("t{i}"), big.clone(), false))
        .collect();
    let mut msgs = vec![Message {
        role: Role::Tool,
        content: blocks,
    }];
    let l = ContextLimits::resolve(24_000, 6, Some(30_000), None);
    assert!(l.apply(&mut msgs, &ContextGauge::default()));
    let folded: Vec<bool> = msgs[0]
        .content
        .iter()
        .map(|b| matches!(b, Block::ToolResult { content, .. } if is_folded(content)))
        .collect();
    assert_eq!(folded, vec![true, true, false]);
}

#[test]
fn hard_limit_keeps_the_whole_latest_turn_when_it_fits_the_step_budget() {
    // 直近のターンの結果はまだ読まれていない。1 ステップの上限（有効窓 30k の 0.3 = 9k）に
    // 収まるなら、並列の結果を全部守る（畳むと読み直し→また畳む、の空回りになる）。
    let old = "o".repeat(60_000); // ≒ 15k
    let fresh = "f".repeat(12_000); // ≒ 3k × 2
    let mut msgs = vec![
        tool_result(&old, false),
        Message {
            role: Role::Tool,
            content: vec![
                Block::tool_result("a", fresh.clone(), false),
                Block::tool_result("b", fresh.clone(), false),
            ],
        },
    ];
    let l = ContextLimits::resolve(24_000, 0, Some(30_000), None);
    assert!(l.apply(&mut msgs, &ContextGauge::default()));
    assert!(matches!(&msgs[0].content[0], Block::ToolResult { content, .. } if is_folded(content)));
    assert!(msgs[1]
        .content
        .iter()
        .all(|b| matches!(b, Block::ToolResult { content, .. } if !is_folded(content))));
}

#[test]
fn without_soft_fold_only_the_hard_limit_folds() {
    // 窓 30k（soft 18k・hard 25.5k）。20k ぶん: soft は超えるが hard は超えない → 畳まない。
    let mid = "m".repeat(20_000); // ≒ 5k × 4
    let mut msgs: Vec<Message> = (0..4).map(|_| tool_result(&mid, false)).collect();
    let l = ContextLimits::resolve(24_000, 1, Some(30_000), None);
    assert!(!l.apply_with(&mut msgs, &ContextGauge::default(), false));
    // 同じ履歴でも soft を使う版は畳む。
    assert!(l.apply_with(&mut msgs, &ContextGauge::default(), true));
    // hard を超えたら soft を使わない版でも畳む。
    let big = "b".repeat(40_000);
    let mut msgs: Vec<Message> = (0..4).map(|_| tool_result(&big, false)).collect();
    assert!(l.apply_with(&mut msgs, &ContextGauge::default(), false));
}

#[test]
fn emergency_fold_keeps_only_the_last_result() {
    let big = "e".repeat(8_000);
    let mut msgs: Vec<Message> = (0..3).map(|_| tool_result(&big, false)).collect();
    assert!(emergency_fold(&mut msgs));
    let folded: Vec<bool> = msgs
        .iter()
        .map(|m| matches!(&m.content[0], Block::ToolResult { content, .. } if is_folded(content)))
        .collect();
    assert_eq!(folded, vec![true, true, false]);
}

#[test]
fn last_result_survives_even_with_keep_recent_zero() {
    let big = "k".repeat(40_000);
    let mut msgs: Vec<Message> = (0..3).map(|_| tool_result(&big, false)).collect();
    let l = ContextLimits::resolve(24_000, 0, Some(30_000), None);
    assert!(l.apply(&mut msgs, &ContextGauge::default()));
    let folded: Vec<bool> = msgs
        .iter()
        .map(|m| matches!(&m.content[0], Block::ToolResult { content, .. } if is_folded(content)))
        .collect();
    assert_eq!(folded, vec![true, true, false]);
}

#[test]
fn without_window_the_last_result_is_not_protected() {
    // 窓を知らないモデルは従来どおり（keep_recent = 0 なら最後の結果も畳む）。
    let big = "k".repeat(40_000);
    let mut msgs: Vec<Message> = (0..2).map(|_| tool_result(&big, false)).collect();
    let l = ContextLimits::resolve(1_000, 0, None, None);
    assert!(l.apply(&mut msgs, &ContextGauge::default()));
    assert!(msgs
        .iter()
        .all(|m| matches!(&m.content[0], Block::ToolResult { content, .. } if is_folded(content))));
}

#[test]
fn ratio_tracks_a_heavier_tokenizer_but_never_shrinks_below_one() {
    let msgs = vec![tool_result(&"報".repeat(1_000), false)];
    let est = estimate_prompt_tokens(&msgs);
    // 実測が見積り（履歴＋固定分 500）の 2 倍。
    let mut g = ContextGauge::with_overhead(0);
    g.calibrate(est, 2 * (est as u64 + 500));
    assert!((g.ratio(&msgs, 500) - 2.0).abs() < 0.01);
    // 見積りより軽いトークナイザは 1 に丸める。
    let mut light = ContextGauge::with_overhead(0);
    light.calibrate(est, 100);
    assert!((light.ratio(&msgs, 0) - 1.0).abs() < f64::EPSILON);
}

#[test]
fn newly_loaded_tools_raise_the_estimate_until_calibrated() {
    let msgs = vec![tool_result("x", false)];
    let mut g = ContextGauge::with_overhead(1_000).with_tool_tokens(300);
    let base = g.tokens(&msgs);
    g.observe_tools(300); // 変化なし
    assert_eq!(g.tokens(&msgs), base);
    g.observe_tools(800); // 遅延ツールを読み込んだ
    assert_eq!(g.tokens(&msgs), base + 500);
    // 実測で置き換わる（読み込んだ定義込みの実測）。
    g.calibrate(estimate_prompt_tokens(&msgs), 2_000);
    assert_eq!(g.overhead_tokens(), 2_000 - estimate_prompt_tokens(&msgs));
}

#[test]
fn tools_loaded_in_the_last_step_survive_into_the_checkpoint() {
    // 送信時 300 → 実測で補正 → このステップの結果で 800 に増えた。保存する差には増分が入り、
    // 再開時に履歴から求めた基準（800）と食い違わない。
    let msgs = vec![tool_result("x", false)];
    let mut g = ContextGauge::with_overhead(0).with_tool_tokens(300);
    g.calibrate(
        estimate_prompt_tokens(&msgs),
        1_300 + estimate_prompt_tokens(&msgs) as u64,
    );
    g.observe_tools(800);
    let saved = g.overhead_tokens();
    assert_eq!(saved, 1_800);
    let mut resumed = ContextGauge::with_overhead(saved).with_tool_tokens(800);
    resumed.observe_tools(800);
    assert_eq!(resumed.overhead_tokens(), 1_800);
}

#[test]
fn static_estimate_counts_system_and_tool_definitions() {
    // name "web_fetch" 9 bytes → 2 / description 4 字 → 4 / schema "{}" → 0
    let tools = vec![ToolDef::new("web_fetch", "取得する", serde_json::json!({}))];
    assert_eq!(estimate_static_tokens(Some(&"s".repeat(400)), &tools), 106);
    assert_eq!(estimate_static_tokens(None, &[]), 0);
}

#[test]
fn prompt_estimate_counts_non_ascii_per_char() {
    // ASCII は bytes/4、日本語は 1 字 1 トークン（bytes/4 だと 0.75 で過小）。
    let ascii = vec![tool_result(&"a".repeat(4_000), false)];
    assert_eq!(estimate_prompt_tokens(&ascii), 1_000);
    let ja = vec![tool_result(&"あ".repeat(1_000), false)];
    assert_eq!(estimate_tokens(&ja), 750);
    assert_eq!(estimate_prompt_tokens(&ja), 1_000);
}

#[test]
fn gauge_overhead_roundtrips_for_resume() {
    let mut g = ContextGauge::default();
    g.calibrate(1_000, 7_000);
    let restored = ContextGauge::with_overhead(g.overhead_tokens());
    let msgs = vec![tool_result(&"x".repeat(4_000), false)];
    assert_eq!(restored.tokens(&msgs), g.tokens(&msgs));
}

#[test]
fn gauge_adds_reported_overhead() {
    let msgs = vec![tool_result(&"x".repeat(4_000), false)]; // 概算 1000
    let mut g = ContextGauge::default();
    assert_eq!(g.tokens(&msgs), 1_000);
    // 実測 6000 ＝ system/ツール定義ぶん 5000 が上乗せされている。
    g.calibrate(1_000, 6_000);
    assert_eq!(g.tokens(&msgs), 6_000);
    // 報告なし（0）は補正を変えない。
    g.calibrate(1_000, 0);
    assert_eq!(g.tokens(&msgs), 6_000);
    // 概算の方が大きいときは差 0（過大評価側には寄せない）。
    g.calibrate(9_000, 6_000);
    assert_eq!(g.tokens(&msgs), 1_000);
}

#[test]
fn overhead_counts_only_against_window_limits() {
    // 履歴の概算 2k。ツール定義ぶん 10k を足すと prompt は 12k。
    let msgs = vec![
        tool_result(&"x".repeat(8_000), false),
        tool_result("y", false),
    ];
    let mut g = ContextGauge::default();
    g.calibrate(0, 10_000);
    // 窓を知らなければ設定値（5k）は履歴の概算とだけ比べる → 畳まない（従来挙動）。
    let no_window = ContextLimits::resolve(5_000, 1, None, None);
    assert!(!no_window.apply(&mut msgs.clone(), &g));
    // 窓 16k → soft 9.6k。prompt 全体 12k が超えるので畳む。
    let windowed = ContextLimits::resolve(5_000, 1, Some(16_000), None);
    assert!(windowed.apply(&mut msgs.clone(), &g));
}
