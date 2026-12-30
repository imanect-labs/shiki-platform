//! 受信データの件数と深さの検査（yrs のデコードの前に通す）。
//!
//! yrs の v1 形式を先頭から順にたどり、書かれた件数が残りのバイト数に収まるか、値の入れ子が
//! [`MAX_VALUE_DEPTH`] 以内かを確かめる。文字列の中身や値の妥当性は見ない
//! （それは yrs のデコードが断る）。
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

/// update（v1）を確かめる。小さい整数の BigInt を含むなら `true`（yrs は読んだ後に Number と
/// 区別せず、書き出すと Number になる。大きい値は BigInt のまま往復するので数えない）。
pub(crate) fn check_update(bytes: &[u8]) -> Check<bool> {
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

/// 以下の `skip_*` のうち真偽値を返すものは、読み飛ばした値に小さい整数の BigInt が
/// あったかを返す。
fn skip_update(cur: &mut Cursor<'_>) -> Check<bool> {
    let mut bigint = false;
    for _ in 0..read_count(cur, 3)? {
        let blocks: u32 = cur.read_var().map_err(unreadable)?;
        skip_id(cur)?; // client と開始 clock
        for _ in 0..fitting(cur, blocks as usize, 2)? {
            bigint |= skip_block(cur)?;
        }
    }
    // 削除された範囲（client ごとの clock と長さの列）。
    for _ in 0..read_count(cur, 2)? {
        skip_client(cur)?;
        for _ in 0..read_count(cur, 2)? {
            skip_var(cur)?;
            skip_var(cur)?;
        }
    }
    Ok(bigint)
}

fn skip_block(cur: &mut Cursor<'_>) -> Check<bool> {
    let info = cur.read_u8().map_err(unreadable)?;
    if info == BLOCK_GC_REF_NUMBER || info == BLOCK_SKIP_REF_NUMBER {
        skip_var(cur)?;
        return Ok(false);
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

fn skip_content(cur: &mut Cursor<'_>, kind: u8) -> Check<bool> {
    match kind {
        BLOCK_ITEM_DELETED_REF_NUMBER => skip_var(cur)?,
        BLOCK_ITEM_JSON_REF_NUMBER => {
            // yrs は書かれた件数より 1 つ多く読む（旧形式。揃えないと読む位置がずれる）。
            let strings = read_count(cur, 1)?;
            for _ in 0..=strings {
                skip_buf(cur)?;
            }
        }
        // Embed は JSON の文字列で、入れ子は serde_json の上限が断る。
        BLOCK_ITEM_BINARY_REF_NUMBER
        | BLOCK_ITEM_STRING_REF_NUMBER
        | BLOCK_ITEM_EMBED_REF_NUMBER => skip_buf(cur)?,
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
        BLOCK_ITEM_ANY_REF_NUMBER => {
            let mut bigint = false;
            for _ in 0..read_count(cur, 1)? {
                bigint |= skip_value(cur)?;
            }
            return Ok(bigint);
        }
        BLOCK_ITEM_DOC_REF_NUMBER => {
            skip_buf(cur)?;
            return skip_value(cur);
        }
        _ => return Err(rejected("未知のブロック")),
    }
    Ok(false)
}

/// 読みかけの配列・Map。
struct Open {
    remaining: usize,
    is_map: bool,
}

/// 値を 1 つ読み飛ばす。入れ子は積んだ [`Open`] で数え、上限を超えたら断る。
fn skip_value(cur: &mut Cursor<'_>) -> Check<bool> {
    let mut bigint = false;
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
            // bigint
            122 => {
                let n = cur.read_i64().map_err(unreadable)?;
                bigint |= i32::try_from(n).is_ok();
                None
            }
            // float32 / float64
            124 => {
                cur.read_exact(4).map_err(unreadable)?;
                None
            }
            123 => {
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
            return Ok(bigint);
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

fn skip_var(cur: &mut Cursor<'_>) -> Check {
    let _: u64 = cur.read_var().map_err(unreadable)?;
    Ok(())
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
    skip_var(cur)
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
