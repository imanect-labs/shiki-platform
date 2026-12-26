//! JSON を読み、形の誤りを全部集める。
//!
//! serde は最初の 1 件で止まるうえ、並び順の配列で書いたオブジェクトのように、スキーマに無い書き方も読む。
//! そこで、読めたかどうかに関わらずスキーマ（[`json_schema`]）と見比べて誤りを挙げる。
//! スキーマは型から作っているので、必須の項目・使える項目・種類の一覧をここに書き写さない。

use std::collections::BTreeSet;

use serde_json::Value;

use crate::issue::{Found, IssueKind, Issues};
use crate::json::Json;
use crate::model::Diagram;
use crate::schema::{json_schema, DEFS};
use crate::text::{clean, is_id, shortened, shown};

/// `json` を型として読む。形の誤りがあれば全部返す（必ず 1 件以上）。
pub(crate) fn read(json: &str) -> Result<Diagram, Issues> {
    let mut found = Found::default();
    let value = match serde_json::from_str::<Json>(json) {
        Ok(value) => value,
        Err(e) => {
            let fix = if e.is_eof() {
                "途中で切れている。最後まで書いた JSON にする（長すぎるなら箱と線を減らす）"
            } else {
                "JSON だけを、文法どおりに書く（前後に説明や ``` を付けない）"
            };
            found.push(
                IssueKind::Unreadable,
                whole(),
                None,
                unreadable(json, &e),
                fix,
            );
            return Err(found.into_issues());
        }
    };
    let root = json_schema();
    Walk {
        root,
        found: &mut found,
    }
    .value(root, &value, "", None);
    if !found.is_empty() {
        return Err(found.into_issues());
    }
    // スキーマに合い、重複も無ければ必ず型として読める（テストが確かめる）。万一読めなくても、誤りとして返す。
    serde_json::from_str(json).map_err(|e| {
        let problem = format!("形を読めない: {}", shortened(&e.to_string()));
        found.push(
            IssueKind::Unreadable,
            whole(),
            None,
            problem,
            "スキーマの形に合わせる",
        );
        found.into_issues()
    })
}

/// 全体を指す場所。
pub(crate) fn whole() -> String {
    "（全体）".to_owned()
}

fn unreadable(json: &str, e: &serde_json::Error) -> String {
    // serde_json の列はバイトの数なので、文字の数に直す。
    let line = json
        .split('\n')
        .nth(e.line().saturating_sub(1))
        .unwrap_or_default();
    let column = line
        .char_indices()
        .take_while(|(at, _)| *at < e.column())
        .count();
    format!(
        "JSON を読めない（{} 行 {column} 文字目あたり）: {}",
        e.line(),
        // 末尾の「at line … column …」はバイトの列なので落とす。
        shortened(e.to_string().split(" at line ").next().unwrap_or_default())
    )
}

struct Walk<'a> {
    root: &'a Value,
    found: &'a mut Found,
}

impl<'a> Walk<'a> {
    fn value(&mut self, schema: &'a Value, value: &Json, path: &str, id: Option<&str>) {
        let schema = self.resolve(schema);
        if !type_names(schema).any(|t| t == type_name(value)) {
            let expected: Vec<&str> = type_names(schema).map(type_label).collect();
            self.push(
                IssueKind::WrongType,
                path,
                id,
                format!("値が{}になっている", type_label(type_name(value))),
                format!("{}を書く", expected.join("か")),
            );
            return;
        }
        match value {
            Json::Object(entries) => self.object(schema, entries, path, id),
            Json::Array(items) => {
                for (i, item) in items.iter().enumerate() {
                    self.value(&schema["items"], item, &format!("{path}[{i}]"), id);
                }
            }
            Json::String(s) => {
                if let Some(codes) = schema["enum"].as_array() {
                    if !codes.iter().any(|c| c == s) {
                        self.push(
                            IssueKind::UnknownValue,
                            path,
                            id,
                            if clean(s) == *s {
                                format!("{}という種類は無い", shown(s))
                            } else {
                                format!("{}に余分な空白か見えない文字がある", shown(s))
                            },
                            format!("次のどれかにする: {}", listed(codes.iter())),
                        );
                    }
                }
            }
            _ => {}
        }
    }

