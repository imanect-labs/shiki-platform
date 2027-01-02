//! JSON の一括取込の本文（`{ rows: [{ key?, data }], index_mode?, abort_on_invalid? }`）の読み方。
//!
//! 本文は元のバイト列のまま持ち、行は位置だけを覚える。値に広げるのは使うときに 1 行ずつで、1 行の大きさは
//! [`MAX_BULK_ROW_BYTES`] まで（ステージングへ送るときと同じ判定）。広げる途中の大きさにも上限がある。

use std::fmt;

use serde::de::{DeserializeSeed, Deserializer, IgnoredAny, MapAccess, SeqAccess, Visitor};
use serde::Deserialize;
use serde_json::value::RawValue;
use serde_json::{Map, Value};

use super::rows::{exceeds_row_limit, row_too_large, too_many_rows};
use super::{BulkImportOptions, BulkIndexMode, BulkUpsertRow, MAX_BULK_ROWS, MAX_BULK_ROW_BYTES};
use crate::DataError;

/// 読み終えた JSON の取込の行。
#[derive(Debug)]
pub struct BulkJsonRows {
    body: Vec<u8>,
    /// 行の位置（`body` の中の始まりと終わり）。
    spans: Vec<(usize, usize)>,
    /// 本文にあった行の数（[`MAX_BULK_ROWS`] を超えた分は `spans` に持たない）。
    total: usize,
    /// 大きすぎる最初の行（1 始まり）。
    too_large: Option<usize>,
}

impl BulkJsonRows {
    /// 本文の構文と行の形を確かめ、行の位置を覚える。
    ///
    /// 行の数と大きさの上限は、取込の開始（[`crate::DataStore::start_bulk_import_json`]）が断る。
    ///
    /// # Errors
    /// JSON の構文か形の誤り（位置は本文の中の位置）。
    pub fn parse(body: Vec<u8>) -> Result<(Self, BulkImportOptions), serde_json::Error> {
        let shape: Request<CheckedRows> = serde_json::from_slice(&body)?;
        let spans = if shape.rows.total > MAX_BULK_ROWS || shape.rows.too_large.is_some() {
            Vec::new()
        } else {
            let base = body.as_ptr() as usize;
            let raw: Request<RawRows<'_>> = serde_json::from_slice(&body)?;
            raw.rows
                .0
                .into_iter()
                .map(|r| {
                    let start = r.get().as_ptr() as usize - base;
                    (start, start + r.get().len())
                })
                .collect()
        };
        let opts = BulkImportOptions {
            index_mode: shape.index_mode,
            abort_on_invalid: shape.abort_on_invalid,
        };
        let rows = BulkJsonRows {
            body,
            spans,
            total: shape.rows.total,
            too_large: shape.rows.too_large,
        };
        Ok((rows, opts))
    }

    /// 行の数と大きさの上限。
    pub(super) fn check_limits(&self) -> Result<(), DataError> {
        if self.total > MAX_BULK_ROWS {
            return Err(too_many_rows());
        }
        self.too_large.map_or(Ok(()), |n| Err(row_too_large(n)))
    }

    pub(super) fn len(&self) -> usize {
        self.total
    }

    /// `i` 行目（0 始まり）の本文の中の大きさ。
    pub(super) fn row_bytes(&self, i: usize) -> usize {
        self.spans.get(i).map_or(0, |(start, end)| end - start)
    }

    /// `i` 行目（0 始まり）を値に広げる。
    pub(super) fn row(&self, i: usize) -> Result<BulkUpsertRow, DataError> {
        // 形は `parse` が確かめている。
        let broken = || DataError::Internal(format!("取込の {} 行目を読み直せません", i + 1));
        let (start, end) = *self.spans.get(i).ok_or_else(broken)?;
        // 大きさも `parse` が確かめたので、数え直さない。
        let row: Row<CheckedData> = self
            .body
            .get(start..end)
            .and_then(|b| serde_json::from_slice(b).ok())
            .ok_or_else(broken)?;
        Ok(BulkUpsertRow {
            key: row.key,
            record_id: None,
            expected_rev: None,
            data: row.data.0,
        })
    }
}

/// 本文の形（`R` は行の読み方）。
#[derive(Deserialize)]
struct Request<R> {
    rows: R,
    #[serde(default)]
    index_mode: BulkIndexMode,
    #[serde(default)]
    abort_on_invalid: bool,
}

#[derive(Deserialize)]
struct Row<D> {
    key: Option<String>,
    data: D,
}

/// 1 行ずつ広げて確かめ、すぐに捨てた結果。
struct CheckedRows {
    total: usize,
    too_large: Option<usize>,
}

