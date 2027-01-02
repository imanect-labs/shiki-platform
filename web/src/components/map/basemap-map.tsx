// Yui の map に背景地図を重ねて描く部品（YuiFigure の renderMap に渡す・design.md §4.7）。
//
// - 背景地図は shiki-server が配る PMTiles から読む。ブラウザは shiki 以外へ接続しない
//   （スタイルは glyphs・sprite を持たず、文字は端末のフォントで描く）。
// - 地点は点と名前の札（map-markers.ts）、道順は Yui と同じく地点を直線で結ぶ。
// - 地点の一覧は、会話・ノートの中では地図の下端に重ねたカードの列（map-list.tsx）、全画面では地図に浮かべたパネル（map-panel.tsx）。
// - 画面に近づいてから地図を作り、画面から十分離れたら破棄する（WebGL の文脈を溜めない）。
// - ページのスクロールを奪わない（Ctrl/⌘＋スクロール・2 本指で操作。全画面では通常操作）。
// - 会話の中では、中心と半径で範囲を選んで聞ける（map-area-bar.tsx）。答えの地図には、直前の質問で選んだ円を重ねる。
// - 地図データが無い・読み込めない・WebGL が使えないときは Yui の背景なしの図に戻す。
"use client";

import * as React from "react";
import { useTheme } from "next-themes";
import { CircleDotDashed, Loader2, Maximize2, Minimize2, Minus, PanelLeftOpen, Plus, Scan } from "lucide-react";
import type { MapFigure } from "@imanect/yui";
import { YuiFigure } from "@imanect/yui/react";
import type { GeoJSONSource, Map as MlMap } from "maplibre-gl";
import "maplibre-gl/dist/maplibre-gl.css";

import { loadBasemapConfig, loadBasemapStyle, peekBasemapConfig, type BasemapConfig } from "@/lib/basemap";
import { areaBounds, areaFeatures, DEFAULT_RADIUS_M, mapArea, radiusLabel, type MapArea } from "@/lib/map-area";
import { cn } from "@/lib/utils";
import { MapAreaBar } from "./map-area-bar";
import { AskedAreaContext, MapAskContext } from "./map-area-context";
import { MapCardCarousel } from "./map-list";
import { MapPanel } from "./map-panel";
import { createFigureMarkers, type FigureMarkers, type Insets } from "./map-markers";
import { initialView, routeFeature } from "./yui-map-data";

/// ピン・名前・道順の色。背景地図（青い水域・緑の森・淡い道路）のどれとも紛れない朱色にし、
/// 名前は濃い文字に太い縁取りを付けて道路の上でも読めるようにする。
const COLORS = {
  light: { pin: "#d4442e", route: "#d4442e", area: "#2563eb", ink: "#1c1917", halo: "#ffffff" },
  dark: { pin: "#f06a52", route: "#f06a52", area: "#7aa7ff", ink: "#f5f5f4", halo: "#141414" },
} as const;

/// 文字は端末のフォントで描く（Yui の図と同じ並び）。
const FONT_FAMILY =
  '"Hiragino Sans", "Hiragino Kaku Gothic ProN", "Noto Sans JP", "Noto Sans CJK JP", "Yu Gothic", Meiryo, sans-serif';

/// 全地点を収めるときの余白（地点のまわりに出す札の大きさと、左上の件数・右上の操作ボタンの分）。
const FIT_PADDING = { top: 80, bottom: 44, left: 96, right: 104 };
/// 全画面で下からパネルを出すとき、その上に置く出典の行の高さ。
const ATTRIBUTION_H = 20;
/// 地図の下端に重ねたカードの列の高さ（測る前の見込み）。
const OVERLAY_GUESS = 128;

/// これより地点の多い図は、ピンを小さくし、地図を縦に広げる。
const DENSE_MARKERS = 20;

/// 地図を作り始める距離（画面の外側）と、破棄するまでの猶予。
const LOAD_MARGIN = "300px 0px";
const DISPOSE_DELAY_MS = 2000;
/// これだけ待っても地図が出なければ背景なしの図に戻す。
const LOAD_TIMEOUT_MS = 20_000;
/// 地図データの最初の取得（ヘッダ）を待つ長さ。ページの中の地図が結果を分け合うので、応答しない要求を残さない。
const HEADER_TIMEOUT_MS = 10_000;

/// 選んだ円の半径が画面でこれより小さければ、見える大きさまで寄る。
const MIN_AREA_PX = 28;

/// 画面に出ている側の経度（日付変更線をまたぐ表示では、元の経度と 360 度ずれる）。
const nearLng = (m: MlMap, lng: number) => lng + 360 * Math.round((m.getCenter().lng - lng) / 360);

type Phase = "checking" | "fallback" | "idle" | "loading" | "ready";

let protocolReady: Promise<{ add: (url: string) => void; drop: (url: string) => void }> | null = null;

