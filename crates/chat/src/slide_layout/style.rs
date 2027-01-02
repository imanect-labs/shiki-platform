//! インラインの `style` の読み取り（長さ・色・地）。読めない値は「読めない」と返し、推測で埋めない。

use std::collections::HashMap;

/// 長さ・座標の絶対値の上限。極端な値で計算が壊れないように丸める。
const MAX_PX: f64 = 100_000.0;

/// 宣言（名前は小文字・一括指定は 4 辺へ展開した後の形・後の宣言が勝つ）。
#[derive(Debug, Default)]
pub(super) struct Decls(HashMap<String, String>);

#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum Len {
    Px(f64),
    /// 指定が無いか `auto`。
    Auto,
    /// `calc()` など、計算で読めない値。
    Unreadable,
}

impl Len {
    pub(super) fn px(self) -> Option<f64> {
        match self {
            Len::Px(v) => Some(v),
            _ => None,
        }
    }
}

const SIDES: [&str; 4] = ["top", "right", "bottom", "left"];

impl Decls {
    pub(super) fn parse(style: &str) -> Self {
        let mut map = HashMap::new();
        for decl in split_top(style, ';') {
            let Some((name, value)) = decl.split_once(':') else {
                continue;
            };
            let name = name.trim().to_ascii_lowercase();
            let value = value.trim().trim_end_matches("!important").trim();
            if name.is_empty() || value.is_empty() {
                continue;
            }
            let value = value.to_ascii_lowercase();
            match name.as_str() {
                "margin" | "padding" => {
                    for (side, v) in SIDES.iter().zip(four(&value)) {
                        map.insert(format!("{name}-{side}"), v);
                    }
                }
                "inset" => {
                    for (side, v) in SIDES.iter().zip(four(&value)) {
                        map.insert((*side).to_string(), v);
                    }
                }
                "border" => {
                    for side in SIDES {
                        map.insert(format!("border-{side}"), value.clone());
                    }
                }
                "border-width" => {
                    for (side, v) in SIDES.iter().zip(four(&value)) {
                        map.insert(format!("border-{side}"), format!("{v} solid"));
                    }
                }
                "background" => {
                    map.remove("background-color");
                    map.remove("background-image");
                    map.insert(name, value);
                }
                _ => {
                    map.insert(name, value);
                }
            }
        }
        Decls(map)
    }

    pub(super) fn get(&self, name: &str) -> Option<&str> {
        self.0.get(name).map(String::as_str)
    }

    pub(super) fn is(&self, name: &str, want: &str) -> bool {
        self.get(name) == Some(want)
    }

    pub(super) fn len(&self, name: &str, em: f64, percent_of: Option<f64>) -> Len {
        self.get(name)
            .map_or(Len::Auto, |v| length(v, em, percent_of))
    }

    /// 辺の枠線の太さ。
    pub(super) fn border(&self, side: &str) -> f64 {
        let Some(v) = self.get(&format!("border-{side}")) else {
            return 0.0;
        };
        if v.contains("none") || v.contains("hidden") {
            return 0.0;
        }
        // 太さの指定が無い `solid #ccc` は既定の 3px。
        v.split_whitespace()
            .find_map(|w| length(w, 16.0, None).px())
            .unwrap_or(3.0)
            .clamp(0.0, 200.0)
    }
}

/// 1〜4 個の値を上・右・下・左に割り当てる。
fn four(value: &str) -> [String; 4] {
    let v = split_top(value, ' ');
    let v: Vec<&str> = v.into_iter().filter(|s| !s.trim().is_empty()).collect();
    let at = |i: usize| v.get(i).map(|s| (*s).to_string());
    let top = at(0).unwrap_or_default();
    let right = at(1).unwrap_or_else(|| top.clone());
    let bottom = at(2).unwrap_or_else(|| top.clone());
    let left = at(3).unwrap_or_else(|| right.clone());
    [top, right, bottom, left]
}

/// 括弧と引用符の外の `sep` で分ける。
fn split_top(s: &str, sep: char) -> Vec<&str> {
    let mut out = Vec::new();
    let (mut depth, mut quote, mut from) = (0i32, None, 0);
    for (i, c) in s.char_indices() {
        match (quote, c) {
            (Some(q), _) if c == q => quote = None,
            (Some(_), _) => {}
            (None, '"' | '\'') => quote = Some(c),
            (None, '(') => depth += 1,
            (None, ')') => depth = (depth - 1).max(0),
            _ if c == sep && depth == 0 => {
                out.push(&s[from..i]);
                from = i + c.len_utf8();
            }
            _ => {}
        }
    }
    out.push(&s[from..]);
    out
}

