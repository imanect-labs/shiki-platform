//! 制御ノードの params 契約（ir.md §5・§7.5）。

use serde::{Deserialize, Serialize};
use ts_rs::TS;

use super::ParamsIssue;
use crate::ir::expr::{Condition, ValueExpr};

/// `control.branch` — 条件を評価して `true`/`false` ポートを確定する。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(deny_unknown_fields)]
#[ts(export)]
pub struct BranchParams {
    /// 判定条件（条件木・ir.md §3.3）。
    pub condition: Condition,
}

/// `control.switch` の 1 case（値がリテラル一致したらその port を取る）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(deny_unknown_fields)]
#[ts(export)]
pub struct SwitchCase {
    /// 一致時に取る出力ポート名。
    pub port: String,
    /// 一致判定するリテラル値。
    #[ts(type = "unknown")]
    pub equals: serde_json::Value,
}

/// `control.switch` の case の数の上限（`ai.decide` の選択肢の上限と同じ）。
///
/// 保存時の検証（[`SwitchParams::check_count`]）だけが確かめる。保存済みの定義を開くこと・実行することは妨げない。
pub const MAX_SWITCH_CASES: usize = super::MAX_DECIDE_OPTIONS;

/// `control.switch` — 値を case とリテラル照合し、一致 port（なければ `default`）へ。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(deny_unknown_fields)]
#[ts(export)]
pub struct SwitchParams {
    /// 照合する値。
    pub value: ValueExpr,
    /// case 一覧（上から順に照合）。
    #[serde(default)]
    pub cases: Vec<SwitchCase>,
}

impl SwitchParams {
    /// case の数を、型を読む前の値で確かめる。
    pub(super) fn check_count(raw: &serde_json::Value) -> Result<(), ParamsIssue> {
        let n = raw
            .get("cases")
            .and_then(serde_json::Value::as_array)
            .map_or(0, Vec::len);
        if n > MAX_SWITCH_CASES {
            return Err(ParamsIssue {
                path: "/params/cases".to_string(),
                message: format!(
                    "行き先は {MAX_SWITCH_CASES} 個までにしてください（いま {n} 個）。多いときは、振り分けを 2 段に分けてください。"
                ),
            });
        }
        Ok(())
    }
}

/// `control.join` の待ち合わせモード（ir.md §5）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum JoinMode {
    /// 全ての live 入エッジを待つ（既定・dead は吸収）。
    #[default]
    All,
    /// 最初の 1 本で発火する（敗者の下流は skip）。
    Any,
}

/// `control.join` — 待ち合わせ（発火判定の実行時セマンティクスは engine.md §4）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, TS)]
#[serde(deny_unknown_fields)]
#[ts(export)]
pub struct JoinParams {
    /// 待ち合わせモード（既定 all）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub mode: Option<JoinMode>,
}

/// map 領域内の要素失敗の扱い（engine.md §4.5）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum MapItemError {
    /// 要素失敗で map 全体を失敗させる（既定・map ノードの on_error に従う）。
    #[default]
    FailMap,
    /// 失敗要素を集約結果に `{ error }` として残し継続する。
    Collect,
}

/// `control.map` の要素の数の上限（超えると実行で `fanout_limit_exceeded`・emit_workflow の説明文もこれで言う）。
pub const MAX_MAP_ITEMS: usize = 1_000;

/// `control.map` — 配列要素ごとに領域を動的 fan-out する（engine.md §4.5）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(deny_unknown_fields)]
#[ts(export)]
pub struct MapParams {
    /// 繰り返す配列（$from 参照が典型）。
    pub items: ValueExpr,
    /// 要素の同時実行上限（既定 10・Stage A はワーカー並列数が実効上限）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub max_concurrency: Option<u32>,
    /// 要素失敗の扱い（既定 fail_map）。
    #[serde(default)]
    pub on_item_error: MapItemError,
}

/// `control.wait` の kind（duration / until / event）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum WaitKind {
    /// 相対時間（`duration_sec`）。
    Duration,
    /// 絶対時刻（`until`・RFC3339）。
    Until,
    /// イベント待ち（`source`/`scope`/`filter`/`timeout_sec`/`on_timeout`）。
    Event,
}

