import type { Page, Route } from "@playwright/test";

/// 背景地図の API（/api/map/*）の差し替え。地図データは中身の無い最小の PMTiles（タイル 0 枚）をその場で組み、
/// 範囲指定どおりに切り出して返す（配信の形を本物と同じにする）。

const ATTRIBUTION = [
  { text: "© OpenStreetMap contributors", url: "https://www.openstreetmap.org/copyright" },
  { text: "© OpenMapTiles", url: "https://openmaptiles.org/" },
];

/// 最小の PMTiles v3（ルートディレクトリ 0 件・メタデータ `{}`・圧縮なし）。
function emptyPmtiles(): Buffer {
  const HEADER = 127;
  const rootDir = Buffer.from([0]); // 項目数 0（varint）
  const metadata = Buffer.from("{}");
  const h = Buffer.alloc(HEADER);
  h.write("PMTiles", 0, "ascii");
  h.writeUInt8(3, 7);
  const u64 = (v: number, at: number) => h.writeBigUInt64LE(BigInt(v), at);
  u64(HEADER, 8); // root dir offset
  u64(rootDir.length, 16);
  u64(HEADER + rootDir.length, 24); // metadata offset
  u64(metadata.length, 32);
  u64(HEADER + rootDir.length + metadata.length, 40); // leaf dirs
  u64(0, 48);
  u64(HEADER + rootDir.length + metadata.length, 56); // tile data
  u64(0, 64);
  u64(0, 72); // addressed tiles
  u64(0, 80); // tile entries
  u64(0, 88); // tile contents
  h.writeUInt8(1, 96); // clustered
  h.writeUInt8(1, 97); // internal compression: none
  h.writeUInt8(1, 98); // tile compression: none
  h.writeUInt8(1, 99); // tile type: mvt
  h.writeUInt8(0, 100); // min zoom
  h.writeUInt8(14, 101); // max zoom
  const i32 = (v: number, at: number) => h.writeInt32LE(Math.round(v * 1e7), at);
  i32(-180, 102);
  i32(-85, 106);
  i32(180, 110);
  i32(85, 114);
  h.writeUInt8(0, 118);
  i32(0, 119);
  i32(0, 123);
  return Buffer.concat([h, rootDir, metadata]);
}

const ARCHIVE = emptyPmtiles();

async function serveArchive(route: Route) {
  const m = /bytes=(\d+)-(\d+)/.exec(route.request().headers()["range"] ?? "");
  if (!m) return route.fulfill({ status: 416, headers: { "content-range": `bytes */${ARCHIVE.length}` } });
  const start = Number(m[1]);
  const end = Math.min(Number(m[2]), ARCHIVE.length - 1);
  return route.fulfill({
    status: 206,
    headers: {
      "content-type": "application/vnd.pmtiles",
      "content-range": `bytes ${start}-${end}/${ARCHIVE.length}`,
      "accept-ranges": "bytes",
      etag: '"test-archive"',
    },
    body: ARCHIVE.subarray(start, end + 1),
  });
}

/// 外へ接続し得るもの（glyphs・sprite・自分以外を指すソースとそのレイヤ）。web が読む前に取り除くこと。
const EXTERNAL_PARTS = {
  glyphs: "https://glyphs.invalid/{fontstack}/{range}.pbf",
  sprite: "https://sprites.invalid/sprite",
  sources: { outside: { type: "vector", url: "pmtiles://https://tiles.invalid/x.pmtiles" } },
  layers: [{ id: "outside", type: "line", source: "outside", "source-layer": "roads" }],
};

export async function mockMapApi(page: Page, available: boolean, withExternal = false) {
  await page.route("**/api/map/config", (route) =>
    route.fulfill({
      json: { available, style_url: available ? "/map/style.json" : null, attribution: ATTRIBUTION },
    }),
  );
  await page.route("**/api/map/style.json*", (route) =>
    route.fulfill({
      json: {
        version: 8,
        ...(withExternal ? { glyphs: EXTERNAL_PARTS.glyphs, sprite: EXTERNAL_PARTS.sprite } : {}),
        sources: {
          // 外部の URL を混ぜる回は、正しいソースの tiles にも入れる（MapLibre は url より tiles を優先する）。
          openmaptiles: {
            type: "vector",
            url: "pmtiles:///map/basemap.pmtiles",
            ...(withExternal ? { tiles: ["https://tiles.invalid/{z}/{x}/{y}.pbf"] } : {}),
          },
          ...(withExternal ? EXTERNAL_PARTS.sources : {}),
        },
        layers: [
          { id: "background", type: "background", paint: { "background-color": "#efece6" } },
          { id: "water", type: "fill", source: "openmaptiles", "source-layer": "water", paint: { "fill-color": "#bcd5e6" } },
          ...(withExternal ? EXTERNAL_PARTS.layers : []),
        ],
      },
    }),
  );
  await page.route("**/api/map/basemap.pmtiles", serveArchive);
}
