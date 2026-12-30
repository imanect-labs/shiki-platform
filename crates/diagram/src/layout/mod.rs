//! 配置の計算。検査を通った図と、箱・文字の大きさから、箱の位置・線の通り道・文字の場所・枠の範囲を決める。
//!
//! # 方式: 格子＋通路
//!
//! 箱を格子のマスに置き、線は箱と箱の間の通路だけを通す（[`place`] → [`route`] → [`ports`] → [`tracks`] →
//! [`assemble`]）。通路の中では線ごとに段を割り当て、線の文字と枠の名前の場所も通路に先に取って、通路を必要な分だけ
//! 広げる。だから箱の重なり・箱の上を通る線・文字の重なりは、作り方で起きない。
//!
//! 並べる向き（[`Arrangement`]）で変わるのは、マスへの置き方と、線を出す辺の好みだけ。
//!
//! 乱数・時計・`HashMap` の並びに頼らず、最初に ID で並べ替えるので、同じ図からは同じ結果が出る。

// 座標と行・列の計算では、x・y、行の r・列の c のような短い名前が普通の書き方で、長くすると式が読みにくい。
#![allow(clippy::many_single_char_names, clippy::similar_names)]

mod assemble;
mod flow;
mod input;
mod place;
mod ports;
mod route;
mod tracks;

use std::collections::BTreeMap;
use std::fmt;

use crate::check::CheckedDiagram;
use crate::text::shown;

/// 大きさ。単位は呼び出し側が決める（結果も同じ単位になる）。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Size {
    pub width: f64,
    pub height: f64,
}

/// 位置。左上が原点で、右と下に向かって大きくなる。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Point {
    pub x: f64,
    pub y: f64,
}

/// 四角い範囲（左上の角と大きさ）。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

impl Rect {
    pub fn right(&self) -> f64 {
        self.x + self.width
    }

    pub fn bottom(&self) -> f64 {
        self.y + self.height
    }
}

/// 並べる向き。AI が出すデータには無く、呼び出し側が選ぶ。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Arrangement {
    /// 上から下。片方向の線の始点の箱を、終点の箱より上に置く。
    TopToBottom,
    /// 左から右。片方向の線の始点の箱を、終点の箱より左に置く。
    LeftToRight,
    /// 自由。つながりの近さで置く。
    Free,
}

/// 箱と文字の大きさ。図に無い ID の分は無視する（分けた図にも同じものを渡せる）。
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Sizes {
    /// 箱の ID ごとの大きさ。全部の箱に要る。
    pub nodes: BTreeMap<String, Size>,
    /// 線の ID ごとの、線の文字（[`CheckedDiagram::edge_texts`]）の大きさ。文字が空の線には要らない。
    pub edge_texts: BTreeMap<String, Size>,
    /// 枠の ID ごとの、名前の大きさ。箱が属する枠の全部に要る。
    pub group_names: BTreeMap<String, Size>,
}

/// 配置の決め方。
#[derive(Debug, Clone, PartialEq)]
pub struct LayoutOptions {
    pub arrangement: Arrangement,
    /// 並んだ線どうし・つなぎ口どうしに空ける、最小の間隔。ほかの余白もこれを基準にする。
    pub gap: f64,
    /// 中心にする箱の ID。自由では版面の中ほどに寄せる。向きを選んだときは、段は線の向きで決め、段の中の
    /// 並びだけを真ん中に寄せる。線の短さとの兼ね合いで決めるので、ぴったり真ん中とは限らない。
    pub center: Option<String>,
    /// 版面の上限。超えたら [`LayoutError::TooLarge`] を返し、縮めない。
    pub max: Size,
}

impl LayoutOptions {
    /// 版面の上限は、縦も横も `gap` の [`LayoutOptions::DEFAULT_MAX_GAPS`] 倍になる。
    pub fn new(arrangement: Arrangement, gap: f64) -> Self {
        let side = gap * Self::DEFAULT_MAX_GAPS;
        Self {
            arrangement,
            gap,
            center: None,
            max: Size {
                width: side,
                height: side,
            },
        }
    }

    /// 版面の上限の既定値（`gap` の何倍か）。`gap` が 12 なら 1 辺 12,000。
    pub const DEFAULT_MAX_GAPS: f64 = 1000.0;

    /// 版面の上限にできる、いちばん大きい値（`gap` の何倍か）。これより大きいと、間隔が小数の誤差に埋もれる。
    pub const MOST_GAPS: f64 = 1_000_000.0;
}

/// 箱の辺。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Side {
    Top,
    Right,
    Bottom,
    Left,
}

/// 置いた箱。
#[derive(Debug, Clone, PartialEq)]
pub struct PlacedNode {
    pub id: String,
    pub rect: Rect,
}

/// 線のつなぎ口。
#[derive(Debug, Clone, PartialEq)]
pub struct Port {
    pub node_id: String,
    pub side: Side,
    pub point: Point,
}

/// 置いた線。
#[derive(Debug, Clone, PartialEq)]
pub struct PlacedEdge {
    pub id: String,
    pub from: Port,
    pub to: Port,
    /// 通り道。`from` のつなぎ口から `to` のつなぎ口までの折れ線で、どの区間も縦か横。
    pub points: Vec<Point>,
    /// 線の文字の場所。自分の線の上にあるので、線が文字に重ならないよう、下地を塗って描く。文字が空なら `None`。
    pub text: Option<Rect>,
}

/// 置いた枠。
#[derive(Debug, Clone, PartialEq)]
pub struct PlacedGroup {
    pub id: String,
    pub rect: Rect,
    /// 名前の場所。
    pub name: Rect,
}