/// pmtiles:// を MapLibre に登録する（ページ内で 1 回）。
function pmtilesProtocol(maplibre: typeof import("maplibre-gl")) {
  if (!protocolReady) {
    protocolReady = import("pmtiles").then(({ FetchSource, PMTiles, Protocol }) => {
      // pmtiles はヘッダの取得に中止の合図を渡さない（タイルの取得には渡す）ので、期限を足す。
      class TimedSource extends FetchSource {
        getBytes(offset: number, length: number, signal?: AbortSignal, etag?: string) {
          return super.getBytes(offset, length, signal ?? AbortSignal.timeout(HEADER_TIMEOUT_MS), etag);
        }
      }
      const protocol = new Protocol();
      maplibre.addProtocol("pmtiles", protocol.tile);
      return {
        add: (url: string) => {
          if (protocol.get(url)) return;
          const archive = new PMTiles(new TimedSource(url));
          protocol.add(archive);
          // 待っていた地図が先に破棄されていても、失敗した結果を残さない（次の地図で取り直す）。
          archive.getHeader().catch(() => {
            if (protocol.tiles.get(url) === archive) protocol.tiles.delete(url);
          });
        },
        // 読み込みに失敗した地図データは捨てる（pmtiles は失敗したヘッダの読み込みを覚えたままにするので、
        // 使い回すと一時的な失敗のあと再読み込みするまで背景地図が出なくなる）。
        drop: (url: string) => {
          protocol.tiles.delete(url);
        },
      };
    });
    // 部品の取得に失敗したら覚えておかない（次の地図で取り直す）。
    protocolReady.catch(() => {
      protocolReady = null;
    });
  }
  return protocolReady;
}

function prefersReducedMotion(): boolean {
  return typeof window !== "undefined" && window.matchMedia?.("(prefers-reduced-motion: reduce)").matches;
}

/// 記述が変わってから地図を作り直すまでの待ち（共同編集で打たれるたびに作り直さない）。
const FIGURE_SETTLE_MS = 800;

/// 中身が変わり、書き手の手が止まってから新しい図にする（中身が同じなら同じ物を返し、地図を作り直さない）。
function useSettledFigure(latest: MapFigure): MapFigure {
  const [settled, setSettled] = React.useState(latest);
  const latestKey = React.useMemo(() => JSON.stringify(latest), [latest]);
  const settledKey = React.useMemo(() => JSON.stringify(settled), [settled]);
  React.useEffect(() => {
    if (latestKey === settledKey) return;
    const timer = window.setTimeout(() => setSettled(latest), FIGURE_SETTLE_MS);
    return () => window.clearTimeout(timer);
  }, [latest, latestKey, settledKey]);
  return settled;
}

