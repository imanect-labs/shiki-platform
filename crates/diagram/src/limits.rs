//! 上限の単一定義。検査（`check`）とスキーマ（`schema`）の両方がここを読む。
//!
//! 箱の数は、想定する最大の図（40 個）の 1.5 倍。それ以上は 1 枚で線を追えず、AI の出力も長くなって途中で
//! 切れやすい。文字数は Unicode のスカラ値の数（JSON Schema の `maxLength` と同じ数え方）。

/// 箱の数。
pub const MAX_NODES: usize = 60;
/// 線の数。
pub const MAX_EDGES: usize = 120;
/// 枠の数。
pub const MAX_GROUPS: usize = 12;
/// 箱 1 つの属性の数。
pub const MAX_ATTRIBUTES: usize = 8;
/// 箱・線 1 つの根拠の数。
pub const MAX_EVIDENCE: usize = 5;
/// AI が挙げる別名の候補の数。
pub const MAX_ALIAS_CANDIDATES: usize = 60;
/// 箱・線・枠の ID の文字数（`n1` のような短い符号を想定）。
pub const MAX_ID_CHARS: usize = 40;
/// 資料の ID の文字数（呼び出し側が付ける。UUID やパスも入る長さ）。
pub const MAX_SOURCE_ID_CHARS: usize = 200;
/// 箱・枠の名前の文字数。
pub const MAX_NAME_CHARS: usize = 60;
/// 線の上の文の文字数。
pub const MAX_EDGE_TEXT_CHARS: usize = 40;
/// 属性の項目名の文字数。
pub const MAX_ATTRIBUTE_LABEL_CHARS: usize = 30;
/// 属性の値の文字数。
pub const MAX_ATTRIBUTE_VALUE_CHARS: usize = 80;
/// 抜き書きの文字数。
pub const MAX_EXCERPT_CHARS: usize = 400;

/// 入力の JSON 全体のバイト数（読む前に断る）。上の上限をすべて使い切った図でも UTF-8 のままなら収まる。
pub const MAX_INPUT_BYTES: usize = 3 * 1024 * 1024;
/// 1 回に返す誤りの数。残りは件数だけを返す。
pub const MAX_ISSUES: usize = 50;
/// 根拠 1 つに添える位置の数。1 文字の抜き書きが長い資料の全部に当たっても、結果を膨らませない。
pub const MAX_POSITIONS: usize = 1000;
/// 1 回の照合で正規化する資料の文字数の合計。正規化した後の文字で数える（互換文字は 1 文字が十数文字に広がる）。
///
/// 正規化した結果は照合の間だけ持ち、1 文字あたり約 20 バイトなので、保持するのは約 40 MB まで。
pub const MAX_SOURCE_CHARS: usize = 2_000_000;
/// 1 回の照合で走査する文字数の合計（根拠ごとに、その資料の正規化した後の長さを足す）。
/// 40 万字の資料 1 つに、根拠が上限の数（900）あっても収まる。
pub const MAX_SCAN_CHARS: usize = 400_000_000;

/// スキーマへ差し込む上限: （型の名前, 項目, 上限）。配列なら `maxItems`、文字列なら `maxLength` になる。
///
/// utoipa の属性は数値のリテラルしか受けず、定数を書けないので、ここから差し込む。
/// 参照（`from`・`to`・`group` など）は、実在する ID と一致するかを検査するので長さの上限を持たない。
pub(crate) const BOUNDS: [(&str, &str, usize); 17] = [
    ("Diagram", "groups", MAX_GROUPS),
    ("Diagram", "nodes", MAX_NODES),
    ("Diagram", "edges", MAX_EDGES),
    ("Diagram", "alias_candidates", MAX_ALIAS_CANDIDATES),
    ("Group", "id", MAX_ID_CHARS),
    ("Group", "name", MAX_NAME_CHARS),
    ("Node", "id", MAX_ID_CHARS),
    ("Node", "name", MAX_NAME_CHARS),
    ("Node", "attributes", MAX_ATTRIBUTES),
    ("Node", "evidence", MAX_EVIDENCE),
    ("Attribute", "label", MAX_ATTRIBUTE_LABEL_CHARS),
    ("Attribute", "value", MAX_ATTRIBUTE_VALUE_CHARS),
    ("Edge", "id", MAX_ID_CHARS),
    ("Edge", "text", MAX_EDGE_TEXT_CHARS),
    ("Edge", "evidence", MAX_EVIDENCE),
    ("Evidence", "source_id", MAX_SOURCE_ID_CHARS),
    ("Evidence", "excerpt", MAX_EXCERPT_CHARS),
];