/// つなぎ口の間隔が、指定の最小の間隔を割った辺。箱を大きくして計算し直すと、広がることが多い。
///
/// 通路をはさんで向かい合う箱のつなぎ口とも互いにずらすので、向かいの箱が小さくて詰まることもある。大きくして
/// 計算し直すなら、回数を決めて打ち切る。
#[derive(Debug, Clone, PartialEq)]
pub struct CrowdedSide {
    pub node_id: String,
    pub side: Side,
    /// 実際の最小の間隔（0 にはならない）。
    pub gap: f64,
}

/// 配置の結果。どの一覧も ID の順（短い順、同じ長さなら文字の順）に並ぶ。
#[derive(Debug, Clone, PartialEq)]
pub struct Layout {
    /// 版面の大きさ。すべての箱・線・文字・枠が、この中に入る。
    pub size: Size,
    pub nodes: Vec<PlacedNode>,
    pub edges: Vec<PlacedEdge>,
    /// 箱が 1 つも属さない枠は載らない。
    pub groups: Vec<PlacedGroup>,
    /// 選んだ向きに逆らう片方向の線の ID。一周する関係があると、必ず 1 本以上残る。自分への線は含まない。
    pub against_flow: Vec<String>,
    pub crowded: Vec<CrowdedSide>,
}

/// 大きさを渡すもの。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sized {
    Node,
    EdgeText,
    GroupName,
}

impl Sized {
    fn label(self) -> &'static str {
        match self {
            Self::Node => "箱",
            Self::EdgeText => "線の文字",
            Self::GroupName => "枠の名前",
        }
    }
}

/// 配置できない理由。
#[derive(Debug, Clone, PartialEq)]
pub enum LayoutError {
    /// 大きさが渡されていない。
    MissingSize { what: Sized, id: String },
    /// 大きさが、正の有限の数でないか、版面の上限より大きい。
    InvalidSize { what: Sized, id: String, size: Size },
    /// 間隔か版面の上限が、正の有限の数でない。または、版面の上限が間隔に比べて大きすぎる
    /// （[`LayoutOptions::MOST_GAPS`]）。
    InvalidOptions,
    /// 中心にする箱が図に無い。`id` は渡された値のままなので、見せるときは `Display` を使う（1 行に短く整える）。
    UnknownCenter { id: String },
    /// 図が多すぎて、版面の上限に収まらない。図を分けるか絞る（[`CheckedDiagram::split`]・
    /// [`CheckedDiagram::around`]）。
    TooLarge {
        nodes: usize,
        edges: usize,
        needed: Size,
        max: Size,
    },
}

impl fmt::Display for LayoutError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingSize { what, id } => {
                write!(f, "{}（ID「{id}」）の大きさが無い", what.label())
            }
            Self::InvalidSize { what, id, size } => write!(
                f,
                "{}（ID「{id}」）の大きさ（幅 {}・高さ {}）が使えない。正の数で、版面の上限以下にする",
                what.label(),
                size.width,
                size.height
            ),
            Self::InvalidOptions => write!(f, "間隔と版面の上限は、正の有限の数にし、版面の上限を間隔の 100 万倍までにする"),
            Self::UnknownCenter { id } => write!(f, "中心にする箱（ID {}）が図に無い", shown(id)),
            Self::TooLarge {
                nodes,
                edges,
                needed,
                max,
            } => write!(
                f,
                "箱 {nodes} 個・線 {edges} 本は多すぎて収まらない（幅 {}・高さ {} が要る。上限は幅 {}・高さ {}）。図を分けるか絞る。箱や文字そのものが大きいなら、上限を広げる",
                needed.width, needed.height, max.width, max.height
            ),
        }
    }
}

impl std::error::Error for LayoutError {}

impl CheckedDiagram {
    /// 箱の位置と線の通り道を計算する。
    pub fn layout(&self, sizes: &Sizes, options: &LayoutOptions) -> Result<Layout, LayoutError> {
        let graph = input::Graph::new(self, sizes, options)?;
        let placement = place::place(&graph, options.arrangement);
        let (routes, ports) = roomy(&graph, &placement, options.arrangement);
        assemble::assemble(&graph, &placement, &routes, &ports, options.max)
    }
}

/// 線の通り道とつなぎ口を決める。つなぎ口が詰まった辺があれば、空いている辺へ線を移して、決め直す。
fn roomy(
    g: &input::Graph,
    p: &place::Placement,
    arrangement: Arrangement,
) -> (Vec<route::Route>, ports::Ports) {
    /// 決め直しの回数。
    const RETRIES: usize = 6;
    // 詰まった辺の数と、いちばん狭い間隔（狭いほど悪い）。
    let badness = |ports: &ports::Ports| {
        let least = ports
            .crowded
            .iter()
            .map(|c| c.gap)
            .fold(f64::INFINITY, f64::min);
        (ports.crowded.len(), -least)
    };
    let mut router = route::Router::new(g, p, arrangement);
    let routes = router.solve();
    let ports = ports::assign(g, p, &routes);
    let mut last = ports.crowded.clone();
    let mut best = (routes, ports);
    for _ in 0..RETRIES {
        if last.is_empty() || !router.relieve(&last) {
            break;
        }
        let routes = router.solve();
        let ports = ports::assign(g, p, &routes);
        last.clone_from(&ports.crowded);
        if badness(&ports) < badness(&best.1) {
            best = (routes, ports);
        }
    }
    best
}

/// 件数を小数にする（上限は [`crate::limits`] で小さい）。
fn real(n: usize) -> f64 {
    f64::from(u32::try_from(n).unwrap_or(u32::MAX))
}
