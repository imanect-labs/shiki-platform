//! 緯度・経度の列を持つ表を、点からの距離で絞るための SQL の関数。
//!
//! 球面の距離の式は長く、AI や利用者が毎回書くと間違えやすいので、[`define`] が DuckDB のマクロとして足す。
//! 計算は表の中の値だけで行い、外部のデータ（地図・住所）も拡張（spatial）も使わない。

use duckdb::Connection;

/// `distance_m(緯度1, 経度1, 緯度2, 経度2)`: 2 点の距離（メートル・地球を平均半径の球とみなす）。
///
/// 緯度・経度として読めない値（空・0・数でない値・真偽値・範囲の外）があれば NULL（`<=` の条件に入らない）。
/// 読める値の決まりは csv.query の説明の座標の例と同じ（文字にしてから数にする）。球とみなす差は 0.5% 以内。
const DEFINE: &str = "\
CREATE MACRO shiki_degrees(v, lim) AS (
    CASE WHEN abs(TRY_CAST(CAST(v AS VARCHAR) AS DOUBLE)) <= lim
          AND TRY_CAST(CAST(v AS VARCHAR) AS DOUBLE) <> 0
         THEN TRY_CAST(CAST(v AS VARCHAR) AS DOUBLE) END
);
CREATE MACRO distance_m(lat1, lng1, lat2, lng2) AS (
    2 * 6371008.8 * asin(least(1.0, sqrt(
        pow(sin(radians(shiki_degrees(lat2, 90) - shiki_degrees(lat1, 90)) / 2), 2)
        + cos(radians(shiki_degrees(lat1, 90))) * cos(radians(shiki_degrees(lat2, 90)))
          * pow(sin(radians(shiki_degrees(lng2, 180) - shiki_degrees(lng1, 180)) / 2), 2)
    )))
);";

/// 関数を足す。
pub fn define(conn: &Connection) -> Result<(), String> {
    conn.execute_batch(DEFINE)
        .map_err(|e| format!("集計の関数の準備に失敗: {e}"))
}
