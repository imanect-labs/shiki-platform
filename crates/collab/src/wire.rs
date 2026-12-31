//! 受信データの件数と深さの検査（yrs のデコードの前に通す）。
//!
//! yrs の v1 形式を先頭から順にたどり、書かれた件数が残りのバイト数に収まるか、値の入れ子が
//! [`MAX_VALUE_DEPTH`] 以内かを確かめる。クライアント ID と clock が
//! 表せる範囲にあるかも見る。値の妥当性は見ない（それは yrs のデコードが断る）。
//!
//! **読み進め方は yrs のデコードと揃える。** ずれると別の位置を件数や値として読むため、数値と
//! 長さの読み取りは yrs の [`Cursor`] をそのまま使い、消費したバイト数が yrs と一致することを
//! テストで固定している。yrs を上げるときはこのテストで確かめる。

use yrs::block::{
    BLOCK_GC_REF_NUMBER, BLOCK_ITEM_ANY_REF_NUMBER, BLOCK_ITEM_BINARY_REF_NUMBER,
    BLOCK_ITEM_DELETED_REF_NUMBER, BLOCK_ITEM_DOC_REF_NUMBER, BLOCK_ITEM_EMBED_REF_NUMBER,
    BLOCK_ITEM_FORMAT_REF_NUMBER, BLOCK_ITEM_JSON_REF_NUMBER, BLOCK_ITEM_STRING_REF_NUMBER,
    BLOCK_ITEM_TYPE_REF_NUMBER, BLOCK_SKIP_REF_NUMBER, HAS_ORIGIN, HAS_PARENT_SUB,
    HAS_RIGHT_ORIGIN,
};
use yrs::encoding::read::{Cursor, Error as ReadError, Read};
use yrs::sync::protocol::{MSG_AWARENESS, MSG_SYNC, MSG_SYNC_STEP_1};
use yrs::types::{
    TYPE_REFS_ARRAY, TYPE_REFS_DOC, TYPE_REFS_MAP, TYPE_REFS_TEXT, TYPE_REFS_UNDEFINED,
    TYPE_REFS_XML_ELEMENT, TYPE_REFS_XML_FRAGMENT, TYPE_REFS_XML_HOOK, TYPE_REFS_XML_TEXT,
};

use crate::error::CollabError;

/// update の中の値（配列・Map）の入れ子の上限。serde_json の既定の上限と同じ値で、
/// エディタが書く属性（スカラーと文字列の配列）には十分に大きい。
pub const MAX_VALUE_DEPTH: usize = 128;

/// awareness の client 数の上限（1 メッセージの件数と、1 接続が名乗る累計の両方）。
/// 標準のクライアントは自分の分のほか、時間切れになった参加者の分をまとめて送る。
pub const MAX_AWARENESS_CLIENTS: usize = 1024;

/// state vector の client 数の上限。文書を編集したことのある client の数なので大きめに取る。
pub const MAX_STATE_VECTOR_CLIENTS: usize = 1_000_000;

/// クライアント ID の上限（JS の安全な整数。yrs の `ClientID` が表せる範囲）。
const MAX_CLIENT_ID: u64 = (1 << 53) - 1;

/// clock の上限。yrs は u32 で持ち、適用や離席のたびに足すので、余裕を残した値にする。
const MAX_CLOCK: u64 = i32::MAX as u64;

type Check<T = ()> = Result<T, CollabError>;

/// y-sync の 1 メッセージを確かめる。update の中身は見ない（適用の直前に [`check_update`]）。
pub(crate) fn check_message(bytes: &[u8]) -> Check {
    let mut cur = Cursor::new(bytes);
    let tag: u8 = cur.read_var().map_err(unreadable)?;
    match tag {
        MSG_SYNC => {
            let tag: u8 = cur.read_var().map_err(unreadable)?;
            if tag == MSG_SYNC_STEP_1 {
                check_state_vector(cur.read_buf().map_err(unreadable)?)?;
            }
        }
        MSG_AWARENESS => check_awareness(cur.read_buf().map_err(unreadable)?)?,
        // 他の種別は件数を持たない。
        _ => {}
    }
    Ok(())
}

/// update（v1）を確かめる。
pub(crate) fn check_update(bytes: &[u8]) -> Check {
    skip_update(&mut Cursor::new(bytes))
}

fn check_state_vector(bytes: &[u8]) -> Check {
    let mut cur = Cursor::new(bytes);
    let declared: u32 = cur.read_var().map_err(unreadable)?;
    let clients = fitting(&cur, declared as usize, 2)?;
    at_most(clients, MAX_STATE_VECTOR_CLIENTS)?;
    for _ in 0..clients {
        skip_id(&mut cur)?;
    }
    Ok(())
}

