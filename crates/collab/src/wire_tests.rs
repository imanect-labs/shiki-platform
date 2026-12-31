//! `wire` のテスト。上限の前後の扱いと、読み進め方が yrs と揃っていることを固定する。

use std::collections::HashMap;
use std::sync::Arc;

use yrs::block::ClientID;
use yrs::sync::awareness::AwarenessUpdateEntry;
use yrs::sync::{AwarenessUpdate, Message, SyncMessage};
use yrs::updates::decoder::{Decode, Decoder, DecoderV1};
use yrs::updates::encoder::Encode;
use yrs::{
    Any, Array, Doc, Map, ReadTxn, StateVector, Text, Transact, Update, WriteTxn, XmlElementPrelim,
    XmlFragment, XmlTextPrelim,
};

use super::*;

/// 可変長の整数（lib0 の varUint）。
fn var(mut n: u64) -> Vec<u8> {
    let mut out = Vec::new();
    while n >= 0x80 {
        out.push((n & 0x7f) as u8 | 0x80);
        n >>= 7;
    }
    out.push(n as u8);
    out
}

/// 件数の欄と中身を別々に決めた列。
fn list(declared: usize, items: usize, item: &[u8]) -> Vec<u8> {
    [var(declared as u64), item.repeat(items)].concat()
}

/// 長さを付けた中身を、種別の番号の後ろに置く。
fn framed(tags: &[u8], body: &[u8]) -> Vec<u8> {
    [tags, &var(body.len() as u64), body].concat()
}

/// ブロック 1 つだけの update（client 1・clock 0・削除なし）。
fn single_block(block: &[u8]) -> Vec<u8> {
    [&[1, 1, 1, 0], block, &[0]].concat()
}

/// ルート `m` のキー `k` に中身を置くブロック。
fn map_entry(kind: u8, content: &[u8]) -> Vec<u8> {
    [&[HAS_PARENT_SUB | kind, 1, 1, b'm', 1, b'k'], content].concat()
}

fn nested(depth: usize) -> Any {
    (0..depth).fold(Any::Null, |inner, i| {
        if i % 2 == 0 {
            Any::Array(Arc::from([inner]))
        } else {
            Any::Map(Arc::new(HashMap::from([("k".to_string(), inner)])))
        }
    })
}

/// 値を 1 つ持つ文書の全状態。
fn update_with(value: Any) -> Vec<u8> {
    let doc = Doc::new();
    let map = doc.get_or_insert_map("m");
    map.insert(&mut doc.transact_mut(), "k", value);
    let update = doc
        .transact()
        .encode_state_as_update_v1(&StateVector::default());
    update
}

/// いろいろな種類の中身・書式・削除を持つ文書の全状態。
fn varied_update() -> Vec<u8> {
    let doc = Doc::new();
    let text = doc.get_or_insert_text("text");
    let map = doc.get_or_insert_map("map");
    let array = doc.get_or_insert_array("array");
    {
        let mut txn = doc.transact_mut();
        text.insert(&mut txn, 0, "日本語🙂 text");
        text.format(
            &mut txn,
            3,
            6,
            HashMap::from([("bold".into(), true.into())]),
        );
        text.insert_embed(&mut txn, 3, nested(3));
        map.insert(&mut txn, "数", 1.5);
        map.insert(&mut txn, "sub", Doc::new());
        map.insert(&mut txn, "map", yrs::MapPrelim::from([("a", 1)]));
        map.insert(&mut txn, "text", yrs::TextPrelim::new("t"));
        map.insert(&mut txn, "array", yrs::ArrayPrelim::from([1, 2]));
        let values = [
            Any::Null,
            Any::Undefined,
            Any::Bool(true),
            Any::Bool(false),
            Any::from(-70_000),
            Any::from(0.1),
            Any::from(0.5),
            Any::from(i64::MAX - 1),
            Any::from("文字"),
            Any::Buffer(Arc::from([1u8, 2, 3])),
            Any::Array(Arc::from([])),
            Any::Map(Arc::new(HashMap::new())),
            nested(5),
        ];
        array.insert_range(&mut txn, 0, values);
        let xml = txn.get_or_insert_xml_fragment("xml");
        let el = xml.push_back(&mut txn, XmlElementPrelim::empty("p"));
        el.push_back(&mut txn, XmlTextPrelim::new("本文"));
        xml.push_back(&mut txn, XmlElementPrelim::empty("hr"));
    }
    {
        let mut txn = doc.transact_mut();
        array.remove_range(&mut txn, 2, 3);
        text.remove_range(&mut txn, 0, 3);
        map.insert(&mut txn, "map", Any::Null);
    }
    let update = doc
        .transact()
        .encode_state_as_update_v1(&StateVector::default());
    update
}