pub(super) fn length(v: &str, em: f64, percent_of: Option<f64>) -> Len {
    let v = v.trim();
    if v == "auto" || v == "normal" {
        return Len::Auto;
    }
    let split = v
        .char_indices()
        .find(|&(i, c)| !(c.is_ascii_digit() || c == '.' || ((c == '-' || c == '+') && i == 0)))
        .map_or(v.len(), |(i, _)| i);
    let Some(n) = v[..split].parse::<f64>().ok().filter(|n| n.is_finite()) else {
        return Len::Unreadable;
    };
    let px = match &v[split..] {
        "px" => n,
        "" if n == 0.0 => 0.0,
        "pt" => n * 4.0 / 3.0,
        "em" => n * em,
        "rem" => n * 16.0,
        "%" => match percent_of {
            Some(base) => n / 100.0 * base,
            None => return Len::Unreadable,
        },
        _ => return Len::Unreadable,
    };
    Len::Px(px.clamp(-MAX_PX, MAX_PX))
}

/// 色（0〜255 の RGB と 0〜1 の不透明度）。
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct Rgba {
    pub(super) c: [f64; 3],
    pub(super) a: f64,
}

impl Rgba {
    pub(super) const WHITE: Rgba = Rgba {
        c: [255.0; 3],
        a: 1.0,
    };

    /// 不透明な `under` に重ねた色。
    pub(super) fn over(self, under: Rgba) -> Rgba {
        let mut c = [0.0; 3];
        for (i, v) in c.iter_mut().enumerate() {
            *v = self.c[i] * self.a + under.c[i] * (1.0 - self.a);
        }
        Rgba { c, a: 1.0 }
    }

    fn mix(self, other: Rgba, t: f64) -> Rgba {
        let mut c = [0.0; 3];
        for (i, v) in c.iter_mut().enumerate() {
            *v = self.c[i] + (other.c[i] - self.c[i]) * t;
        }
        Rgba {
            c,
            a: self.a + (other.a - self.a) * t,
        }
    }

    pub(super) fn hex(self) -> String {
        let [r, g, b] = self.c.map(|v| v.round().clamp(0.0, 255.0) as u8);
        format!("#{r:02x}{g:02x}{b:02x}")
    }

    fn luminance(self) -> f64 {
        let [r, g, b] = self.c.map(|v| {
            let v = (v / 255.0).clamp(0.0, 1.0);
            if v <= 0.040_45 {
                v / 12.92
            } else {
                ((v + 0.055) / 1.055).powf(2.4)
            }
        });
        0.2126 * r + 0.7152 * g + 0.0722 * b
    }

    /// WCAG のコントラスト比（1〜21・どちらも不透明として読む）。
    pub(super) fn contrast(self, other: Rgba) -> f64 {
        let (a, b) = (self.luminance(), other.luminance());
        (a.max(b) + 0.05) / (a.min(b) + 0.05)
    }
}

const NAMED: &[(&str, u32)] = &[
    ("white", 0xff_ffff),
    ("black", 0),
    ("red", 0xff_0000),
    ("green", 0x00_8000),
    ("blue", 0x00_00ff),
    ("gray", 0x80_8080),
    ("grey", 0x80_8080),
    ("navy", 0x00_0080),
    ("orange", 0xff_a500),
    ("yellow", 0xff_ff00),
    ("silver", 0xc0_c0c0),
];

pub(super) fn color(v: &str) -> Option<Rgba> {
    let v = v.trim();
    if v == "transparent" {
        return Some(Rgba {
            c: [0.0; 3],
            a: 0.0,
        });
    }
    if let Some(hex) = v.strip_prefix('#') {
        if !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        let full: String = match hex.len() {
            3 | 4 => hex.chars().flat_map(|c| [c, c]).collect(),
            6 | 8 => hex.to_string(),
            _ => return None,
        };
        let at = |i: usize| u8::from_str_radix(&full[i..i + 2], 16).ok().map(f64::from);
        return Some(Rgba {
            c: [at(0)?, at(2)?, at(4)?],
            a: if full.len() == 8 { at(6)? / 255.0 } else { 1.0 },
        });
    }
    if let Some((name, args)) = v.split_once('(') {
        let args: Vec<&str> = args
            .trim_end_matches(')')
            .split([',', ' ', '/'])
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .collect();
        let num = |i: usize, full: f64| {
            let s = args.get(i)?;
            let n = match s.strip_suffix('%') {
                Some(p) => p.parse::<f64>().ok()? / 100.0 * full,
                None => s.trim_end_matches("deg").parse::<f64>().ok()?,
            };
            n.is_finite().then_some(n)
        };
        let a = if args.len() > 3 { num(3, 1.0)? } else { 1.0 }.clamp(0.0, 1.0);
        return match name {
            "rgb" | "rgba" => Some(Rgba {
                c: [num(0, 255.0)?, num(1, 255.0)?, num(2, 255.0)?].map(|v| v.clamp(0.0, 255.0)),
                a,
            }),
            "hsl" | "hsla" => Some(Rgba {
                c: hsl(num(0, 360.0)?, num(1, 1.0)?, num(2, 1.0)?),
                a,
            }),
            _ => None,
        };
    }
    NAMED.iter().find(|(n, _)| *n == v).map(|(_, rgb)| Rgba {
        c: [16, 8, 0].map(|s| f64::from((rgb >> s) & 0xff)),
        a: 1.0,
    })
}

