//! JSON を値の木に読む。同じ項目の重複を、黙って上書きせずに場所つきの誤りにする。

use std::fmt;

use serde::de::{DeserializeSeed, Deserializer, MapAccess, SeqAccess, Visitor};
use serde_json::{Map, Number, Value};

use crate::issue::{Found, IssueKind};
use crate::text::{is_id, shortened};

/// 値の木に読む。重複した項目は `found` に足す（木には後の値が残る）。
pub(crate) fn read(json: &str, found: &mut Found) -> Result<Value, serde_json::Error> {
    let mut path = String::new();
    let mut de = serde_json::Deserializer::from_str(json);
    let value = Reader {
        path: &mut path,
        found,
    }
    .deserialize(&mut de)?;
    de.end()?;
    Ok(value)
}

/// 道筋に項目を足す。符号でない項目名は `["…"]` で囲み、名前の中の `.` や `[` を道筋の区切りと見分ける。
pub(crate) fn join(path: &str, key: &str) -> String {
    if !is_id(key) {
        format!("{path}[{}]", Value::from(shortened(key)))
    } else if path.is_empty() {
        shortened(key)
    } else {
        format!("{path}.{}", shortened(key))
    }
}

struct Reader<'a> {
    /// 今の道筋。中へ入る間だけ延ばす。
    path: &'a mut String,
    found: &'a mut Found,
}

impl Reader<'_> {
    /// 中の値を読むために、同じ道筋と入れ物を貸す。
    fn inner(&mut self) -> Reader<'_> {
        Reader {
            path: self.path,
            found: self.found,
        }
    }
}

impl<'de> DeserializeSeed<'de> for Reader<'_> {
    type Value = Value;

    fn deserialize<D: Deserializer<'de>>(self, de: D) -> Result<Value, D::Error> {
        de.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for Reader<'_> {
    type Value = Value;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("JSON の値")
    }

    fn visit_unit<E>(self) -> Result<Value, E> {
        Ok(Value::Null)
    }

    fn visit_bool<E>(self, v: bool) -> Result<Value, E> {
        Ok(Value::Bool(v))
    }

    fn visit_i64<E>(self, v: i64) -> Result<Value, E> {
        Ok(Value::from(v))
    }

    fn visit_u64<E>(self, v: u64) -> Result<Value, E> {
        Ok(Value::from(v))
    }

    fn visit_f64<E>(self, v: f64) -> Result<Value, E> {
        Ok(Number::from_f64(v).map_or(Value::Null, Value::Number))
    }

    fn visit_str<E>(self, v: &str) -> Result<Value, E> {
        Ok(Value::from(v))
    }

    fn visit_string<E>(self, v: String) -> Result<Value, E> {
        Ok(Value::from(v))
    }

    fn visit_seq<A: SeqAccess<'de>>(mut self, mut seq: A) -> Result<Value, A::Error> {
        let base = self.path.len();
        let mut items = Vec::new();
        loop {
            self.path.push('[');
            self.path.push_str(&items.len().to_string());
            self.path.push(']');
            let item = seq.next_element_seed(self.inner())?;
            self.path.truncate(base);
            match item {
                Some(item) => items.push(item),
                None => return Ok(Value::Array(items)),
            }
        }
    }

    fn visit_map<A: MapAccess<'de>>(mut self, mut entries: A) -> Result<Value, A::Error> {
        let base = self.path.len();
        let mut map = Map::new();
        while let Some(key) = entries.next_key::<String>()? {
            *self.path = join(self.path, &key);
            if map.contains_key(&key) {
                self.found.push(
                    IssueKind::DuplicateField,
                    self.path.clone(),
                    None,
                    "同じ項目が 2 回以上ある",
                    "1 つだけ残す",
                );
            }
            let value = entries.next_value_seed(self.inner())?;
            self.path.truncate(base);
            map.insert(key, value);
        }
        Ok(Value::Object(map))
    }
}
