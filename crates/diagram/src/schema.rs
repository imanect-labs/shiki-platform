//! AI に渡す JSON Schema を型から作る。
//!
//! utoipa の出力は OpenAPI 向けなので、単体で使える形に直す: 参照を `$defs` へ向け、上限（[`BOUNDS`]）と、
//! 項目の並びの注記 `x-order`（llm-gateway の `structured/order.rs` が読む）を足す。

use std::sync::LazyLock;

use serde_json::{json, Map, Value};
use utoipa::openapi::schema::Schema;
use utoipa::openapi::RefOr;
use utoipa::{PartialSchema, ToSchema};

use crate::limits::BOUNDS;
use crate::model::Diagram;

/// `$defs` を指す参照の頭。
pub(crate) const DEFS: &str = "#/$defs/";
const COMPONENTS: &str = "#/components/schemas/";

/// [`Diagram`] の JSON Schema（`$ref` は中の `$defs` だけを指す）。
pub fn json_schema() -> &'static Value {
    static SCHEMA: LazyLock<Value> = LazyLock::new(build);
    &SCHEMA
}

fn build() -> Value {
    let mut parts: Vec<(String, RefOr<Schema>)> = Vec::new();
    <Diagram as ToSchema>::schemas(&mut parts);
    let defs: Map<String, Value> = parts
        .into_iter()
        .map(|(name, part)| {
            let part = standalone(&name, &part);
            (name, part)
        })
        .collect();
    let mut root = standalone(&Diagram::name(), &Diagram::schema());
    root["$defs"] = Value::Object(defs);
    root
}

/// 型 1 つのスキーマを、単体で使える形に直す。
fn standalone(name: &str, part: &RefOr<Schema>) -> Value {
    // 型から作った固定の値なので失敗しない（失敗すれば空になり、スキーマのテストが落とす）。
    let mut v = serde_json::to_value(part).unwrap_or_default();
    point_to_defs(&mut v);
    for (_, field, max) in BOUNDS.iter().filter(|(owner, ..)| *owner == name) {
        if let Some(prop) = v["properties"].get_mut(*field) {
            let key = if prop["type"] == "array" {
                "maxItems"
            } else {
                "maxLength"
            };
            prop[key] = json!(max);
        }
    }
    // 全項目が必須で、utoipa は `required` を宣言の順に書く。`properties` の側は辞書順で、順を持たない。
    if let Some(order) = v.get("required").cloned() {
        v["x-order"] = order;
    }
    v
}

fn point_to_defs(v: &mut Value) {
    match v {
        Value::Object(map) => {
            for (key, child) in map.iter_mut() {
                match child {
                    Value::String(to) if key == "$ref" => {
                        *to = to.replacen(COMPONENTS, DEFS, 1);
                    }
                    _ => point_to_defs(child),
                }
            }
        }
        Value::Array(xs) => xs.iter_mut().for_each(point_to_defs),
        _ => {}
    }
}
