//! 保存済みのノートとスライドが、yrs を上げた後もそのまま開けること。
//!
//! `fixtures/` の `*.bin` は yrs 0.27.2 で書いた snapshot と update、`note.md`・`slide.json` は
//! 同じ版で書き出した内容。形式が変わったかを見るためのものなので、作り直さない。

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use collab::{DocKind, LiveDoc, PersistedDoc};
use uuid::Uuid;

const NOTE_SNAPSHOT: &[u8] = include_bytes!("fixtures/note_snapshot.bin");
/// 見出しの段を BigInt で書き直した update（#886 より前の書き込みの形）。
const NOTE_LEGACY_LEVEL: &[u8] = include_bytes!("fixtures/note_update_1.bin");
/// 先頭のブロックを消した update。
const NOTE_DELETION: &[u8] = include_bytes!("fixtures/note_update_2.bin");
const SLIDE_SNAPSHOT: &[u8] = include_bytes!("fixtures/slide_snapshot.bin");

fn restore(kind: DocKind, snapshot: &[u8], updates: &[&[u8]]) -> LiveDoc {
    let persisted = PersistedDoc {
        snapshot: Some(snapshot.to_vec()),
        snapshot_seq: 0,
        next_seq: updates.len() as i64 + 1,
        updates: updates.iter().map(|u| u.to_vec()).collect(),
        saved_node_version: None,
        pending_save: false,
    };
    LiveDoc::restore(Uuid::nil(), "default", Some(kind), &persisted).expect("復元できる")
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|w| w == needle)
}

#[test]
fn 保存済みのノートがそのまま開ける() {
    let live = restore(
        DocKind::Note,
        NOTE_SNAPSHOT,
        &[NOTE_LEGACY_LEVEL, NOTE_DELETION],
    );
    let expected = include_str!("fixtures/note.md");
    assert_eq!(live.serialize_content().unwrap(), expected);

    // 書き出し直した snapshot からも同じ内容になる。
    let again = restore(DocKind::Note, &live.full_state().unwrap(), &[]);
    assert_eq!(again.serialize_content().unwrap(), expected);
}

#[test]
fn 保存済みのスライドがそのまま開ける() {
    let live = restore(DocKind::Slide, SLIDE_SNAPSHOT, &[]);
    assert_eq!(
        live.serialize_content().unwrap(),
        include_str!("fixtures/slide.json")
    );
}

/// 以前の書き込みが BigInt で残した見出しの段は、読み込むと Number としてクライアントへ届く
/// （#886・BigInt のままだとエディタが全部 H1 で描く）。
#[test]
fn 以前の_bigint_の属性は_number_で届く() {
    // 値の数と、値（lib0: 122 = BigInt（8 バイト）、125 = 整数の Number）。
    let bigint = [1, 122, 0, 0, 0, 0, 0, 0, 0, 2];
    let number = [1, 125, 2];
    assert!(contains(NOTE_LEGACY_LEVEL, &bigint), "見本の前提");

    let live = restore(DocKind::Note, NOTE_SNAPSHOT, &[NOTE_LEGACY_LEVEL]);
    let sent = live.full_state().unwrap();
    assert!(!contains(&sent, &bigint));
    assert!(contains(&sent, &number));
}

/// 旧形式の値を含むノートを開いても、開く前にオフラインで行われた属性の編集が残る。
#[test]
fn 以前の値があっても_オフラインの編集は上書きされない() {
    use yrs::updates::decoder::Decode;
    use yrs::{Any, Doc, ReadTxn, Transact, Update, Xml, XmlFragment, XmlOut};

    let client = Doc::new();
    let fragment = client.get_or_insert_xml_fragment("default");
    for bytes in [NOTE_SNAPSHOT, NOTE_LEGACY_LEVEL] {
        let update = Update::decode_v1(bytes).unwrap();
        client.transact_mut().apply_update(update).unwrap();
    }
    let known = client.transact().state_vector();
    {
        let mut txn = client.transact_mut();
        let list = fragment.children(&txn).find_map(|node| match node {
            XmlOut::Element(el) if &**el.tag() == "orderedList" => Some(el),
            _ => None,
        });
        let list = list.expect("番号付きリスト");
        list.insert_attribute(&mut txn, "start", Any::from(7));
    }
    let edit = client.transact().encode_state_as_update_v1(&known);

    let live = restore(DocKind::Note, NOTE_SNAPSHOT, &[NOTE_LEGACY_LEVEL]);
    live.apply_update_bytes(&edit).unwrap();
    let md = live.serialize_content().unwrap();
    assert!(md.contains("\n7. 三\n8. 四\n"), "{md}");
}
