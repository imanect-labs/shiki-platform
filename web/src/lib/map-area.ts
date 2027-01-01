// 地図で選ぶ範囲（中心と半径）と、入力欄に入れる決まった形の文。
//
// 範囲は利用者の発話の文字だけで持ち回る（専用の欄・保存先を作らない）。AI はこの文を読んで絞り込み、画面は
// 直前の発話からこの文を読み直して、答えの地図に円を重ねる（円をモデルに書かせない＝利用者が選んだ範囲そのもの。集計の条件は AI がこの文から書く）。
// 形を変えるときは、AI への説明（crates/chat の yui_guide.md「【地図の範囲】」）も合わせる。

export type MapArea = { lat: number; lng: number; radius: number };

/// 半径の下限と上限（メートル）。
export const MIN_RADIUS_M = 10;
export const MAX_RADIUS_M = 100_000;
export const DEFAULT_RADIUS_M = 500;
export const RADIUS_PRESETS_M = [100, 300, 500, 1000, 3000] as const;

/// 地球の平均半径（メートル）。集計の関数 distance_m（crates/tabular/runner の functions.rs）と同じ値にする。
const EARTH_RADIUS_M = 6_371_008.8;

/// 中心を 6 桁（約 0.1 m）に丸める。描く円と文に書く中心を同じ値にするため、選んだ時点で丸める。
export function mapArea(lat: number, lng: number, radius: number): MapArea {
  const r6 = (v: number) => Math.round(v * 1e6) / 1e6;
  // 地図を横に回して選ぶと経度が ±180 を超えるので、範囲に戻す。
  const wrapped = ((((lng + 180) % 360) + 360) % 360) - 180;
  return { lat: r6(lat), lng: r6(wrapped), radius };
}

/// 使える半径か（整数のメートル）。
export function validRadius(v: number): boolean {
  return Number.isInteger(v) && v >= MIN_RADIUS_M && v <= MAX_RADIUS_M;
}

/// 範囲を表す 1 行。
export function areaLine(a: MapArea): string {
  return `【地図の範囲】中心 ${a.lat.toFixed(6)}, ${a.lng.toFixed(6)}・半径 ${a.radius} m`;
}

const AREA_LINE = /【地図の範囲】中心 (-?\d{1,2}(?:\.\d+)?), (-?\d{1,3}(?:\.\d+)?)・半径 (\d{1,6}) m/;

/// 文の中の範囲（無い・値が範囲の外なら null）。複数あれば最初のもの。
export function parseArea(text: string): MapArea | null {
  const m = AREA_LINE.exec(text);
  if (!m) return null;
  const [lat, lng, radius] = [Number(m[1]), Number(m[2]), Number(m[3])];
  if (Math.abs(lat) > 90 || Math.abs(lng) > 180 || !validRadius(radius)) return null;
  return { lat, lng, radius };
}

/// 入力欄の書きかけに範囲を入れる。空なら範囲と件数を聞く文、範囲が既にあれば差し替え、ほかは末尾に足す
/// （書きかけの質問は消さない）。
export function withArea(draft: string, a: MapArea): string {
  const line = areaLine(a);
  if (!draft.trim()) return `${line}\n\nこの範囲の中の件数と内訳を教えてください。`;
  if (AREA_LINE.test(draft)) return draft.replace(AREA_LINE, line);
  return `${draft.replace(/\s+$/, "")}\n\n${line}`;
}

/// 「500 m」「1.5 km」の表記。
export function radiusLabel(m: number): string {
  return m >= 1000 ? `${(m / 1000).toLocaleString("ja-JP")} km` : `${m} m`;
}

type Position = [number, number];

/// 中心から半径の距離にある点を結んだ輪（球の上で計算するので、緯度によらず実際の距離になる）。
export function areaRing(a: MapArea, steps = 96): Position[] {
  const rad = Math.PI / 180;
  const d = a.radius / EARTH_RADIUS_M;
  const lat1 = a.lat * rad;
  const ring: Position[] = [];
  for (let i = 0; i <= steps; i++) {
    const bearing = ((i % steps) / steps) * 2 * Math.PI;
    const lat2 = Math.asin(Math.sin(lat1) * Math.cos(d) + Math.cos(lat1) * Math.sin(d) * Math.cos(bearing));
    const dLng = Math.atan2(
      Math.sin(bearing) * Math.sin(d) * Math.cos(lat1),
      Math.cos(d) - Math.sin(lat1) * Math.sin(lat2),
    );
    ring.push([a.lng + dLng / rad, lat2 / rad]);
  }
  return ring;
}

/// 円を囲む範囲（南西・北東）。
export function areaBounds(a: MapArea): [Position, Position] {
  const ring = areaRing(a);
  const lngs = ring.map((p) => p[0]);
  const lats = ring.map((p) => p[1]);
  return [
    [Math.min(...lngs), Math.min(...lats)],
    [Math.max(...lngs), Math.max(...lats)],
  ];
}

/// MapLibre に渡す形（円の面と中心の点・範囲が無ければ空）。
export function areaFeatures(a: MapArea | null) {
  return {
    type: "FeatureCollection" as const,
    features: a
      ? [
          { type: "Feature" as const, geometry: { type: "Polygon" as const, coordinates: [areaRing(a)] }, properties: {} },
          { type: "Feature" as const, geometry: { type: "Point" as const, coordinates: [a.lng, a.lat] }, properties: {} },
        ]
      : [],
  };
}