    fn object(
        &mut self,
        schema: &'a Value,
        entries: &[(String, Json)],
        path: &str,
        id: Option<&str>,
    ) {
        // 根拠などに紛れた「使えない項目」の id は、箱・線・枠の ID ではない。
        let own = schema["properties"].get("id").and_then(|_| {
            let mut ids = entries.iter().filter(|(k, _)| k == "id");
            ids.find_map(|(_, v)| v.as_str())
        });
        let id = own.or(id);
        let order = schema["required"].as_array().map_or(&[][..], Vec::as_slice);
        for key in order.iter().filter_map(Value::as_str) {
            let prop = &schema["properties"][key];
            let at = join(path, key);
            // 重複しているときは、どれを残すか分からないので、どの値の誤りも挙げる。
            let mut times = 0;
            for (_, value) in entries.iter().filter(|(k, _)| k == key) {
                self.value(prop, value, &at, id);
                times += 1;
            }
            if times > 1 {
                self.push(
                    IssueKind::DuplicateField,
                    &at,
                    id,
                    format!("同じ項目が {times} 回ある"),
                    "1 つだけ残す".to_owned(),
                );
            }
            if times > 0 {
                continue;
            }
            let types: Vec<&str> = type_names(self.resolve(prop)).collect();
            let fix = if types.contains(&"array") {
                "項目を足す（無ければ空の配列 [] を書く）"
            } else if types.contains(&"null") {
                "項目を足す（無ければ null を書く）"
            } else {
                "項目を足す"
            };
            self.push(
                IssueKind::MissingField,
                &at,
                id,
                "項目が無い".to_owned(),
                fix.to_owned(),
            );
        }
        // 使えない項目は消すだけなので、何度あっても 1 件にまとめ、中は見ない。
        let mut seen: BTreeSet<&str> = order.iter().filter_map(Value::as_str).collect();
        for (key, _) in entries.iter().filter(|(k, _)| seen.insert(k)) {
            self.push(
                IssueKind::UnknownField,
                &join(path, key),
                id,
                "使えない項目がある".to_owned(),
                format!("この項目を消す（使えるのは {}）", listed(order.iter())),
            );
        }
    }

    fn resolve(&self, schema: &'a Value) -> &'a Value {
        schema["$ref"]
            .as_str()
            .and_then(|r| r.strip_prefix(DEFS))
            .map_or(schema, |name| &self.root["$defs"][name])
    }

    fn push(
        &mut self,
        kind: IssueKind,
        path: &str,
        id: Option<&str>,
        problem: String,
        fix: String,
    ) {
        let path = if path.is_empty() {
            whole()
        } else {
            path.to_owned()
        };
        self.found.push(kind, path, id, problem, fix);
    }
}

/// 道筋に項目を足す。符号でない項目名は `["…"]` で囲み、名前の中の `.` や `[` を道筋の区切りと見分ける。
fn join(path: &str, key: &str) -> String {
    if !is_id(key) {
        format!("{path}[{}]", Value::from(shortened(key)))
    } else if path.is_empty() {
        shortened(key)
    } else {
        format!("{path}.{}", shortened(key))
    }
}

fn listed<'v>(names: impl Iterator<Item = &'v Value>) -> String {
    let names: Vec<&str> = names.filter_map(Value::as_str).collect();
    names.join("・")
}

fn type_names(schema: &Value) -> impl Iterator<Item = &str> {
    let types = &schema["type"];
    types
        .as_array()
        .map_or(std::slice::from_ref(types), Vec::as_slice)
        .iter()
        .filter_map(Value::as_str)
}

fn type_name(value: &Json) -> &'static str {
    match value {
        Json::Null => "null",
        Json::Bool => "boolean",
        Json::Number => "number",
        Json::String(_) => "string",
        Json::Array(_) => "array",
        Json::Object(_) => "object",
    }
}

fn type_label(name: &str) -> &str {
    match name {
        "boolean" => "真偽値",
        "number" => "数値",
        "string" => "文字列",
        "array" => "配列",
        "object" => "オブジェクト",
        other => other,
    }
}