/// `control.wait` の timeout 時の扱い。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum WaitTimeout {
    /// step を失敗させる（既定）。
    #[default]
    Fail,
    /// `timeout` ポートへ流して継続する。
    Continue,
}

/// `control.wait` — 時間/イベントを durable に待つ（ir.md §7.5・engine.md §9）。
///
/// kind タグ付き enum は serde の `deny_unknown_fields` と併用できないため、フラット struct
/// ＋ [`check_cross_fields`](Self::check_cross_fields)（kind ごとの必須/禁止）で厳密性を保つ。
/// JSON 表現は仕様（`{ "kind": "event", "source": ..., ... }`）と同一。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(deny_unknown_fields)]
#[ts(export)]
pub struct WaitParams {
    /// 待ち方（duration / until / event）。
    pub kind: WaitKind,
    /// kind=duration: 待つ秒数（非負）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub duration_sec: Option<ValueExpr>,
    /// kind=until: 起床時刻（RFC3339）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub until: Option<ValueExpr>,
    /// kind=event: 待つイベント source（閉集合・トリガと同じ語彙）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(type = "EventSource | null", optional)]
    pub source: Option<String>,
    /// kind=event: scope 束縛（storage.write は `{ "folder": "<uuid>" }`・祖先束縛で照合。データ変更は
    /// `{ "table": "<uuid>", "record"?: 値式 }`・record は停止時に解決する）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(type = "unknown", optional)]
    pub scope: Option<serde_json::Value>,
    /// kind=event: 追加 filter（条件木・fail-closed 評価）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub filter: Option<Condition>,
    /// kind=event: 待ちの上限秒（省略は無期限）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub timeout_sec: Option<ValueExpr>,
    /// kind=event: timeout 時の扱い（既定 fail）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub on_timeout: Option<WaitTimeout>,
}

impl WaitParams {
    /// kind ごとの必須/禁止フィールドを検査する（V1 の厳密性を enum 相当に保つ）。
    pub fn check_cross_fields(&self) -> Result<(), ParamsIssue> {
        let deny = |field: &str| {
            Err(ParamsIssue {
                path: format!("/params/{field}"),
                message: format!("wait({}) では {field} は指定できません", self.kind_str()),
            })
        };
        let require = |field: &str| {
            Err(ParamsIssue {
                path: format!("/params/{field}"),
                message: format!("wait({}) には {field} が必要です", self.kind_str()),
            })
        };
        match self.kind {
            WaitKind::Duration => {
                if self.duration_sec.is_none() {
                    return require("duration_sec");
                }
                for (name, absent) in [
                    ("until", self.until.is_none()),
                    ("source", self.source.is_none()),
                    ("scope", self.scope.is_none()),
                    ("filter", self.filter.is_none()),
                    ("timeout_sec", self.timeout_sec.is_none()),
                    ("on_timeout", self.on_timeout.is_none()),
                ] {
                    if !absent {
                        return deny(name);
                    }
                }
            }
            WaitKind::Until => {
                if self.until.is_none() {
                    return require("until");
                }
                for (name, absent) in [
                    ("duration_sec", self.duration_sec.is_none()),
                    ("source", self.source.is_none()),
                    ("scope", self.scope.is_none()),
                    ("filter", self.filter.is_none()),
                    ("timeout_sec", self.timeout_sec.is_none()),
                    ("on_timeout", self.on_timeout.is_none()),
                ] {
                    if !absent {
                        return deny(name);
                    }
                }
            }
            WaitKind::Event => {
                if self.source.is_none() {
                    return require("source");
                }
                for (name, absent) in [
                    ("duration_sec", self.duration_sec.is_none()),
                    ("until", self.until.is_none()),
                ] {
                    if !absent {
                        return deny(name);
                    }
                }
                // scope はオブジェクト（中身は source ごとに V3 が検査する: storage.write は
                // { "folder": "<uuid>" }・データ変更は { "table": "<uuid>", "record"?: 値式 }・D-49）。
                if let Some(scope) = &self.scope {
                    if !scope.is_object() {
                        return Err(ParamsIssue {
                            path: "/params/scope".to_string(),
                            message: "wait(event) の scope はオブジェクトで指定してください"
                                .to_string(),
                        });
                    }
                }
            }
        }
        Ok(())
    }