export function BasemapMap({ figure: latest, fallbackClassName }: { figure: MapFigure; fallbackClassName?: string }) {
  const figure = useSettledFigure(latest);
  const { resolvedTheme } = useTheme();
  const theme = resolvedTheme === "dark" ? "dark" : "light";
  // 読み込み済みなら最初から使う（2 つめ以降の地図で、背景なしの図を一瞬挟まない）。
  const known = peekBasemapConfig();
  const [config, setConfig] = React.useState<BasemapConfig | null>(known ?? null);
  const [phase, setPhase] = React.useState<Phase>(known === undefined ? "checking" : known ? "idle" : "fallback");
  const [near, setNear] = React.useState(false);
  const [fullscreen, setFullscreen] = React.useState(false);
  // 要素の全画面に対応しない環境（iPhone の Safari など）ではボタンを出さない。
  const [canFullscreen, setCanFullscreen] = React.useState(false);
  const frameRef = React.useRef<HTMLDivElement>(null);
  const containerRef = React.useRef<HTMLDivElement>(null);
  const mapRef = React.useRef<MlMap | null>(null);
  const markersRef = React.useRef<FigureMarkers | null>(null);
  // 指している地点（札・一覧に乗せている）と、押して選んだ地点。カードは指している方を優先する。
  const [hover, setHoverState] = React.useState<number | null>(null);
  // 全画面の出入りの直後は、止まったままのポインタの下を札・行が通り過ぎて「指した」ことになるので、
  // しばらく指す操作を受け付けない（離れたことは届かないことがあり、指したまま残る）。
  const hoverLockUntilRef = React.useRef(0);
  const setHover = React.useCallback((i: number | null) => {
    if (i !== null && performance.now() < hoverLockUntilRef.current) return;
    setHoverState(i);
  }, []);
  const [selected, setSelected] = React.useState<number | null>(null);
  const active = hover ?? selected;
  // 離れた地点がまだ指している地点のときだけ外す（地図の札から一覧の行へ一気に移ると、
  // 行に入った後で札から離れたことが届くため）。
  const leave = React.useCallback((i: number) => setHoverState((cur) => (cur === i ? null : cur)), []);
  // 選ぶ地点が変わったら指している地点を外す（押した行・カードが表示の切り替えで消えると、
  // 離れたことが届かず前の地点を指したままになる）。
  React.useEffect(() => setHoverState(null), [selected]);
  // 会話・ノートの中では地点のカードの列を地図の下端に重ね、全画面では地点の一覧のパネルを浮かべる。
  // 地点はそれらを除いた範囲に収め、札・カードも隠れない所に置く。
  const overlayRef = React.useRef<HTMLDivElement>(null);
  const [overlayHeight, setOverlayHeight] = React.useState(OVERLAY_GUESS);
  const panelRef = React.useRef<HTMLElement>(null);
  const [panelOpen, setPanelOpen] = React.useState(true);
  const [panelInsets, setPanelInsets] = React.useState<Insets>({ left: 0, bottom: 0 });
  // 範囲の選択（聞く先のある置き場所＝会話の中だけ）。描く円は、選んだ範囲、無ければ直前の質問の範囲。
  const ask = React.useContext(MapAskContext);
  const asked = React.useContext(AskedAreaContext);
  const [picking, setPicking] = React.useState(false);
  const [picked, setPicked] = React.useState<MapArea | null>(null);
  const [radius, setRadius] = React.useState(asked?.radius ?? DEFAULT_RADIUS_M);
  const shownArea = picked ?? asked;
  const shownAreaRef = React.useRef(shownArea);
  shownAreaRef.current = shownArea;
  const insets: Insets = fullscreen && !picking
    ? panelOpen
      ? panelInsets
      : { left: 0, bottom: 0 }
    : { left: 0, bottom: overlayHeight };
  const insetsRef = React.useRef(insets);
  insetsRef.current = insets;
  /// 地図の作成・全地点への合わせ直しで使う余白（その時点の重なりの大きさで決める）。
  const fitPaddingRef = React.useRef(() => ({
    ...FIT_PADDING,
    left: Math.max(FIT_PADDING.left, insetsRef.current.left + 64),
    bottom: Math.max(FIT_PADDING.bottom, insetsRef.current.bottom + 24),
  }));
  const fitPadding = () => fitPaddingRef.current();
  /// 全地点を、カードの列・パネルを除いた範囲に収める（地点が 1 つなら、その範囲の真ん中に置く）。
  const fitViewRef = React.useRef((m: MlMap, fig: MapFigure, animate: boolean) => {
    const v = initialView(fig, shownAreaRef.current);
    const { left, bottom } = insetsRef.current;
    if (v.kind === "center") m.easeTo({ center: v.center, zoom: v.zoom, offset: [left / 2, -bottom / 2], animate });
    else m.fitBounds(v.bounds, { padding: fitPaddingRef.current(), maxZoom: v.maxZoom, animate });
  });
  /// 全画面の出入りの後、利用者が自分で地図を動かすまでは、パネル・カードの列の大きさが変わるたびに
  /// 全地点に合わせ直す（大きさが決まる前に合わせると、地点がパネルの下に入る）。
  const refitPendingRef = React.useRef(false);
  /// 範囲の中心を決める（地図の操作の受け手は地図と一緒に 1 度だけ作るので、ref 越しに呼ぶ）。
  const pickCenterRef = React.useRef<((lat: number, lng: number) => void) | null>(null);
  /// 円の全体を見せる（はみ出している・小さすぎて見えないときだけ動かす）。
  const revealArea = (a: MapArea) => {
    const m = mapRef.current;
    if (!m) return;
    const [sw, ne] = areaBounds({ ...a, lng: nearLng(m, a.lng) });
    const [p, q] = [m.project(sw), m.project(ne)];
    const canvas = m.getCanvas();
    // 動いている途中の位置では、行き先で隠れないかを判断できない。
    const inside = !m.isMoving() && p.x >= 0 && q.x <= canvas.clientWidth && q.y >= 0 && p.y <= canvas.clientHeight - insetsRef.current.bottom;
    if (inside && (q.x - p.x) / 2 >= MIN_AREA_PX) return;
    refitPendingRef.current = false;
    m.fitBounds([sw, ne], { padding: fitPaddingRef.current(), maxZoom: 17, animate: !prefersReducedMotion() });
  };
  /// 範囲を選び始めたときに見えていた地点。帯はカードの列より高く、下のほうの地点が隠れて中心に選べなくなるので、
  /// 帯の上に収め直す（利用者が地図を動かした後は動かさない）。
  const seenRef = React.useRef<[number, number][]>([]);
  const inVisibleArea = (m: MlMap, c: [number, number]) => {
    const [pt, canvas] = [m.project(c), m.getCanvas()];
    const { left, bottom } = insetsRef.current;
    return pt.x >= left && pt.x <= canvas.clientWidth && pt.y >= 0 && pt.y <= canvas.clientHeight - bottom;
  };
  const revealSeen = () => {
    const m = mapRef.current;
    const seen = seenRef.current;
    if (!m || seen.length === 0 || (!m.isMoving() && seen.every((c) => inVisibleArea(m, c)))) return;
    const [lngs, lats] = [seen.map((c) => c[0]), seen.map((c) => c[1])];
    m.fitBounds(
      [[Math.min(...lngs), Math.min(...lats)], [Math.max(...lngs), Math.max(...lats)]],
      { padding: fitPaddingRef.current(), maxZoom: m.getZoom(), animate: !prefersReducedMotion() },
    );
  };
  const pickArea = (lat: number, lng: number, r: number) => {
    const next = mapArea(lat, lng, r);
    setPicked(next);
    revealArea(next);
  };
  pickCenterRef.current = picking ? (lat, lng) => pickArea(lat, lng, radius) : null;
  const titleId = React.useId();

  // 地図データがあるか（無ければ背景なしの図）。
  React.useEffect(() => {
    let alive = true;
    void loadBasemapConfig().then((c) => {
      if (!alive) return;
      setConfig(c);
      setPhase(c ? "idle" : "fallback");
    });
    return () => {
      alive = false;
    };
  }, []);

  // 画面に近づいたら作り、離れて少し経ったら破棄する。全画面の間は破棄しない。
  React.useEffect(() => {
    const el = frameRef.current;
    if (!el || !config) return;
    let timer: number | undefined;
    const io = new IntersectionObserver(
      ([entry]) => {
        window.clearTimeout(timer);
        if (entry?.isIntersecting) setNear(true);
        else timer = window.setTimeout(() => setNear(false), DISPOSE_DELAY_MS);
      },
      { rootMargin: LOAD_MARGIN },
    );
    io.observe(el);
    return () => {
      window.clearTimeout(timer);
      io.disconnect();
    };
  }, [config]);

  const keepAlive = near || fullscreen;

  // 地図の生成と破棄（テーマが変わったら作り直す）。
  React.useEffect(() => {
    const container = containerRef.current;
    if (!config || !keepAlive || !container) return;
    let disposed = false;
    let map: MlMap | null = null;
    let failed = false;
    let archives: string[] = [];
    // 時間切れ・破棄のときは、スタイルの取得も止める。
    const abort = new AbortController();
    setPhase("loading");
    const fail = (why: unknown) => {
      if (disposed || failed) return;
      failed = true;
      stopTimeout();
      abort.abort();
      // 背景なしの図に戻したら地図は捨てる（後から load・idle が来ても地図へ戻らない）。
      map?.remove();
      map = null;
      mapRef.current = null;
      void protocolReady?.then(
        (p) => archives.forEach((u) => p.drop(u)),
        () => {},
      );
      console.warn("背景地図を表示できないため、背景なしの図を表示します", why);
      setPhase("fallback");
    };
    // スタイルや部品の読み込みも含めて待つ上限（応答しない接続で「読み込み中」のまま残さない）。
    // 裏に回ったタブでは MapLibre の描画（load・idle）が止まるので数えず、表に戻ってから数え直す。
    let timeout: number | undefined;
    const restartTimeout = () => {
      window.clearTimeout(timeout);
      if (!document.hidden) timeout = window.setTimeout(() => fail(new Error("timeout")), LOAD_TIMEOUT_MS);
    };
    const stopTimeout = () => {
      window.clearTimeout(timeout);
      document.removeEventListener("visibilitychange", restartTimeout);
    };
    document.addEventListener("visibilitychange", restartTimeout);
    restartTimeout();
    (async () => {
      const [maplibre, loaded] = await Promise.all([
        import("maplibre-gl"),
        loadBasemapStyle(config.styleUrl, theme, window.location.origin, abort.signal),
      ]);
      if (disposed || failed) return;
      if (loaded.archives.length === 0) throw new Error("スタイルに地図データがありません");
      archives = loaded.archives;
      const protocol = await pmtilesProtocol(maplibre);
      loaded.archives.forEach((u) => protocol.add(u));
      if (disposed || failed) return;
      const view = initialView(figure, shownAreaRef.current);
      const colors = COLORS[theme];
      map = new maplibre.Map({
        container,
        style: loaded.style as unknown as import("maplibre-gl").StyleSpecification,
        ...(view.kind === "center"
          ? { center: view.center, zoom: view.zoom }
          : { bounds: view.bounds, fitBoundsOptions: { padding: fitPadding(), maxZoom: view.maxZoom } }),
        maxZoom: 18,
        attributionControl: false,
        cooperativeGestures: true,
        dragRotate: false,
        pitchWithRotate: false,
        touchPitch: false,
        localIdeographFontFamily: FONT_FAMILY,
        locale: {
          "Map.Title": figure.title ? `地図: ${figure.title}` : "地図",
          "CooperativeGesturesHandler.WindowsHelpText": "Ctrl キーを押しながらスクロールで拡大・縮小",
          "CooperativeGesturesHandler.MacHelpText": "⌘ キーを押しながらスクロールで拡大・縮小",
          "CooperativeGesturesHandler.MobileHelpText": "2 本の指で地図を動かします",
        },
      });
      mapRef.current = map;
      const m = map;
      // 枠の大きさが変わったら（一覧の表示・幅の変化）地図を合わせる（MapLibre が見るのは窓の大きさだけ）。
      const ro = typeof ResizeObserver === "undefined" ? null : new ResizeObserver(() => m.resize());
      ro?.observe(container);
      m.once("remove", () => ro?.disconnect());
      m.touchZoomRotate.disableRotation();
      m.keyboard.disableRotation();
      // 全画面のまま作り直したとき（テーマの切り替えなど）も、全画面ではスクロールで拡大縮小できるようにする。
      if (document.fullscreenElement === frameRef.current) m.cooperativeGestures.disable();
      let loadedOnce = false;
      m.on("error", (e) => {
        // 読み込み前の失敗（スタイル・地図データ）は背景なしの図に戻す。読み込み後のタイル単位の
        // 失敗は、その範囲が空くだけなので図はそのまま見せる。
        if (!loadedOnce) fail(e.error);
      });
      m.on("load", () => {
        loadedOnce = true;
        // 枠の大きさが決まってから全地点に合わせ直す（作った時点では一覧の幅が反映されていないことがある）。
        m.resize();
        fitViewRef.current(m, figure, false);
        addAreaLayers(m, colors.area);
        addRouteLayer(m, figure, colors);
        markersRef.current = createFigureMarkers(maplibre, m, figure, {
          onHover: setHover,
          onLeave: leave,
          onSelect: (i) => {
            // 範囲を選んでいる間は、押した地点を中心にする。
            const mk = figure.markers[i];
            if (pickCenterRef.current && mk) pickCenterRef.current(mk.lat, mk.lng);
            else setSelected((cur) => (cur === i ? null : i));
          },
        });
        // 地図の何も無い所を押したら選んだ地点を外す（札の上の押下は札が受ける）。
        m.on("click", (e) => {
          if (e.originalEvent.target !== m.getCanvas()) return;
          if (pickCenterRef.current) pickCenterRef.current(e.lngLat.lat, e.lngLat.lng);
          else setSelected(null);
        });
        // 利用者が自分で動かしたら（ドラッグ・ホイール・ボタン・地点へ寄る）、以後は勝手に合わせ直さない。
        m.on("movestart", (e) => {
          if (!(e as { originalEvent?: Event }).originalEvent) return;
          refitPendingRef.current = false;
          seenRef.current = [];
        });
        m.once("idle", () => {
          stopTimeout();
          if (!disposed && !failed) setPhase("ready");
        });
      });
    })().catch(fail);
    return () => {
      disposed = true;
      stopTimeout();
      abort.abort();
      markersRef.current?.remove();
      markersRef.current = null;
      setHoverState(null);
      setSelected(null);
      map?.remove();
      mapRef.current = null;
      setPhase((p) => (p === "fallback" ? p : "idle"));
    };
  }, [config, keepAlive, theme, figure, leave, setHover]);

  // 指している・選んでいる地点を札とカードに映す。
  React.useEffect(() => {
    markersRef.current?.setActive(active);
  }, [active, phase]);

  // 範囲の円を描く。選んでいる間は、押すと中心が決まることをカーソルでも示す。
  React.useEffect(() => {
    const m = mapRef.current;
    if (phase !== "ready" || !m) return;
    m.getSource<GeoJSONSource>("shiki-area")?.setData(areaFeatures(shownArea));
    m.getCanvas().style.cursor = picking ? "crosshair" : "";
  }, [shownArea, picking, phase]);

  // カードの列の高さを測る（文字の大きさ・説明の行数で変わる）。
  React.useEffect(() => {
    const el = overlayRef.current;
    if (!el || typeof ResizeObserver === "undefined") return;
    const ro = new ResizeObserver(() => setOverlayHeight(Math.round(el.offsetHeight)));
    ro.observe(el);
    return () => ro.disconnect();
  }, [fullscreen, phase, picking]);
  // 全画面のパネルの大きさを測る（広い画面は左に浮かべ、狭い画面は下から出す）。
  React.useEffect(() => {
    const el = panelRef.current;
    if (!el || typeof ResizeObserver === "undefined") return;
    const measure = () => {
      const box = el.parentElement;
      if (!box) return;
      const side = el.offsetWidth < box.clientWidth * 0.7;
      const next = side
        ? { left: el.offsetLeft + el.offsetWidth + 8, bottom: 0 }
        : { left: 0, bottom: box.clientHeight - el.offsetTop + 8 + ATTRIBUTION_H };
      setPanelInsets((cur) => (cur.left === next.left && cur.bottom === next.bottom ? cur : next));
    };
    const ro = new ResizeObserver(measure);
    ro.observe(el);
    if (el.parentElement) ro.observe(el.parentElement);
    return () => ro.disconnect();
  }, [fullscreen, panelOpen, phase, picking]);
  React.useEffect(() => {
    markersRef.current?.setInsets(insets);
    // 全画面の出入りの後で、まだ利用者が地図を動かしていなければ、全地点に合わせ直す。
    const m = mapRef.current;
    if (!m) return;
    if (!refitPendingRef.current) {
      if (picking && picked) revealArea(picked);
      else if (picking) revealSeen();
      return;
    }
    m.resize();
    fitViewRef.current(m, figure, false);
  }, [insets.left, insets.bottom, phase, figure]); // eslint-disable-line react-hooks/exhaustive-deps
  // 左上の件数・右上の操作ボタンの大きさ（札とカードがその下に潜らないように）。
  const countRef = React.useRef<HTMLDivElement>(null);
  const controlsRef = React.useRef<HTMLDivElement>(null);
  React.useEffect(() => {
    const size = (el: HTMLElement | null): [number, number] =>
      el ? [el.offsetLeft + el.offsetWidth + 4, el.offsetTop + el.offsetHeight + 4] : [0, 0];
    const box = (el: HTMLElement | null): [number, number] => {
      if (!el?.parentElement) return [0, 0];
      // 右上の部品は右端からの幅にする。
      return [el.parentElement.clientWidth - el.offsetLeft + 4, el.offsetTop + el.offsetHeight + 4];
    };
    markersRef.current?.setCorners({ topLeft: size(countRef.current), topRight: box(controlsRef.current) });
  }, [phase, fullscreen, canFullscreen, panelOpen, picking]);

  // 全画面の出入り。全画面の間はスクロールで拡大縮小できるようにする。
  React.useEffect(() => {
    setCanFullscreen(document.fullscreenEnabled === true);
    let was = frameRef.current !== null && document.fullscreenElement === frameRef.current;
    const onChange = () => {
      // 枠がまだ無い（設定を読む間）ときは、どちらも null で一致してしまうので全画面とみなさない。
      const on = frameRef.current !== null && document.fullscreenElement === frameRef.current;
      // ほかの要素（別の地図など）の全画面の出入りでは、この地図の表示位置を動かさない。
      if (!on && !was) return;
      was = on;
      setFullscreen(on);
      hoverLockUntilRef.current = performance.now() + 800;
      setHoverState(null);
      const m = mapRef.current;
      if (!m) return;
      if (on) m.cooperativeGestures.disable();
      else m.cooperativeGestures.enable();
      // 大きさが変わったら全地点に合わせ直す（全画面で余白だらけ・小さく固まって見えないように）。
      refitPendingRef.current = true;
      requestAnimationFrame(() => {
        m.resize();
        fitViewRef.current(m, figure, false);
      });
    };
    document.addEventListener("fullscreenchange", onChange);
    return () => document.removeEventListener("fullscreenchange", onChange);
  }, [figure]);

  // 背景なしの図（待たずにいまの記述で描く）。
  const plain = <YuiFigure figure={latest} {...(fallbackClassName ? { className: fallbackClassName } : {})} />;
  if (phase === "fallback" || phase === "checking") {
    // 設定を読む間も背景なしの図を出しておく（地図データが無い環境ではそのまま）。
    return plain;
  }

  const ready = phase === "ready";
  const animate = !prefersReducedMotion();
  const zoomBy = (d: number) => {
    refitPendingRef.current = false;
    seenRef.current = [];
    mapRef.current?.zoomTo(mapRef.current.getZoom() + d, { animate });
  };
  const fitAll = () => {
    const m = mapRef.current;
    if (m) fitViewRef.current(m, figure, animate);
  };
  const toggleFullscreen = () => {
    const done = document.fullscreenElement ? document.exitFullscreen() : frameRef.current?.requestFullscreen();
    void done?.catch(() => {
      /* 権限などで全画面にできないときは何もしない */
    });
  };
  const focusMarker = (i: number) => {
    const m = mapRef.current;
    const mk = figure.markers[i];
    if (!m || !mk) return;
    refitPendingRef.current = false;
    setSelected(i);
    // 見えていないとき（画面の外・カードの列やパネルの下）だけ寄せる（見えているなら、ほかの地点との位置関係を崩さない）。
    // 日付変更線をまたぐ図では、いま見えている側の経度で測る。
    const wrapped = nearLng(m, mk.lng);
    const pt = m.project([wrapped, mk.lat]);
    const canvas = m.getCanvas();
    const hidden =
      pt.x < insets.left + 8 || pt.x > canvas.clientWidth - 8 || pt.y < 8 || pt.y > canvas.clientHeight - insets.bottom - 8;
    // 寄せる先は、カードの列・パネルを除いた範囲の真ん中。
    if (hidden) m.easeTo({ center: [mk.lng, mk.lat], offset: [insets.left / 2, -insets.bottom / 2], animate });
  };
  /// その地点へ寄る（拡大して、パネルを除いた範囲の真ん中に）。
  const zoomTo = (i: number) => {
    const m = mapRef.current;
    const mk = figure.markers[i];
    if (!m || !mk) return;
    refitPendingRef.current = false;
    setSelected(i);
    m.easeTo({
      center: [mk.lng, mk.lat],
      zoom: Math.max(m.getZoom(), 16),
      offset: [insets.left / 2, -insets.bottom / 2],
      animate,
      duration: 900,
    });
  };

  const startPicking = () => {
    // 選んでいる地点があれば、そこを中心にして始める。
    const mk = selected === null ? undefined : figure.markers[selected];
    setSelected(null);
    setHoverState(null);
    setPicking(true);
    const m = mapRef.current;
    seenRef.current = m ? figure.markers.map((k): [number, number] => [nearLng(m, k.lng), k.lat]).filter((c) => inVisibleArea(m, c)) : [];
    if (mk) pickArea(mk.lat, mk.lng, radius);
  };
  const cancelPicking = () => {
    setPicking(false);
    setPicked(null);
  };
  const changeRadius = (r: number) => {
    setRadius(r);
    if (picked) pickArea(picked.lat, picked.lng, r);
  };
  const askArea = () => {
    if (!picked || !ask) return;
    setPicking(false);
    const target = picked;
    // 全画面のままだと入力欄が見えないので、戻ってから入れる。
    const left = document.fullscreenElement ? document.exitFullscreen().catch(() => {}) : Promise.resolve();
    void left.then(() => ask(target));
  };

  // 全画面の一覧のパネルは、範囲を選んでいる間は出さない（円と帯の場所を空ける）。
  const floating = fullscreen && !picking;

  const listProps = {
    markers: figure.markers,
    active,
    selected,
    ready,
    onHover: setHover,
    onLeave: leave,
    onPick: focusMarker,
  };

  const attribution = (
    <div
      className={cn(
        "max-w-full truncate text-[10px] leading-4 text-muted-foreground",
        // 全画面では地図の右下に重ねる。会話の中ではカードの列の下に置く（列に隠れない）。
        floating ? "absolute right-0 z-20 rounded-tl-lg bg-background/75 px-2 py-0.5 backdrop-blur" : "px-3 text-right",
      )}
      // 全画面で下からパネルを出しているときは、その上に出す（隠さない）。
      style={floating ? { bottom: Math.max(0, insets.bottom - ATTRIBUTION_H) } : undefined}
      data-testid="basemap-attribution"
    >
      {config?.attribution.map((a, i) => (
        <React.Fragment key={a.url}>
          {i > 0 ? " " : null}
          <a href={a.url} target="_blank" rel="noopener noreferrer" className="text-inherit no-underline hover:underline">
            {a.text}
          </a>
        </React.Fragment>
      ))}
    </div>
  );

  return (
    <>
    {/* 印刷（PDF の書き出し・ノートの印刷）では、地図は読み込み前だったり札（ボタン）が消えたりするので、
        背景なしの図に入れ替える。 */}
    <div className="hidden print:block" data-testid="basemap-print">
      {plain}
    </div>
    <div
      className="min-w-0 print:hidden"
      data-testid="basemap-figure"
      data-state={phase}
      data-list={fullscreen ? "panel" : "overlay"}
      // 描いている円（中心と半径）。
      data-area={shownArea ? `${shownArea.lat},${shownArea.lng},${shownArea.radius}` : undefined}
      // 地図・一覧の素早い 2 回押しを、ノートの「ダブルクリックで記述を開く」に渡さない。
      onDoubleClick={(e) => e.stopPropagation()}
    >
      {figure.title ? (
        <div id={titleId} className="mb-2 text-[14px] font-semibold leading-snug text-foreground">
          {figure.title}
        </div>
      ) : null}
      {/* 地図と地点の一覧を 1 枚にまとめる。会話やノートの中では地図の下端にカードの列を重ね（本文の幅の中で
          地図を横に狭めず、縦にも伸ばしすぎない）、全画面では一覧のパネルを地図の上に浮かべる。 */}
      <div
        ref={frameRef}
        role="region"
        aria-labelledby={figure.title ? titleId : undefined}
        aria-label={figure.title ? undefined : "地図"}
        className={cn(
          // isolate: 札・カードの重なりの順（z-index は 1000 を超える）を枠の中に閉じ、入力欄などの上に出さない。
          "isolate flex overflow-hidden bg-background",
          fullscreen
            ? "h-screen w-screen"
            : "flex-col rounded-2xl border border-border/50 shadow-[0_1px_2px_rgba(0,0,0,0.04),0_4px_16px_rgba(0,0,0,0.04)]",
        )}
      >
        <div
          className={cn(
            "relative min-w-0 bg-secondary/40",
            // 会話・ノートの中は高さを決め打ち（カードの列の分も含む）、全画面は画面いっぱい（一覧は地図の上に浮かべる）。
            fullscreen
              ? "h-full w-full"
              : figure.markers.length > DENSE_MARKERS
                ? "h-[460px] sm:h-[540px]"
                : "h-[400px] sm:h-[460px]",
          )}
        >
          {/* MapLibre は自分の要素に position: relative を付けるので、絶対配置ではなく大きさで埋める。 */}
          <div ref={containerRef} className="h-full w-full" data-testid="basemap-canvas" />
          {!ready ? (
            <div
              className="pointer-events-none absolute inset-0 z-30 flex items-center justify-center gap-2 bg-secondary/60 text-xs text-muted-foreground"
              aria-live="polite"
            >
              <Loader2 className="size-3.5 animate-spin" />
              地図を読み込んでいます…
            </div>
          ) : null}
          {!floating ? (
            <div
              ref={countRef}
              className="pointer-events-none absolute left-3 top-3 z-20 rounded-full bg-background/90 px-3 py-1 text-[12px] font-semibold tabular-nums text-foreground shadow-[0_2px_10px_rgba(0,0,0,0.12)] ring-1 ring-black/5 backdrop-blur-md dark:ring-white/10"
              aria-hidden="true"
            >
              {figure.markers.length} か所
            </div>
          ) : panelOpen ? (
            <MapPanel
              ref={panelRef}
              {...listProps}
              title={figure.title}
              note={figure.note}
              onClear={() => setSelected(null)}
              onZoomTo={zoomTo}
              onCollapse={() => setPanelOpen(false)}
            />
          ) : (
            // 畳んだパネルを開くボタン（地図の左上）。
            <div ref={countRef} className="absolute left-4 top-4 z-30">
              <button
                type="button"
                onClick={() => setPanelOpen(true)}
                className="flex h-10 items-center gap-2 rounded-full bg-background/95 pl-3 pr-4 text-[13px] font-semibold text-foreground shadow-[0_6px_24px_rgba(0,0,0,0.16)] ring-1 ring-black/5 backdrop-blur-xl transition-colors hover:bg-background focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring dark:ring-white/10"
              >
                <PanelLeftOpen className="size-4" />
                一覧を表示
                <span className="tabular-nums text-muted-foreground">{figure.markers.length} か所</span>
              </button>
            </div>
          )}
          <div
            ref={controlsRef}
            className={cn(
              "absolute z-20 flex flex-col overflow-hidden bg-background/90 shadow-[0_2px_10px_rgba(0,0,0,0.12)] ring-1 ring-black/5 backdrop-blur-md dark:ring-white/10",
              fullscreen ? "right-4 top-4 rounded-2xl shadow-[0_6px_24px_rgba(0,0,0,0.16)]" : "right-3 top-3 rounded-xl",
            )}
          >
            <MapButton label="拡大" onClick={() => zoomBy(1)} disabled={!ready}>
              <Plus className="size-4" />
            </MapButton>
            <MapButton label="縮小" onClick={() => zoomBy(-1)} disabled={!ready} className="border-t border-border/50">
              <Minus className="size-4" />
            </MapButton>
            <MapButton label="全地点を表示" onClick={fitAll} disabled={!ready} className="border-t border-border/50">
              <Scan className="size-4" />
            </MapButton>
            {ask ? (
              <MapButton
                label={picking ? "範囲の選択をやめる" : "範囲を選ぶ"}
                aria-pressed={picking}
                onClick={picking ? cancelPicking : startPicking}
                disabled={!ready}
                className={cn("border-t border-border/50", picking && "bg-primary/15 text-primary hover:text-primary")}
                data-testid="basemap-pick-area"
              >
                <CircleDotDashed className="size-4" />
              </MapButton>
            ) : null}
            {canFullscreen ? (
              <MapButton
                label={fullscreen ? "全画面を終了" : "全画面で表示"}
                onClick={toggleFullscreen}
                className="border-t border-border/50"
                data-testid="basemap-fullscreen"
              >
                {fullscreen ? <Minimize2 className="size-4" /> : <Maximize2 className="size-4" />}
              </MapButton>
            ) : null}
          </div>
          {/* 出典（地図データの利用条件）は閉じたり隠したりできない形で常に出す。 */}
          {floating ? (
            attribution
          ) : (
            // 地図の下端に重ねるカードの列。下を背景色で薄くぼかして地図と分け、列の下に出典を置く。
            <div
              ref={overlayRef}
              className="absolute inset-x-0 bottom-0 z-20 flex flex-col gap-1.5 bg-gradient-to-t from-background from-[22px] via-background/60 via-55% to-transparent pb-1.5 pt-8"
            >
              {picking ? (
                <MapAreaBar
                  area={picked}
                  radius={radius}
                  onRadius={changeRadius}
                  onUseCenter={() => {
                    const c = mapRef.current?.getCenter();
                    if (c) pickArea(c.lat, c.lng, radius);
                  }}
                  onAsk={askArea}
                  onCancel={cancelPicking}
                />
              ) : (
                <MapCardCarousel {...listProps} />
              )}
              {attribution}
            </div>
          )}
        </div>
      </div>
      {asked && !picked ? (
        <p className="mt-2 text-[12.5px] leading-relaxed text-muted-foreground" data-testid="basemap-area-note">
          青い円は、質問で選んだ範囲（中心 {asked.lat.toFixed(6)}, {asked.lng.toFixed(6)}・半径 {radiusLabel(asked.radius)}）です
        </p>
      ) : null}
      {/* 図の注記（背景なしの図と同じ書き方）。全画面では一覧のパネルに出す。 */}
      {figure.note ? (
        <p className="mt-2 text-[12.5px] leading-relaxed text-muted-foreground [overflow-wrap:anywhere]" data-testid="basemap-note">
          ※ {figure.note}
        </p>
      ) : null}
    </div>
    </>
  );
}

