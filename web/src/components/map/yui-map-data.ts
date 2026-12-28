// Yui の map（地点・道順）を MapLibre に渡す形へ写す（描画に依存しない純粋な関数）。
import type { MapFigure } from "@imanect/yui";

import { areaBounds, type MapArea } from "@/lib/map-area";

type Position = [number, number];

export type PointFeature = {
  type: "Feature";
  id: number;
  geometry: { type: "Point"; coordinates: Position };
  properties: { n: number; label: string; desc: string };
};

/// 地点（番号は Yui の図・一覧と同じ 1 始まり）。
export function markerFeatures(figure: MapFigure): { type: "FeatureCollection"; features: PointFeature[] } {
  return {
    type: "FeatureCollection",
    features: figure.markers.map((m, i) => ({
      type: "Feature",
      id: i,
      geometry: { type: "Point", coordinates: [m.lng, m.lat] },
      properties: { n: i + 1, label: m.label, desc: m.desc ?? "" },
    })),
  };
}

/// 道順（Yui と同じく、地点を順に直線で結ぶ。名前の分からない地点は飛ばす）。
export function routeFeature(figure: MapFigure): {
  type: "Feature";
  geometry: { type: "LineString"; coordinates: Position[] };
  properties: { mode: string };
} | null {
  if (!figure.route) return null;
  const coords: Position[] = [];
  for (const stop of figure.route.stops) {
    const m = figure.markers.find((mk) => mk.label === stop);
    if (!m) continue;
    // 前の地点から近い側へ結ぶ（日付変更線をまたぐとき、反対側へ世界を一周する線にしない）。
    const prev = coords[coords.length - 1]?.[0] ?? m.lng;
    coords.push([m.lng + 360 * Math.round((prev - m.lng) / 360), m.lat]);
  }
  if (coords.length < 2) return null;
  return {
    type: "Feature",
    geometry: { type: "LineString", coordinates: coords },
    properties: { mode: figure.route.mode ?? "" },
  };
}

/// 最初に見せる範囲。地点が 1 つ（または同じ場所）なら中心とズーム、複数なら全地点を囲む範囲。
export type InitialView =
  | { kind: "center"; center: Position; zoom: number }
  | { kind: "bounds"; bounds: [Position, Position]; maxZoom: number };

/// `area`（質問で選んだ範囲）があれば、円の全体も入れる。
export function initialView(figure: MapFigure, area: MapArea | null = null): InitialView {
  const circle = area ? areaBounds(area) : [];
  const raw = [...figure.markers.map((m) => m.lng), ...circle.map((c) => c[0])];
  // 日付変更線をまたぐ方が狭ければ、西経を 360 度ずらして囲む（太平洋の両岸の図が世界全体にならないように）。
  const shifted = raw.map((x) => (x < 0 ? x + 360 : x));
  const span = (xs: number[]) => Math.max(...xs) - Math.min(...xs);
  const lngs = span(shifted) < span(raw) ? shifted : raw;
  const lats = [...figure.markers.map((m) => m.lat), ...circle.map((c) => c[1])];
  const sw: Position = [Math.min(...lngs), Math.min(...lats)];
  const ne: Position = [Math.max(...lngs), Math.max(...lats)];
  // Yui の zoom（1〜20）は寄りすぎ防止の上限として使う。
  const zoom = Math.min(Math.max(figure.zoom ?? 15, 1), 18);
  if (ne[0] - sw[0] < 1e-6 && ne[1] - sw[1] < 1e-6) {
    return { kind: "center", center: sw, zoom };
  }
  return { kind: "bounds", bounds: [sw, ne], maxZoom: Math.min(figure.zoom ?? 16, 17) };
}