/// エディタが今は書かない種類のブロック（形式としては読める）。
fn rare_updates() -> Vec<Vec<u8>> {
    let string = [1, b'a'];
    vec![
        single_block(&map_entry(
            BLOCK_ITEM_JSON_REF_NUMBER,
            &[&[1], &string[..], &string[..]].concat(),
        )),
        single_block(&map_entry(BLOCK_ITEM_BINARY_REF_NUMBER, &string)),
        single_block(&map_entry(
            BLOCK_ITEM_TYPE_REF_NUMBER,
            &[TYPE_REFS_XML_HOOK],
        )),
        single_block(&map_entry(
            BLOCK_ITEM_TYPE_REF_NUMBER,
            &[TYPE_REFS_UNDEFINED],
        )),
        single_block(&[BLOCK_SKIP_REF_NUMBER, 3]),
        single_block(&[BLOCK_GC_REF_NUMBER, 3]),
    ]
}

/// yrs が読んだバイト数（読めなければ `None`）。
fn yrs_consumed(bytes: &[u8]) -> Option<usize> {
    let mut decoder = DecoderV1::from(bytes);
    Update::decode(&mut decoder).ok()?;
    Some(bytes.len() - decoder.read_to_end().ok()?.len())
}

fn wire_consumed(bytes: &[u8]) -> Option<usize> {
    let mut cur = Cursor::new(bytes);
    skip_update(&mut cur).ok()?;
    Some(cur.next)
}

#[test]
fn 読み進め方は_yrs_と揃っている() {
    let mut updates = rare_updates();
    updates.push(varied_update());
    updates.push(update_with(nested(MAX_VALUE_DEPTH)));
    updates.push(Update::default().encode_v1());
    for update in updates {
        // 後ろに余りがあっても、読む範囲が同じこと。
        let padded = [&update[..], &[0; 8]].concat();
        assert_eq!(wire_consumed(&padded), Some(update.len()), "{update:?}");
        assert_eq!(yrs_consumed(&padded), Some(update.len()), "{update:?}");
        for end in 0..update.len() {
            assert_eq!(wire_consumed(&update[..end]), None, "途中で切れたもの");
        }
    }
}

#[test]
fn 値の深さは上限まで通る() {
    check_update(&update_with(nested(MAX_VALUE_DEPTH))).expect("上限ちょうど");
    check_update(&update_with(nested(MAX_VALUE_DEPTH + 1))).expect_err("上限を 1 つ超える");

    // 子文書の設定も同じ値の形式で入る。
    let subdoc = |depth: usize| {
        let mut content = vec![1, b'g'];
        nested(depth).encode(&mut content);
        single_block(&map_entry(BLOCK_ITEM_DOC_REF_NUMBER, &content))
    };
    check_update(&subdoc(MAX_VALUE_DEPTH)).expect("上限ちょうど");
    check_update(&subdoc(MAX_VALUE_DEPTH + 1)).expect_err("上限を 1 つ超える");
}

#[test]
fn 上限の深さの値は適用と書き出しができる() {
    let value = nested(MAX_VALUE_DEPTH);
    let update = update_with(value.clone());
    let doc = Doc::new();
    let map = doc.get_or_insert_map("m");
    doc.transact_mut()
        .apply_update(Update::decode_v1(&update).expect("decode"))
        .expect("apply");
    let txn = doc.transact();
    assert_eq!(map.get(&txn, "k"), Some(yrs::Out::Any(value)));
    assert_eq!(
        txn.encode_state_as_update_v1(&StateVector::default()),
        update
    );
}

