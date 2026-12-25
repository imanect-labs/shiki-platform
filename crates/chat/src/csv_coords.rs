//! csv.query の結果に、度分秒をつなげた整数の座標の列があるとき、10 進度に直した値を添える。
//!
//! 緯度 9 桁（DDMMSSsss）・経度 10 桁（DDDMMSSsss。末尾 3 桁は秒の小数）で位置を持つ公開データがある。そのまま地図に
//! 書くと 1 点も出ない。直す式を SQL で書かせると、モデルは式や全角空白の入った列名を写し間違え、暗算すると値がずれる
//! （実モデルで確かめた）。読んだ行の分はここで直して見せ、平均や絞り込みにはランナーの関数 `dms_to_deg` を案内する。

/// 1 度を表す整数（度の下に 分 2 桁・秒 2 桁・秒の小数 3 桁）。
const DEGREE: i64 = 10_000_000;

/// 列の役割（見出しの語で決める）。値は度の上限。
fn axis(column: &str) -> Option<i64> {
    let c = column.to_lowercase();
    if c.contains("緯度") || c.starts_with("lat") {
        Some(90)
    } else if c.contains("経度") || c.starts_with("lng") || c.starts_with("lon") {
        Some(180)
    } else {
        None
    }
}

/// 度分秒をつなげた整数を 10 進度に直す（`max_deg` 度を超える・分や秒が 60 以上なら `None`）。
/// 規則はランナーの `dms_to_deg` と同じ。
fn degrees(v: i64, max_deg: i64) -> Option<f64> {
    let (deg, min, millis) = (v / DEGREE, v / 100_000 % 100, v % 100_000);
    if v <= 0 || v > max_deg * DEGREE || min >= 60 || millis >= 60_000 {
        return None;
    }
    // 度・分・ミリ秒角はどれも小さい整数なので、f64 で正確に表せる。
    #[allow(clippy::cast_precision_loss)]
    Some(deg as f64 + min as f64 / 60.0 + millis as f64 / 3_600_000.0)
}

fn cell(row: &[Option<String>], idx: usize) -> Option<i64> {
    row.get(idx)?.as_deref()?.trim().parse().ok()
}

/// 結果の中の、度分秒をつなげた緯度・経度の列。
pub(crate) struct PackedDms {
    lat: usize,
    lng: usize,
}

impl PackedDms {
    /// 緯度と経度の両方の列が度分秒なら返す。空と 0 は位置の無い行として飛ばし、ほかに度分秒として読めない値が
    /// 1 つでもあれば（10 進度・別の番号など）度分秒とみなさない。
    pub(crate) fn find(columns: &[String], rows: &[Vec<Option<String>>]) -> Option<Self> {
        let packed = |idx: usize, max_deg: i64| {
            let mut found = false;
            for text in rows.iter().filter_map(|r| r.get(idx)?.as_deref()) {
                match text.trim() {
                    "" | "0" => {}
                    t => match t.parse::<i64>() {
                        Ok(v) if v >= DEGREE && degrees(v, max_deg).is_some() => found = true,
                        _ => return false,
                    },
                }
            }
            found
        };
        let on_axis = |i: usize, max_deg: i64| axis(&columns[i]) == Some(max_deg);
        // 座標の組が複数ある表で別の地点の緯度と経度を組にしないよう、緯度のすぐ後ろの経度（無ければ直前の経度）と組む。
        (0..columns.len())
            .filter(|&i| on_axis(i, 90))
            .find_map(|lat| {
                let lng = (lat + 1..columns.len())
                    .take_while(|&i| !on_axis(i, 90))
                    .find(|&i| on_axis(i, 180))
                    .or_else(|| {
                        (0..lat)
                            .rev()
                            .take_while(|&i| !on_axis(i, 90))
                            .find(|&i| on_axis(i, 180))
                    })?;
                (packed(lat, 90) && packed(lng, 180)).then_some(PackedDms { lat, lng })
            })
    }

    /// 行の位置（10 進度の緯度・経度）。どちらかが空・0 なら `None`。
    fn position(&self, row: &[Option<String>]) -> Option<(f64, f64)> {
        Some((
            degrees(cell(row, self.lat)?, 90)?,
            degrees(cell(row, self.lng)?, 180)?,
        ))
    }

    /// 行の末尾に足す 2 つの値（位置の無い行は空）。
    pub(crate) fn cells(&self, row: &[Option<String>]) -> [String; 2] {
        match self.position(row) {
            Some((lat, lng)) => [format!("{lat:.6}"), format!("{lng:.6}")],
            None => [String::new(), String::new()],
        }
    }