impl<'de> Deserialize<'de> for CheckedRows {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = CheckedRows;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a sequence")
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<CheckedRows, A::Error> {
                let mut out = CheckedRows {
                    total: 0,
                    too_large: None,
                };
                while out.total < MAX_BULK_ROWS {
                    let Some(row) = seq.next_element::<Row<RowData>>()? else {
                        return Ok(out);
                    };
                    out.total += 1;
                    if row.data.0.is_none() && out.too_large.is_none() {
                        out.too_large = Some(out.total);
                    }
                }
                // 上限から先は数えるだけ。
                while seq.next_element::<IgnoredAny>()?.is_some() {
                    out.total += 1;
                }
                Ok(out)
            }
        }
        d.deserialize_seq(V)
    }
}

/// 行の位置を取り出すための、広げない行。
#[derive(Deserialize)]
struct RawRows<'a>(#[serde(borrow)] Vec<&'a RawValue>);

/// 1 行の値を広げる途中に持ってよい大きさ（直列化したバイト数）。
///
/// 同じキーを重ねて書いた行は後のものだけが残るので、広げ終えた行の上限（[`exceeds_row_limit`]・ステージングへ
/// 送るときと同じ判定）とは別に数える。
const MAX_OPEN_ROW_BYTES: usize = 2 * MAX_BULK_ROW_BYTES;

/// 1 行の値（`None` は上限を超えたもの）。
struct RowData(Option<Value>);

impl<'de> Deserialize<'de> for RowData {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let mut left = MAX_OPEN_ROW_BYTES;
        let data = Bounded {
            left: Some(&mut left),
        }
        .deserialize(d)?;
        Ok(RowData(
            data.filter(|v| !exceeds_row_limit(serialized_len(v))),
        ))
    }
}

/// 大きさを確かめ終えた行の値（同じ広げ方で、大きさは数えない）。
struct CheckedData(Value);

impl<'de> Deserialize<'de> for CheckedData {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        // 数えなければ上限には当たらない。
        Bounded { left: None }
            .deserialize(d)?
            .map(CheckedData)
            .ok_or_else(|| serde::de::Error::custom("行の値を読み直せません"))
    }
}

/// JSON に直列化したときのバイト数（文字列は作らない）。
fn serialized_len<T: serde::Serialize + ?Sized>(v: &T) -> usize {
    struct Count(usize);
    impl std::io::Write for Count {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0 += buf.len();
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut n = Count(0);
    // 書き込みは失敗しない。万一直列化できなければ上限を超えたものとして扱う。
    serde_json::to_writer(&mut n, v).map_or(usize::MAX, |()| n.0)
}

/// 直列化した大きさを数えながら [`Value`] に広げる。残りが無くなったら、後ろは読むだけにして `None`。
///
/// 同じキーを重ねて書いた値は、後のものを読む前に捨てる（数えないときも、持つのは残る値だけ）。
struct Bounded<'a> {
    /// 残り（`None` は数えない）。
    left: Option<&'a mut usize>,
}

impl Bounded<'_> {
    /// 中の値を広げるもの（残りを分け合う）。
    fn inner(&mut self) -> Bounded<'_> {
        Bounded {
            left: self.left.as_deref_mut(),
        }
    }

    /// `bytes` を残りから引く（数えないときは `bytes` を計算しない）。
    fn take(&mut self, bytes: impl FnOnce() -> usize) -> bool {
        let Some(left) = self.left.as_deref_mut() else {
            return true;
        };
        let rest = left.checked_sub(bytes());
        *left = rest.unwrap_or(0);
        rest.is_some()
    }

    fn leaf(mut self, v: impl Into<Value>) -> Option<Value> {
        let v = v.into();
        self.take(|| serialized_len(&v)).then_some(v)
    }
}

