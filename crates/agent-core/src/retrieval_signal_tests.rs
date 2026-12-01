use super::*;

/// 検索 1 回の記録（チャンク ID は `"{tag}{i}"`）。
fn rec(tag: &str, hits: u32, top: Option<Relevance>) -> SearchRecord {
    SearchRecord {
        hits,
        top_relevance: top,
        chunk_ids: (0..hits).map(|i| format!("{tag}{i}")).collect(),
        reason: None,
        outcome: None,
    }
}

fn reasons(v: &Option<RetrievalVerdict>) -> Vec<MissReason> {
    v.as_ref().unwrap().reasons.clone()
}

#[test]
fn no_search_is_not_judged() {
    assert_eq!(judge::<&str>(&[], &[]), None);
    assert_eq!(judge(&[], &["x"]), None);
}

#[test]
fn single_medium_hit_that_is_cited_is_not_a_miss() {
    let v = judge(&[rec("a", 3, Some(Relevance::Medium))], &["a1"]).unwrap();
    assert_eq!(
        v,
        RetrievalVerdict {
            search_count: 1,
            hits_per_search: vec![3],
            cited: 1,
            cited_searches: vec![1],
            suspected_miss: false,
            reasons: vec![],
        }
    );
    let v = judge(&[rec("a", 1, Some(Relevance::High))], &["a0"]).unwrap();
    assert!(!v.suspected_miss);
}

#[test]
fn zero_hits_on_every_search() {
    let v = judge::<&str>(&[rec("a", 0, None), rec("b", 0, None)], &[]);
    // 2 回目も外れたので re_searched も立つ。
    assert_eq!(
        reasons(&v),
        vec![MissReason::ZeroHits, MissReason::ReSearched]
    );
    let v = judge::<&str>(&[rec("a", 0, None)], &[]);
    assert_eq!(reasons(&v), vec![MissReason::ZeroHits]);
    assert!(v.unwrap().suspected_miss);
}

#[test]
fn hits_without_any_document_citation_are_unused() {
    // ウェブの引用は cited_chunk_ids が除くので、社内文書の引用が 0 件として渡る。
    let v = judge::<&str>(&[rec("a", 2, Some(Relevance::High))], &[]);
    assert_eq!(reasons(&v), vec![MissReason::UnusedHits]);
    assert_eq!(v.unwrap().cited, 0);
    let citations = vec![cite(1, "web-1", true)];
    assert!(cited_chunk_ids("外部 [1]", &citations).is_empty());
}

#[test]
fn document_citation_outside_the_records_is_not_unused_hits() {
    // 記録器を付けていない経路（サブエージェントなど）で得た社内文書の引用も引用として数える。
    let v = judge(&[rec("a", 2, Some(Relevance::High))], &["other-doc"]).unwrap();
    assert_eq!(v.reasons, Vec::<MissReason>::new());
    assert_eq!(v.cited, 1);
    // 何回目の検索が引用されたかは、記録にあるチャンクだけで決まる。
    assert!(v.cited_searches.is_empty());
}

#[test]
fn re_searched_when_first_search_was_not_cited() {
    let v = judge(
        &[
            rec("a", 2, Some(Relevance::Medium)),
            rec("b", 2, Some(Relevance::High)),
        ],
        &["b0", "b1"],
    )
    .unwrap();
    assert_eq!(v.reasons, vec![MissReason::ReSearched]);
    assert_eq!(v.cited_searches, vec![2]);
    assert_eq!(v.cited, 2);
    assert_eq!(v.hits_per_search, vec![2, 2]);
    // 1 回目が引用されていれば、検索し直しても疑いにしない。
    let v = judge(
        &[
            rec("a", 2, Some(Relevance::Medium)),
            rec("b", 2, Some(Relevance::High)),
        ],
        &["a0", "b0"],
    )
    .unwrap();
    assert!(!v.suspected_miss);
    assert_eq!(v.cited_searches, vec![1, 2]);
}

