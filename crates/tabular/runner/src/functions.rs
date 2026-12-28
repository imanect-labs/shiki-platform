//! 利用者の SQL で使える、DuckDB に無い関数（式だけのマクロ・ファイルも設定も触らない）。
//!
//! `distance_m(緯度1, 経度1, 緯度2, 経度2)`: 10 進の緯度・経度 2 点の距離（メートル）。「この地点から 500 m 以内」を
//! `WHERE distance_m("緯度", "経度", 35.681236, 139.767125) <= 500` と書けるようにする。式をモデルや利用者に
//! 書かせると、度とラジアンの取り違えなどの誤りが件数の誤りになるため、1 か所に持つ。
//!
//! - 地球を球（平均半径 6,371,008.8 m）とみなす半正矢の式。楕円体の測地線との差は約 0.6% まで（500 m で約 3 m）。
//! - 緯度・経度として読めない値（空・数でない文字・範囲の外）は NULL を返す（`<=` の条件を満たさず、範囲に数えない）。
//!   文字にしてから数にする（真偽の true を 1 度と読まない）。
//! - web が地図に描く円（`web/src/lib/map-area.ts`）も同じ半径の球で計算する。

use duckdb::Connection;

/// 地球の平均半径（メートル・IUGG）。
const EARTH_RADIUS_M: f64 = 6_371_008.8;

/// 引数を、`limit` 以内の度の数にする式（読めない値・範囲の外は NULL）。
fn degrees(arg: &str, limit: u32) -> String {
    let n = format!("TRY_CAST(CAST({arg} AS VARCHAR) AS DOUBLE)");
    format!("(CASE WHEN {n} BETWEEN -{limit} AND {limit} THEN {n} END)")
}

/// 関数を足す（表を読み込み、外部アクセスを封じた後に呼ぶ）。
pub fn define(conn: &Connection) -> Result<(), String> {
    let (lat1, lng1) = (degrees("lat1", 90), degrees("lng1", 180));
    let (lat2, lng2) = (degrees("lat2", 90), degrees("lng2", 180));
    let h = format!(
        "(pow(sin(radians({lat2} - {lat1}) / 2), 2) \
         + cos(radians({lat1})) * cos(radians({lat2})) * pow(sin(radians({lng2} - {lng1}) / 2), 2))"
    );
    // 丸めの誤差で h が 1 をわずかに超えても失敗しない形にする（least(1, h) は NULL を 1 にするので使わない）。
    conn.execute_batch(&format!(
        "CREATE MACRO distance_m(lat1, lng1, lat2, lng2) AS \
         2 * {EARTH_RADIUS_M} * atan2(sqrt({h}), sqrt(abs(1 - {h})))"
    ))
    .map_err(|e| format!("関数の用意に失敗: {e}"))
}