impl<'de> DeserializeSeed<'de> for Bounded<'_> {
    type Value = Option<Value>;
    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<Option<Value>, D::Error> {
        d.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for Bounded<'_> {
    type Value = Option<Value>;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("any valid JSON value")
    }

    fn visit_unit<E>(self) -> Result<Option<Value>, E> {
        Ok(self.leaf(Value::Null))
    }

    fn visit_bool<E>(self, v: bool) -> Result<Option<Value>, E> {
        Ok(self.leaf(v))
    }

    fn visit_i64<E>(self, v: i64) -> Result<Option<Value>, E> {
        Ok(self.leaf(v))
    }

    fn visit_u64<E>(self, v: u64) -> Result<Option<Value>, E> {
        Ok(self.leaf(v))
    }

    fn visit_f64<E>(self, v: f64) -> Result<Option<Value>, E> {
        Ok(self.leaf(v))
    }

    fn visit_str<E>(mut self, v: &str) -> Result<Option<Value>, E> {
        Ok(self
            .take(|| serialized_len(v))
            .then(|| Value::String(v.to_string())))
    }

    fn visit_seq<A: SeqAccess<'de>>(mut self, mut seq: A) -> Result<Option<Value>, A::Error> {
        let mut out = Vec::new();
        // かっこの 2 文字。要素の区切りは要素ごとに 1 文字（最初の要素には無い）。
        let mut ok = self.take(|| 2);
        while ok {
            match seq.next_element_seed(self.inner())? {
                Some(Some(v)) => {
                    ok = out.is_empty() || self.take(|| 1);
                    out.push(v);
                }
                Some(None) => ok = false,
                None => return Ok(Some(Value::Array(out))),
            }
        }
        drop(out);
        while seq.next_element::<IgnoredAny>()?.is_some() {}
        Ok(None)
    }

    fn visit_map<A: MapAccess<'de>>(mut self, mut map: A) -> Result<Option<Value>, A::Error> {
        let mut out = Map::new();
        let mut ok = self.take(|| 2);
        while ok {
            let Some(key) = map.next_key::<String>()? else {
                return Ok(Some(Value::Object(out)));
            };
            // 同じキーは後のものが残る。先の値は捨て、その分を戻す。
            if let Some(old) = out.remove(&key) {
                if let Some(left) = self.left.as_deref_mut() {
                    *left += serialized_len(&old) + serialized_len(key.as_str()) + 1;
                }
            }
            // コロンと、2 つ目からの区切り。
            ok = self.take(|| serialized_len(key.as_str()) + 1 + usize::from(!out.is_empty()));
            if !ok {
                map.next_value::<IgnoredAny>()?;
                break;
            }
            match map.next_value_seed(self.inner())? {
                Some(v) => {
                    out.insert(key, v);
                }
                None => ok = false,
            }
        }
        drop(out);
        while map.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use serde_json::json;

    fn parse(v: &Value) -> (BulkJsonRows, BulkImportOptions) {
        BulkJsonRows::parse(v.to_string().into_bytes()).unwrap()
    }

    fn message(e: Result<(), DataError>) -> String {
        match e {
            Err(DataError::Invalid(m)) => m,
            other => format!("{other:?}"),
        }
    }

    /// 直列化すると `bytes` バイトになる行の値。
    fn data_of(bytes: usize) -> Value {
        let empty = json!({ "title": "" }).to_string().len();
        json!({ "title": "x".repeat(bytes - empty) })
    }

    /// 読んだ行は、値の種類・行キー・取込の選択を含めて、書いたとおり。
    #[test]
    fn rows_and_options_are_read_as_written() {
        let data = json!({
            "title": "出張\n\"引用\"", "amount": 12.5, "count": -3, "big": u64::MAX,
            "ok": true, "none": null, "tags": ["a", ["b", {}], []], "sub": { "k": { "n": 1 } }
        });
        let (rows, opts) = parse(&json!({
            "rows": [{ "key": "k1", "data": data, "extra": [1, 2] }, { "data": {} }],
            "index_mode": "deferred", "abort_on_invalid": true, "unknown": 1
        }));
        rows.check_limits().unwrap();
        assert_eq!(rows.len(), 2);
        let first = rows.row(0).unwrap();
        assert_eq!(first.key.as_deref(), Some("k1"));
        assert_eq!(first.data, data);
        let second = rows.row(1).unwrap();
        assert_eq!((second.key, second.data), (None, json!({})));
        assert_eq!(opts.index_mode, BulkIndexMode::Deferred);
        assert!(opts.abort_on_invalid);
        let (_, opts) = parse(&json!({ "rows": [] }));
        assert_eq!(opts.index_mode, BulkIndexMode::Auto);
        assert!(!opts.abort_on_invalid);
    }

    /// 形の誤りは、本文の中の位置つきの誤りになる。
    #[test]
    fn malformed_bodies_are_rejected() {
        for (body, want) in [
            ("{\"rows\": [", "EOF"),
            ("{}", "missing field `rows`"),
            ("{\"rows\": [{\"key\": \"a\"}]}", "missing field `data`"),
            ("{\"rows\": 1}", "invalid type"),
            ("{\"rows\": [], \"rows\": []}", "duplicate field `rows`"),
            ("{\"rows\": [], \"index_mode\": \"x\"}", "unknown variant"),
        ] {
            let e = BulkJsonRows::parse(body.into()).unwrap_err().to_string();
            assert!(e.contains(want) && e.contains("line 1"), "{body}: {e}");
        }
    }

    /// 1 行の大きさは上限ちょうどまで読め、1 バイト超えたら何行目かを言って断る。
    #[test]
    fn a_row_is_limited_in_size() {
        let body = |n| json!({ "rows": [{ "data": {} }, { "data": data_of(n) }, { "data": {} }] });
        let (rows, _) = parse(&body(MAX_BULK_ROW_BYTES));
        rows.check_limits().unwrap();
        assert_eq!(rows.row(1).unwrap().data, data_of(MAX_BULK_ROW_BYTES));
        let (rows, _) = parse(&body(MAX_BULK_ROW_BYTES + 1));
        let m = message(rows.check_limits());
        assert!(m.starts_with("2 行目が大きすぎます"), "{m}");
    }

    /// 入れ子の値を含む行も、直列化した大きさで同じ上限に掛かる。
    #[test]
    fn nested_values_count_toward_the_row_limit() {
        let list = |bytes: usize| json!({ "a": vec![0; (bytes - json!({ "a": [] }).to_string().len()).div_ceil(2)] });
        let at = list(MAX_BULK_ROW_BYTES - 1);
        assert!(at.to_string().len() <= MAX_BULK_ROW_BYTES);
        let (rows, _) = parse(&json!({ "rows": [{ "data": at }] }));
        rows.check_limits().unwrap();
        assert_eq!(rows.row(0).unwrap().data, at);
        let over = list(MAX_BULK_ROW_BYTES + 2);
        let (rows, _) = parse(&json!({ "rows": [{ "data": over }] }));
        assert!(rows.check_limits().is_err());
        let over: Map<String, Value> = (0..MAX_BULK_ROW_BYTES / 8)
            .map(|i| (format!("k{i:06}"), json!({})))
            .collect();
        let (rows, _) = parse(&json!({ "rows": [{ "data": over }] }));
        assert!(rows.check_limits().is_err());
    }

    /// 大きさは、ステージングへ送る文字列と同じに数える（エスケープ・桁の多い数・真偽値・非 ASCII の文字）。
    #[test]
    fn row_size_matches_the_serialized_row() {
        for unit in [
            json!("\n"),
            json!("\u{1}"),
            json!("\"\\"),
            json!("名"),
            json!(u64::MAX),
            json!(-1.25e-7),
            json!(false),
            json!(null),
            json!({ "k\n": [] }),
        ] {
            // 上限に届くまで並べ、残りを文字で埋めて上限ちょうどにする。
            let with = |n: usize, pad: usize| json!({ "a": vec![&unit; n], "p": "x".repeat(pad) });
            let n =
                (MAX_BULK_ROW_BYTES - with(0, 0).to_string().len()) / (unit.to_string().len() + 1);
            let pad = MAX_BULK_ROW_BYTES - with(n, 0).to_string().len();
            let at = with(n, pad);
            assert_eq!(at.to_string().len(), MAX_BULK_ROW_BYTES, "{unit}");
            let (rows, _) = parse(&json!({ "rows": [{ "data": at }] }));
            rows.check_limits().unwrap();
            assert_eq!(rows.row(0).unwrap().data, at, "{unit}");
            let (rows, _) = parse(&json!({ "rows": [{ "data": with(n, pad + 1) }] }));
            assert!(rows.check_limits().is_err(), "{unit}");
        }
    }

    /// 同じキーを重ねて書いた行は、残る値だけで大きさを決める。
    #[test]
    fn repeated_keys_count_once() {
        let text = "x".repeat(MAX_BULK_ROW_BYTES - "{\"a\":\"\"}".len());
        let row = |last: &str| {
            let body = format!(
                "{{\"rows\":[{{\"data\":{{\"a\":\"{text}\",\"a\":\"{text}\",\"a\":\"{last}\"}}}}]}}"
            );
            BulkJsonRows::parse(body.into_bytes()).unwrap().0
        };
        for last in ["", text.as_str()] {
            let rows = row(last);
            rows.check_limits().unwrap();
            assert_eq!(rows.row(0).unwrap().data, json!({ "a": last }));
        }
        assert!(row(&format!("{text}x")).check_limits().is_err());
    }

    /// 行の数は上限ちょうどまで読め、1 行超えたら断る。
    #[test]
    fn the_number_of_rows_is_limited() {
        let body = |n: usize| {
            let mut s = String::from("{\"rows\":[");
            s.push_str(&vec!["{\"data\":{}}"; n].join(","));
            s.push_str("]}");
            BulkJsonRows::parse(s.into_bytes()).unwrap().0
        };
        let rows = body(MAX_BULK_ROWS);
        rows.check_limits().unwrap();
        assert_eq!(rows.row(MAX_BULK_ROWS - 1).unwrap().data, json!({}));
        let m = message(body(MAX_BULK_ROWS + 1).check_limits());
        assert!(m.contains("行までです"), "{m}");
    }
}