fn check_awareness(bytes: &[u8]) -> Check {
    let mut cur = Cursor::new(bytes);
    let declared: usize = cur.read_var().map_err(unreadable)?;
    let clients = fitting(&cur, declared, 3)?;
    at_most(clients, MAX_AWARENESS_CLIENTS)?;
    for _ in 0..clients {
        skip_id(&mut cur)?;
        skip_buf(&mut cur)?;
    }
    Ok(())
}

fn skip_update(cur: &mut Cursor<'_>) -> Check {
    for _ in 0..read_count(cur, 3)? {
        let blocks: u32 = cur.read_var().map_err(unreadable)?;
        skip_client(cur)?;
        let mut clock = read_clock(cur)?;
        for _ in 0..fitting(cur, blocks as usize, 2)? {
            clock = advance(clock, skip_block(cur)?)?;
        }
    }
    // 削除された範囲（client ごとの clock と長さの列）。
    for _ in 0..read_count(cur, 2)? {
        skip_client(cur)?;
        for _ in 0..read_count(cur, 2)? {
            let clock = read_clock(cur)?;
            advance(clock, read_clock(cur)?)?;
        }
    }
    Ok(())
}

/// ブロックを 1 つ読み飛ばし、進む clock の量（中身の長さ）を返す。
fn skip_block(cur: &mut Cursor<'_>) -> Check<u64> {
    let info = cur.read_u8().map_err(unreadable)?;
    if info == BLOCK_GC_REF_NUMBER || info == BLOCK_SKIP_REF_NUMBER {
        return read_clock(cur);
    }
    if info & HAS_ORIGIN != 0 {
        skip_id(cur)?;
    }
    if info & HAS_RIGHT_ORIGIN != 0 {
        skip_id(cur)?;
    }
    if info & (HAS_ORIGIN | HAS_RIGHT_ORIGIN) == 0 {
        // 親は名前（1）か、要素の ID。
        let named: u32 = cur.read_var().map_err(unreadable)?;
        if named == 1 {
            skip_buf(cur)?;
        } else {
            skip_id(cur)?;
        }
        if info & HAS_PARENT_SUB != 0 {
            skip_buf(cur)?;
        }
    }
    skip_content(cur, info & 0b1111)
}

/// ブロックの中身を読み飛ばし、その長さ（yrs の `ItemContent::len` と同じ数え方）を返す。
fn skip_content(cur: &mut Cursor<'_>, kind: u8) -> Check<u64> {
    match kind {
        BLOCK_ITEM_DELETED_REF_NUMBER => return read_clock(cur),
        BLOCK_ITEM_JSON_REF_NUMBER => {
            // yrs は書かれた件数より 1 つ多く読む（旧形式。揃えないと読む位置がずれる）。
            let strings = read_count(cur, 1)? + 1;
            for _ in 0..strings {
                skip_buf(cur)?;
            }
            return Ok(strings as u64);
        }
        // 文字列は UTF-16 で数える。
        BLOCK_ITEM_STRING_REF_NUMBER => {
            let text = cur.read_string().map_err(unreadable)?;
            return Ok(text.encode_utf16().count() as u64);
        }
        BLOCK_ITEM_ANY_REF_NUMBER => {
            let values = read_count(cur, 1)?;
            for _ in 0..values {
                skip_value(cur)?;
            }
            return Ok(values as u64);
        }
        // Embed は JSON の文字列で、入れ子は serde_json の上限が断る。
        BLOCK_ITEM_BINARY_REF_NUMBER | BLOCK_ITEM_EMBED_REF_NUMBER => skip_buf(cur)?,
        BLOCK_ITEM_FORMAT_REF_NUMBER => {
            skip_buf(cur)?;
            skip_buf(cur)?;
        }
        BLOCK_ITEM_TYPE_REF_NUMBER => match cur.read_u8().map_err(unreadable)? {
            TYPE_REFS_XML_ELEMENT => skip_buf(cur)?,
            TYPE_REFS_ARRAY
            | TYPE_REFS_MAP
            | TYPE_REFS_TEXT
            | TYPE_REFS_XML_FRAGMENT
            | TYPE_REFS_XML_HOOK
            | TYPE_REFS_XML_TEXT
            | TYPE_REFS_DOC
            | TYPE_REFS_UNDEFINED => {}
            _ => return Err(rejected("未知の型")),
        },
        BLOCK_ITEM_DOC_REF_NUMBER => {
            skip_buf(cur)?;
            skip_value(cur)?;
        }
        _ => return Err(rejected("未知のブロック")),
    }
    Ok(1)
}