function MapButton({
  label,
  className,
  children,
  ...props
}: React.ComponentProps<"button"> & { label: string }) {
  return (
    <button
      type="button"
      aria-label={label}
      title={label}
      className={cn(
        "flex size-9 items-center justify-center text-foreground/75 transition-colors hover:bg-foreground/5 hover:text-foreground",
        "focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring disabled:opacity-40 disabled:hover:bg-transparent",
        className,
      )}
      {...props}
    >
      {children}
    </button>
  );
}

/// 範囲の円（面・縁・中心の点）のレイヤを足す（中身は後から入れる）。
function addAreaLayers(m: MlMap, color: string) {
  // 既定では引いた縮尺で輪の点が間引かれ、円が角ばって集計の範囲とずれて見える。間引かない。
  m.addSource("shiki-area", { type: "geojson", data: areaFeatures(null), tolerance: 0 });
  m.addLayer({
    id: "shiki-area-fill",
    type: "fill",
    source: "shiki-area",
    filter: ["==", ["geometry-type"], "Polygon"],
    paint: { "fill-color": color, "fill-opacity": 0.14 },
  });
  m.addLayer({
    id: "shiki-area-line",
    type: "line",
    source: "shiki-area",
    filter: ["==", ["geometry-type"], "Polygon"],
    paint: { "line-color": color, "line-width": 2.5 },
  });
  m.addLayer({
    id: "shiki-area-center",
    type: "circle",
    source: "shiki-area",
    filter: ["==", ["geometry-type"], "Point"],
    paint: { "circle-radius": 5, "circle-color": color, "circle-stroke-color": "#ffffff", "circle-stroke-width": 2 },
  });
}

/// 道順の線のレイヤを足す（地点の札は DOM で描く・map-markers.ts）。
function addRouteLayer(m: MlMap, figure: MapFigure, colors: (typeof COLORS)["light"] | (typeof COLORS)["dark"]) {
  const route = routeFeature(figure);
  if (!route) return;
  m.addSource("yui-route", { type: "geojson", data: route });
  m.addLayer({
    id: "yui-route",
    type: "line",
    source: "yui-route",
    layout: { "line-cap": "round", "line-join": "round" },
    paint: { "line-color": colors.route, "line-width": 3.5, "line-opacity": 0.85, "line-dasharray": [2, 1.6] },
  });
}