fn hsl(h: f64, s: f64, l: f64) -> [f64; 3] {
    let (s, l) = (s.clamp(0.0, 1.0), l.clamp(0.0, 1.0));
    let a = s * l.min(1.0 - l);
    [0.0, 8.0, 4.0].map(|n| {
        let k = (n + h.rem_euclid(360.0) / 30.0) % 12.0;
        255.0 * (l - a * (k - 3.0).min(9.0 - k).clamp(-1.0, 1.0))
    })
}

/// 箱の地。
#[derive(Debug, Clone, PartialEq)]
pub(super) enum Fill {
    Solid(Rgba),
    /// 線形グラデーション（角度と、位置 0〜1 の色）。
    Linear(f64, Vec<(f64, Rgba)>),
    /// 画像・読めないグラデーションなど、色の分からない地。
    Unknown,
}

impl Fill {
    /// 幅 w・高さ h の箱の中の点（左上からの px）の色。
    pub(super) fn at(&self, x: f64, y: f64, w: f64, h: f64) -> Option<Rgba> {
        match self {
            Fill::Solid(c) => Some(*c),
            Fill::Unknown => None,
            Fill::Linear(deg, stops) => {
                let rad = deg.to_radians();
                let (dx, dy) = (rad.sin(), -rad.cos());
                let len = (w * dx).abs() + (h * dy).abs();
                let t = if len > 0.0 {
                    ((x - w / 2.0) * dx + (y - h / 2.0) * dy) / len + 0.5
                } else {
                    0.5
                };
                let after = stops.iter().position(|(p, _)| *p >= t);
                match after {
                    Some(0) => Some(stops[0].1),
                    None => stops.last().map(|s| s.1),
                    Some(i) => {
                        let ((p0, c0), (p1, c1)) = (stops[i - 1], stops[i]);
                        Some(c0.mix(c1, (t - p0) / (p1 - p0).max(1e-6)))
                    }
                }
            }
        }
    }
}

/// 宣言から地を読む。地が無ければ（透明を含む）None。
pub(super) fn fill(d: &Decls) -> Option<Fill> {
    if let Some(image) = d
        .get("background-image")
        .or_else(|| d.get("background"))
        .filter(|v| v.contains("gradient(") || v.contains("url("))
    {
        return Some(linear(image).unwrap_or(Fill::Unknown));
    }
    let v = d.get("background-color").or_else(|| d.get("background"))?;
    if v == "none" || v == "transparent" || v == "0" || v == "inherit" || v == "initial" {
        return None;
    }
    match color(v) {
        Some(c) if c.a < 0.03 => None,
        Some(c) => Some(Fill::Solid(c)),
        None => Some(Fill::Unknown),
    }
}

fn linear(v: &str) -> Option<Fill> {
    let args = v.strip_prefix("linear-gradient(")?.strip_suffix(')')?;
    let parts = split_top(args, ',');
    let mut deg = 180.0;
    let mut stops: Vec<(Option<f64>, Rgba)> = Vec::new();
    for (i, part) in parts.iter().enumerate() {
        let part = part.trim();
        if i == 0 {
            if let Some(n) = part.strip_suffix("deg").and_then(|n| n.parse::<f64>().ok()) {
                deg = n;
                continue;
            }
            if let Some(to) = part.strip_prefix("to ") {
                deg = match to.trim() {
                    "top" => 0.0,
                    "right" => 90.0,
                    "bottom" => 180.0,
                    "left" => 270.0,
                    "top right" | "right top" => 45.0,
                    "bottom right" | "right bottom" => 135.0,
                    "bottom left" | "left bottom" => 225.0,
                    "top left" | "left top" => 315.0,
                    _ => return None,
                };
                continue;
            }
        }
        let words = split_top(part, ' ');
        let pos = words
            .last()
            .filter(|_| words.len() > 1)
            .and_then(|w| w.strip_suffix('%'))
            .and_then(|n| n.parse::<f64>().ok());
        let c = if pos.is_some() {
            part[..part.rfind(' ')?].trim()
        } else {
            part
        };
        stops.push((pos.map(|p| p / 100.0), color(c)?));
    }
    let n = stops.len();
    if n < 2 || !deg.is_finite() {
        return None;
    }
    let mut last = 0.0f64;
    let stops = stops
        .into_iter()
        .enumerate()
        .map(|(i, (p, c))| {
            last = p
                .filter(|p| p.is_finite())
                .unwrap_or(i as f64 / (n - 1) as f64)
                .max(last);
            (last, c)
        })
        .collect();
    Some(Fill::Linear(deg, stops))
}