#[test]
fn 件数は中身に合うものだけ通る() {
    // (件数の欄と中身から全体を作る関数, 1 件の中身)
    type Build = fn(Vec<u8>) -> Vec<u8>;
    let any = |content: Vec<u8>| single_block(&map_entry(BLOCK_ITEM_ANY_REF_NUMBER, &content));
    let cases: [(Build, &[u8]); 5] = [
        (|b| framed(&[MSG_SYNC, MSG_SYNC_STEP_1], &b), &[1, 0]),
        (|b| framed(&[MSG_AWARENESS], &b), &[1, 0, 0]),
        // client の列（ブロック 1 つ）。
        (|b| b, &[1, 1, 0, BLOCK_GC_REF_NUMBER, 1]),
        // ブロックの列。
        (
            |b| [&[1], &b[..1], &[1, 0], &b[1..]].concat(),
            &[BLOCK_GC_REF_NUMBER, 1],
        ),
        // 削除された範囲の列。
        (|b| [&[0, 1, 1], &b[..]].concat(), &[1, 1]),
    ];
    for (i, (build, item)) in cases.into_iter().enumerate() {
        // update は後ろに空の削除集合が続く。
        let tail: &[u8] = if i == 2 || i == 3 { &[0] } else { &[] };
        let check = |bytes: Vec<u8>| {
            if i < 2 {
                check_message(&bytes)
            } else {
                check_update(&[&bytes, tail].concat())
            }
        };
        assert!(check(build(list(2, 2, item))).is_ok(), "{i}: 件数どおり");
        check(build(list(3, 2, item))).expect_err("件数が合わない");
    }
    // 値の列・配列・Map。
    for (prefix, item) in [
        (vec![], vec![126]),
        (vec![1, 117], vec![126]),
        (vec![1, 118], vec![0, 126]),
    ] {
        let build = |declared| any([prefix.clone(), list(declared, 2, &item)].concat());
        check_update(&build(2)).expect("件数どおり");
        check_update(&build(4)).expect_err("件数が合わない");
    }
}

#[test]
fn 接続から届くメッセージの件数には上限がある() {
    let awareness = |clients: usize| {
        let clients = (0..clients as u64)
            .map(|id| {
                let entry = AwarenessUpdateEntry {
                    clock: 1,
                    json: "{}".into(),
                };
                (ClientID::new(id), entry)
            })
            .collect();
        Message::Awareness(AwarenessUpdate { clients }).encode_v1()
    };
    check_message(&awareness(MAX_AWARENESS_CLIENTS)).expect("上限ちょうど");
    check_message(&awareness(MAX_AWARENESS_CLIENTS + 1)).expect_err("上限を 1 つ超える");

    let state_vector = |n: usize| framed(&[MSG_SYNC, MSG_SYNC_STEP_1], &list(n, n, &[1, 0]));
    check_message(&state_vector(MAX_STATE_VECTOR_CLIENTS)).expect("上限ちょうど");
    check_message(&state_vector(MAX_STATE_VECTOR_CLIENTS + 1)).expect_err("上限を 1 つ超える");
}

#[test]
fn ふだんのメッセージは通る() {
    let doc = Doc::new();
    doc.get_or_insert_text("t")
        .insert(&mut doc.transact_mut(), 0, "本文");
    let sv = doc.transact().state_vector();
    for message in [
        Message::Sync(SyncMessage::SyncStep1(sv)),
        Message::Sync(SyncMessage::SyncStep1(StateVector::default())),
        Message::Sync(SyncMessage::SyncStep2(varied_update())),
        Message::Sync(SyncMessage::Update(varied_update())),
        Message::Awareness(AwarenessUpdate {
            clients: HashMap::new(),
        }),
        Message::AwarenessQuery,
        Message::Auth(None),
        Message::Custom(9, vec![1, 2]),
    ] {
        assert!(check_message(&message.encode_v1()).is_ok(), "{message:?}");
    }
}