#[test]
fn low_relevance_when_every_hit_search_tops_out_low() {
    // 0 件の回は「ヒットのあった回」に入れない。
    let v = judge(
        &[rec("a", 0, None), rec("b", 1, Some(Relevance::Low))],
        &["b0"],
    )
    .unwrap();
    assert_eq!(
        v.reasons,
        vec![MissReason::ReSearched, MissReason::LowRelevance]
    );
    let v = judge(&[rec("a", 1, Some(Relevance::Low))], &["a0"]);
    assert_eq!(reasons(&v), vec![MissReason::LowRelevance]);
    // 1 回でも「中」以上があれば立たない。
    let v = judge(
        &[
            rec("a", 1, Some(Relevance::Low)),
            rec("b", 1, Some(Relevance::Medium)),
        ],
        &["a0"],
    );
    assert_eq!(reasons(&v), Vec::<MissReason>::new());
}

#[test]
fn same_chunk_from_two_searches_counts_once() {
    let mut second = rec("a", 1, Some(Relevance::High));
    second.chunk_ids = vec!["a0".into()];
    let v = judge(&[rec("a", 1, Some(Relevance::High)), second], &["a0"]).unwrap();
    assert_eq!(v.cited, 1);
    assert_eq!(v.cited_searches, vec![1, 2]);
}

#[test]
fn records_and_verdicts_carry_no_query_or_text_fields() {
    let r = serde_json::to_value(rec("a", 1, Some(Relevance::Low))).unwrap();
    let keys: Vec<&str> = r.as_object().unwrap().keys().map(String::as_str).collect();
    assert_eq!(keys.len(), 4);
    for k in ["hits", "top_relevance", "chunk_ids", "reason"] {
        assert!(keys.contains(&k), "{k}");
    }
    assert_eq!(r["top_relevance"], "low");
    let v = serde_json::to_value(judge::<&str>(&[rec("a", 0, None)], &[]).unwrap()).unwrap();
    let text = serde_json::to_string(&v).unwrap();
    for banned in ["query", "snippet", "content", "text"] {
        assert!(!text.contains(banned), "{banned} in {text}");
        assert!(
            !serde_json::to_string(&r).unwrap().contains(banned),
            "{banned}"
        );
    }
    assert_eq!(v["reasons"][0], "zero_hits");
}

#[test]
fn miss_reason_names_match_serde() {
    for r in [
        MissReason::ZeroHits,
        MissReason::UnusedHits,
        MissReason::ReSearched,
        MissReason::LowRelevance,
    ] {
        assert_eq!(serde_json::to_value(r).unwrap(), r.as_str());
    }
}

fn cite(cite_id: u32, chunk: &str, web: bool) -> Citation {
    Citation {
        cite_id,
        node_id: "n".into(),
        chunk_id: chunk.into(),
        snippet: "本文".into(),
        page: None,
        heading_path: vec![],
        score: 1.0,
        version: None,
        anchor: None,
        quote: None,
        boxes: vec![],
        web: web.then(|| crate::tool::WebSource {
            url: "https://example.com".into(),
            title: "t".into(),
        }),
    }
}

#[test]
fn cited_chunk_ids_follow_answer_markers() {
    let citations = vec![
        cite(1, "c1", false),
        cite(2, "c2", false),
        cite(3, "w3", true),
        cite(4, "c4", false),
    ];
    let answer = "育休は 1 年 [2]。申請は人事へ [1][2]。外部 [3]、無い番号 [9]、配列 a[0]、[x]、[4";
    assert_eq!(cited_chunk_ids(answer, &citations), vec!["c2", "c1"]);
    assert!(cited_chunk_ids("引用なし", &citations).is_empty());
}

#[test]
fn parallel_searches_keep_start_order_even_if_they_finish_out_of_order() {
    let recorder = RetrievalRecorder::shared();
    let first = recorder.begin();
    let second = recorder.begin();
    let failed = recorder.begin();
    // 2 回目が先に終わる。3 回目は失敗して埋まらない。
    second.finish(rec("b", 1, Some(Relevance::High)));
    first.finish(rec("a", 2, Some(Relevance::Medium)));
    drop(failed);
    recorder.push(rec("c", 0, None));
    let searches = recorder.searches();
    assert_eq!(
        searches,
        vec![
            rec("a", 2, Some(Relevance::Medium)),
            rec("b", 1, Some(Relevance::High)),
            rec("c", 0, None),
        ]
    );
    // 1 回目（開始順）の結果を引用しているので re_searched にはならない。
    let v = judge(&searches, &["a0"]).unwrap();
    assert_eq!(v.cited_searches, vec![1]);
    assert!(!v.reasons.contains(&MissReason::ReSearched));
}