    /// 足した列の見出し。
    pub(crate) const HEADERS: [&'static str; 2] = ["緯度（10進度）", "経度（10進度）"];

    /// 足した列の説明と、位置の無い行の数。
    pub(crate) fn note(&self, columns: &[String], rows: &[Vec<Option<String>>]) -> String {
        let quoted = |i: usize| columns[i].replace('"', "\"\"");
        let missing = rows.iter().filter(|r| self.position(r).is_none()).count();
        format!(
            "座標の注意: 元の緯度・経度は度分秒をつなげた整数なので、10 進度に直した値を末尾の 2 列に足した\
             （結果に足した列で、SQL の列としては使えない。CSV の行を 50 行まで全部見るなら SELECT * FROM data LIMIT 50）。\
             地図にはこの 2 列の値をそのまま写す（元の整数や、自分で計算した値は使わない）。\
             この結果の {} 行のうち、座標が空・0 で位置が分からない行は {missing} 行（地図に出さず、除いた件数を回答に書く）。\
             SQL の中で平均などに使うときは dms_to_deg(\"{}\", 90)・dms_to_deg(\"{}\", 180)（空・0 は NULL）。\n",
            rows.len(),
            quoted(self.lat),
            quoted(self.lng),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::PackedDms;

    type Rows = Vec<Vec<Option<String>>>;

    fn rows(cells: &[[&str; 3]]) -> Rows {
        cells
            .iter()
            .map(|r| {
                r.iter()
                    .map(|c| (!c.is_empty()).then(|| (*c).to_string()))
                    .collect()
            })
            .collect()
    }

    fn columns(names: [&str; 3]) -> Vec<String> {
        names.iter().map(|n| (*n).to_string()).collect()
    }

    #[test]
    fn packed_dms_is_converted_and_rows_without_a_position_are_counted() {
        let cols = columns(["名称", "地点　緯度（北緯）", "地点　経度（東経）"]);
        let data = rows(&[
            ["a", "353000000", "1394536500"],
            ["b", "0", "0"],
            ["c", "", ""],
        ]);
        let dms = PackedDms::find(&cols, &data).expect("度分秒の列を見つける");
        // 35°30'00.000"・139°45'36.500"
        assert_eq!(dms.cells(&data[0]), ["35.500000", "139.760139"]);
        assert_eq!(dms.cells(&data[1]), ["", ""], "0 は位置が無い");
        assert_eq!(dms.cells(&data[2]), ["", ""], "空は位置が無い");
        let note = dms.note(&cols, &data);
        assert!(note.contains("3 行のうち") && note.contains("位置が分からない行は 2 行"));
        assert!(note.contains("dms_to_deg(\"地点　緯度（北緯）\", 90)"));
    }

    #[test]
    fn latitude_is_never_paired_with_another_points_longitude() {
        let cols: Vec<String> = ["出発緯度", "出発経度", "到着緯度", "到着経度"]
            .map(String::from)
            .to_vec();
        let row = |c: [&str; 4]| c.iter().map(|v| Some((*v).to_string())).collect::<Vec<_>>();
        // 出発の経度が読めない表では、到着の組だけを使う。
        let data = vec![
            row(["353000000", "1394536500", "360000000", "1400000000"]),
            row(["353000000", "不明", "360000000", "1400000000"]),
        ];
        let dms = PackedDms::find(&cols, &data).expect("到着の組");
        assert_eq!((dms.lat, dms.lng), (2, 3));
        // 経度が先に並ぶ表も組にする。
        let swapped = columns(["名称", "経度", "緯度"]);
        let data = rows(&[["a", "1394536500", "353000000"]]);
        let dms = PackedDms::find(&swapped, &data).expect("経度が先");
        assert_eq!((dms.lat, dms.lng), (2, 1));
    }

    #[test]
    fn other_values_are_left_alone() {
        let cols = columns(["名称", "緯度", "経度"]);
        // 10 進度・分が 60 以上（度分秒ではない整数）・位置の無い行だけ・片方だけ・90 度を超える緯度。
        for r in [
            ["a", "1394536500", "1394536500"],
            ["a", "900000001", "1394536500"],
            ["a", "35.681236", "139.767125"],
            ["a", "356812360", "1397671250"],
            ["a", "0", ""],
            ["a", "354052000", "139.767"],
        ] {
            assert!(PackedDms::find(&cols, &rows(&[r])).is_none(), "{r:?}");
        }
        // 見出しが緯度・経度でない列の大きな整数。
        let ids = columns(["名称", "管理番号", "電話"]);
        assert!(PackedDms::find(&ids, &rows(&[["a", "354052000", "1394602000"]])).is_none());
    }
}