/// 読みかけの配列・Map。
struct Open {
    remaining: usize,
    is_map: bool,
}

/// 値を 1 つ読み飛ばす。入れ子は積んだ [`Open`] で数え、上限を超えたら断る。
fn skip_value(cur: &mut Cursor<'_>) -> Check {
    let mut open: Vec<Open> = Vec::new();
    loop {
        // 種別の番号は lib0 の Any（yrs の `Any::decode` と同じ表）。
        let container = match cur.read_u8().map_err(unreadable)? {
            // undefined / null / false / true
            120 | 121 | 126 | 127 => None,
            // 整数・文字列・バイト列
            125 => {
                let _: i64 = cur.read_var().map_err(unreadable)?;
                None
            }
            116 | 119 => {
                skip_buf(cur)?;
                None
            }
            // float32 / float64 / bigint
            124 => {
                cur.read_exact(4).map_err(unreadable)?;
                None
            }
            122 | 123 => {
                cur.read_exact(8).map_err(unreadable)?;
                None
            }
            kind @ (117 | 118) => {
                let is_map = kind == 118;
                let declared: usize = cur.read_var().map_err(unreadable)?;
                Some(Open {
                    remaining: fitting(cur, declared, if is_map { 2 } else { 1 })?,
                    is_map,
                })
            }
            _ => return Err(rejected("未知の値")),
        };
        if let Some(container) = container {
            at_most(open.len() + 1, MAX_VALUE_DEPTH)?;
            open.push(container);
        }
        // 読み終えた入れ子を閉じ、次の要素へ進む（全部閉じたら値の終わり）。
        while open.last().is_some_and(|o| o.remaining == 0) {
            open.pop();
        }
        let Some(current) = open.last_mut() else {
            return Ok(());
        };
        current.remaining -= 1;
        if current.is_map {
            skip_buf(cur)?;
        }
    }
}

/// 件数（u32）を読む。`min_bytes` は 1 件の最小のバイト数。
fn read_count(cur: &mut Cursor<'_>, min_bytes: usize) -> Check<usize> {
    let declared: u32 = cur.read_var().map_err(unreadable)?;
    fitting(cur, declared as usize, min_bytes)
}

/// 件数が残りのバイト数に収まることを確かめる。
fn fitting(cur: &Cursor<'_>, count: usize, min_bytes: usize) -> Check<usize> {
    at_most(count, (cur.buf.len() - cur.next) / min_bytes)?;
    Ok(count)
}

fn at_most(value: usize, max: usize) -> Check {
    if value > max {
        return Err(rejected("件数か深さが上限を超えている"));
    }
    Ok(())
}

/// clock（か長さ）を 1 つ読む。
fn read_clock(cur: &mut Cursor<'_>) -> Check<u64> {
    let clock: u64 = cur.read_var().map_err(unreadable)?;
    advance(clock, 0)
}

/// clock を進める。[`MAX_CLOCK`] を超えるなら断る。
fn advance(clock: u64, len: u64) -> Check<u64> {
    match clock.checked_add(len) {
        Some(end) if end <= MAX_CLOCK => Ok(end),
        _ => Err(rejected("clock が範囲の外")),
    }
}

/// クライアント ID を 1 つ読み飛ばす。
fn skip_client(cur: &mut Cursor<'_>) -> Check {
    let client: u64 = cur.read_var().map_err(unreadable)?;
    if client > MAX_CLIENT_ID {
        return Err(rejected("クライアント ID が範囲の外"));
    }
    Ok(())
}

/// ID（client と clock）を 1 つ読み飛ばす。
fn skip_id(cur: &mut Cursor<'_>) -> Check {
    skip_client(cur)?;
    read_clock(cur)?;
    Ok(())
}

fn skip_buf(cur: &mut Cursor<'_>) -> Check {
    cur.read_buf().map_err(unreadable)?;
    Ok(())
}

// map_err に渡すため値で受ける。
#[allow(clippy::needless_pass_by_value)]
fn unreadable(e: ReadError) -> CollabError {
    CollabError::InvalidUpdate(e.to_string())
}

fn rejected(reason: &str) -> CollabError {
    CollabError::InvalidUpdate(reason.to_string())
}

#[cfg(test)]
#[path = "wire_tests.rs"]
mod tests;