#[test]
fn markers_inside_code_are_not_citations() {
    let citations = vec![cite(1, "c1", false), cite(2, "c2", false)];
    let answer = "例:\n```rust\nlet x = v[1];\n```\n`a[2]` を使う。根拠 [2]。\n~~~\n[1]\n~~~\n";
    assert_eq!(cited_chunk_ids(answer, &citations), vec!["c2"]);
    // コードの中にしか番号が無ければ、ヒットは未使用と判定される。
    let only_code = "```\nfoo[1]\n```\n`bar[2]`";
    let ids = cited_chunk_ids(only_code, &citations);
    assert!(ids.is_empty());
    let v = judge(
        &[SearchRecord {
            hits: 2,
            top_relevance: Some(Relevance::High),
            chunk_ids: vec!["c1".into(), "c2".into()],
            reason: None,
            outcome: None,
        }],
        &ids,
    );
    assert_eq!(reasons(&v), vec![MissReason::UnusedHits]);
}

#[test]
fn markdown_link_labels_and_help_markers_are_not_citations() {
    let citations = vec![cite(1, "c1", false), cite(2, "c2", false)];
    for answer in [
        "詳しくは[1](https://example.com)を参照。",
        "画像 ![1](x.png)",
        "参照リンク [本文][1] と [1][ref]",
        "[1]: https://example.com",
        "リンクの一部 [1][2](u)",
        "ヘルプ [H1] だけ",
    ] {
        assert!(cited_chunk_ids(answer, &citations).is_empty(), "{answer}");
    }
    // ヘルプと混ざった並び・句読点を挟んだ並びは数える。
    assert_eq!(
        cited_chunk_ids("規程による[H1][2]。また[1]、", &citations),
        vec!["c2", "c1"]
    );
}

#[test]
fn code_fences_and_inline_code_follow_the_display_rules() {
    let citations = vec![cite(1, "c1", false), cite(2, "c2", false)];
    // 閉じていないフェンスは末尾までコード。
    assert!(cited_chunk_ids("```\nv[1]\n", &citations).is_empty());
    // 長いフェンスは同じ長さ以上で閉じる（短い ``` では閉じない）。
    assert_eq!(
        cited_chunk_ids("````\n```\n[1]\n````\n根拠 [2]", &citations),
        vec!["c2"]
    );
    // 字下げしたフェンスも同じ。
    assert!(cited_chunk_ids("  ~~~\n  [1]\n  ~~~", &citations).is_empty());
    // 閉じていないバッククォートは本文のまま、``a`b`` のような二重も扱う。
    assert_eq!(cited_chunk_ids("`開いたまま [1]", &citations), vec!["c1"]);
    assert_eq!(
        cited_chunk_ids("``x[1]`` と `` ` `` の後 [2]", &citations),
        vec!["c2"]
    );
}

#[test]
fn crlf_fences_close_and_later_citations_count() {
    let citations = vec![cite(1, "c1", false), cite(2, "c2", false)];
    let answer = "```rust\r\nlet x = v[1];\r\n```\r\n根拠 [2]。\r\n";
    assert_eq!(cited_chunk_ids(answer, &citations), vec!["c2"]);
    assert_eq!(
        cited_chunk_ids("~~~\r\n[1]\r\n~~~  \r\n[1]", &citations),
        vec!["c1"]
    );
}

#[test]
fn code_spans_may_contain_backtick_runs_of_other_lengths() {
    let citations = vec![cite(1, "c1", false), cite(2, "c2", false)];
    // ``a`b[1]`` は 1 つのコード（中の単独の ` で閉じない）。
    assert_eq!(
        cited_chunk_ids("``a`b[1]`` の後 [2]", &citations),
        vec!["c2"]
    );
    // `a``b[1]` も 1 つのコード（中の `` で閉じない）。
    assert_eq!(
        cited_chunk_ids("`a``b[1]` の後 [2]", &citations),
        vec!["c2"]
    );
    // 同じ長さの閉じが無い並びは本文のまま。
    assert_eq!(cited_chunk_ids("``a`b [1]", &citations), vec!["c1"]);
}