    fn kind_str(&self) -> &'static str {
        match self.kind {
            WaitKind::Duration => "duration",
            WaitKind::Until => "until",
            WaitKind::Event => "event",
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::unnecessary_wraps)]

    use super::{WaitKind, WaitParams, MAX_SWITCH_CASES};
    use crate::ir::expr::ValueExpr;
    use crate::ir::params::check_params;
    use crate::vocab::NodeType;
    use serde_json::json;

    /// 全フィールド None の素の WaitParams（各テストで必要分だけ埋める）。
    fn wp(kind: WaitKind) -> WaitParams {
        WaitParams {
            kind,
            duration_sec: None,
            until: None,
            source: None,
            scope: None,
            filter: None,
            timeout_sec: None,
            on_timeout: None,
        }
    }

    fn lit(v: serde_json::Value) -> Option<ValueExpr> {
        Some(ValueExpr::Literal(v))
    }

    /// 行き先は上限ちょうどまで保存でき、1 つ超えたら欄を指して直し方を言う。
    #[test]
    fn switch_cases_are_limited() {
        let params = |n: usize| {
            let cases: Vec<_> = (0..n)
                .map(|i| json!({ "port": format!("p{i}"), "equals": i }))
                .collect();
            json!({ "value": 1, "cases": cases })
        };
        assert!(check_params(NodeType::ControlSwitch, &params(MAX_SWITCH_CASES)).is_ok());
        let e = check_params(NodeType::ControlSwitch, &params(MAX_SWITCH_CASES + 1)).unwrap_err();
        assert_eq!(e.path, "/params/cases");
        assert!(
            e.message
                .contains(&format!("{MAX_SWITCH_CASES} 個までにしてください")),
            "{}",
            e.message
        );
    }

    #[test]
    fn duration_requires_only_duration_sec() {
        let mut p = wp(WaitKind::Duration);
        assert!(p.check_cross_fields().is_err(), "duration_sec 必須");
        p.duration_sec = lit(json!(60));
        assert!(p.check_cross_fields().is_ok());
        // 他 kind のフィールドが混ざると拒否。
        p.until = lit(json!("2030-01-01T00:00:00Z"));
        let e = p.check_cross_fields().unwrap_err();
        assert_eq!(e.path, "/params/until");
    }

    #[test]
    fn until_requires_only_until() {
        let mut p = wp(WaitKind::Until);
        assert!(p.check_cross_fields().is_err(), "until 必須");
        p.until = lit(json!("2030-01-01T00:00:00Z"));
        assert!(p.check_cross_fields().is_ok());
        p.source = Some("file.created".into());
        let e = p.check_cross_fields().unwrap_err();
        assert_eq!(e.path, "/params/source");
    }

    #[test]
    fn event_requires_source_and_rejects_time_fields() {
        let mut p = wp(WaitKind::Event);
        assert!(p.check_cross_fields().is_err(), "source 必須");
        p.source = Some("file.created".into());
        assert!(p.check_cross_fields().is_ok());
        // timeout_sec/on_timeout は event で許容。
        p.timeout_sec = lit(json!(30));
        assert!(p.check_cross_fields().is_ok());
        // duration_sec は event で禁止。
        p.duration_sec = lit(json!(1));
        let e = p.check_cross_fields().unwrap_err();
        assert_eq!(e.path, "/params/duration_sec");
    }

    /// scope はオブジェクト（中身の形は source を見て V3 が検査する・D-49）。
    #[test]
    fn event_scope_must_be_an_object() {
        let mut p = wp(WaitKind::Event);
        p.source = Some("storage.write".into());
        p.scope = Some(json!({ "folder": "11111111-1111-1111-1111-111111111111" }));
        assert!(p.check_cross_fields().is_ok());
        p.scope = Some(json!({ "table": "11111111-1111-1111-1111-111111111111" }));
        assert!(p.check_cross_fields().is_ok());
        p.scope = Some(json!("x"));
        assert!(p.check_cross_fields().is_err());
    }
}