#[test]
fn 知らない種別は断る() {
    check_message(&[]).expect_err("空");
    for block in [
        map_entry(0b1111, &[]),
        map_entry(BLOCK_ITEM_TYPE_REF_NUMBER, &[14]),
        map_entry(BLOCK_ITEM_ANY_REF_NUMBER, &[1, 1]),
    ] {
        check_update(&single_block(&block)).expect_err("未知の種別");
    }
}

#[test]
fn クライアント_id_は表せる範囲だけ通る() {
    let block = |head: &[u8], id: &[u8]| {
        // 中身は長さ 1 の削除済み。
        single_block(&[head, id, &[0, BLOCK_ITEM_DELETED_REF_NUMBER]].concat())
    };
    let positions = |client: u64| {
        let id = var(client);
        [
            check_message(&framed(
                &[MSG_SYNC, MSG_SYNC_STEP_1],
                &[&[1], &id[..], &[0]].concat(),
            )),
            check_message(&framed(
                &[MSG_AWARENESS],
                &[&[1], &id[..], &[0, 0]].concat(),
            )),
            // ブロックの持ち主
            check_update(&[&[1, 1], &id[..], &[0, BLOCK_GC_REF_NUMBER, 1, 0]].concat()),
            // 左右の参照先と、親の要素
            check_update(&block(&[HAS_ORIGIN | BLOCK_ITEM_DELETED_REF_NUMBER], &id)),
            check_update(&block(
                &[HAS_RIGHT_ORIGIN | BLOCK_ITEM_DELETED_REF_NUMBER],
                &id,
            )),
            check_update(&block(&[BLOCK_ITEM_DELETED_REF_NUMBER, 0], &id)),
            // 削除された範囲の持ち主
            check_update(&[&[0, 1], &id[..], &[1, 0, 1]].concat()),
        ]
    };
    for (i, result) in positions(MAX_CLIENT_ID).into_iter().enumerate() {
        assert!(result.is_ok(), "{i}: 上限ちょうど {result:?}");
    }
    for (i, result) in positions(MAX_CLIENT_ID + 1).into_iter().enumerate() {
        assert!(result.is_err(), "{i}: 上限を 1 つ超える");
    }
}

#[test]
fn clock_は範囲の中だけ通る() {
    let positions = |clock: u64| {
        let end = var(clock);
        let before = var(clock - 2);
        let block = |block: &[u8]| [&[1, 1, 1], &before[..], block, &[0]].concat();
        let string = [
            &[BLOCK_ITEM_STRING_REF_NUMBER, 1, 1, b'm', 4][..],
            "🙂".as_bytes(),
        ]
        .concat();
        [
            check_message(&framed(
                &[MSG_SYNC, MSG_SYNC_STEP_1],
                &[&[1, 1], &end[..]].concat(),
            )),
            check_message(&framed(
                &[MSG_AWARENESS],
                &[&[1, 1], &end[..], &[0]].concat(),
            )),
            // 長さを足した終わりの位置
            check_update(&block(&[BLOCK_GC_REF_NUMBER, 2])),
            check_update(&block(&[BLOCK_ITEM_DELETED_REF_NUMBER, 1, 1, b'm', 2])),
            check_update(&block(&[
                BLOCK_ITEM_ANY_REF_NUMBER,
                1,
                1,
                b'm',
                2,
                126,
                126,
            ])),
            check_update(&block(&string)), // UTF-16 で 2 つ
            check_update(&block(&[
                BLOCK_ITEM_JSON_REF_NUMBER,
                1,
                1,
                b'm',
                1,
                1,
                b'a',
                1,
                b'a',
            ])),
            // 参照先
            check_update(&single_block(
                &[
                    &[HAS_ORIGIN | BLOCK_ITEM_DELETED_REF_NUMBER, 1],
                    &end[..],
                    &[1],
                ]
                .concat(),
            )),
            // 削除された範囲の終わり
            check_update(&[&[0, 1, 1, 1], &before[..], &[2]].concat()),
        ]
    };
    for (i, result) in positions(MAX_CLOCK).into_iter().enumerate() {
        assert!(result.is_ok(), "{i}: 上限ちょうど {result:?}");
    }
    for (i, result) in positions(MAX_CLOCK + 1).into_iter().enumerate() {
        assert!(result.is_err(), "{i}: 上限を 1 つ超える");
    }
}
