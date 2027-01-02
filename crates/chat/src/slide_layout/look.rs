//! 要素の既定と `style` から決まる見た目と余白（描画の CSS の既定に合わせる）。

use super::flow::{Align, Engine, Inherit, LineHeight};
use super::style::{color, length, Decls, Len};

/// style の長さで、読めない値を拾って 0 とみなす。
fn or_zero(l: Len, bad: &mut bool) -> f64 {
    match l {
        Len::Px(v) => v,
        Len::Auto => 0.0,
        Len::Unreadable => {
            *bad = true;
            0.0
        }
    }
}

impl Engine<'_> {
    /// 継承する見た目を、要素の既定と style で更新する。
    pub(super) fn inherit(&mut self, tag: &str, d: &Decls, s: &mut Inherit) -> bool {
        let mut bad = false;
        let (size, line, bold) = match tag {
            "h1" => (Some(48.0), Some(1.25), true),
            "h2" => (Some(32.0), Some(1.4), true),
            "h3" => (Some(22.0), Some(1.45), true),
            "h4" => (Some(18.0), Some(1.5), true),
            "table" if !self.reset => (Some(16.0), Some(1.6), s.bold),
            "table" => (None, Some(1.2), s.bold),
            "pre" => (Some(15.0), Some(1.6), s.bold),
            "th" if !self.reset => (None, None, true),
            "strong" | "b" => (None, None, true),
            _ => (None, None, s.bold),
        };
        s.size = size.unwrap_or(s.size);
        s.bold = bold;
        if let Some(l) = line {
            s.line = LineHeight::Times(l);
        }
        if tag.len() == 2 && tag.starts_with('h') && tag != "hr" {
            s.color = None;
        }
        s.pre |= tag == "pre";
        if d.get("font").is_some() {
            bad = true;
        }
        match d.len("font-size", s.size, Some(s.size)) {
            Len::Px(v) => s.size = v.clamp(0.0, 2_000.0),
            Len::Auto => {}
            Len::Unreadable => bad = true,
        }
        if let Some(w) = d.get("font-weight") {
            s.bold = w == "bold" || w == "bolder" || w.parse::<f64>().is_ok_and(|n| n >= 600.0);
        }
        if let Some(l) = d.get("line-height") {
            match l.parse::<f64>() {
                Ok(n) if n.is_finite() => s.line = LineHeight::Times(n.clamp(0.0, 20.0)),
                _ => match length(l, s.size, Some(s.size)) {
                    Len::Px(v) => s.line = LineHeight::Px(v.max(0.0)),
                    Len::Auto => s.line = LineHeight::Times(1.4),
                    Len::Unreadable => bad = true,
                },
            }
        }
        match d.len("letter-spacing", s.size, None) {
            Len::Px(v) => s.spacing = v.clamp(-50.0, 500.0),
            Len::Auto => {}
            Len::Unreadable => bad = true,
        }
        s.align = match d.get("text-align") {
            Some("center") => Align::Center,
            Some("right" | "end") => Align::Right,
            Some("left" | "start" | "justify") => Align::Left,
            _ => s.align,
        };
        match d.get("white-space") {
            Some("nowrap") => s.nowrap = true,
            Some("pre") => (s.nowrap, s.pre) = (true, true),
            Some("normal") => (s.nowrap, s.pre) = (false, false),
            Some("pre-wrap" | "pre-line") => s.pre = true,
            _ => {}
        }
        if let Some(c) = d.get("color") {
            if c != "inherit" {
                s.color = color(c);
            }
        }
        if let Some(o) = d.get("opacity").and_then(|o| o.parse::<f64>().ok()) {
            s.opacity *= o.clamp(0.0, 1.0);
        }
        if let Some(z) = d.get("z-index").and_then(|z| z.parse::<i64>().ok()) {
            if s.z == 0 {
                s.z = z;
            }
        }
        bad
    }

    pub(super) fn margins(
        &self,
        tag: &str,
        d: &Decls,
        size: f64,
        w: f64,
        bad: &mut bool,
    ) -> [f64; 4] {
        let bottom = match tag {
            _ if self.reset && tag != "pre" => 0.0,
            "h1" => 24.0,
            "h2" => 20.0,
            "h3" => 8.0,
            "h4" | "li" => 6.0,
            "p" | "ul" | "ol" => 10.0,
            "table" | "blockquote" | "pre" => 16.0,
            _ => 0.0,
        };
        let mut get =
            |side: &str, default: f64| match d.len(&format!("margin-{side}"), size, Some(w)) {
                Len::Auto => default,
                l => or_zero(l, bad),
            };
        [
            get("top", 0.0),
            get("right", 0.0),
            get("bottom", bottom),
            get("left", 0.0),
        ]
    }

    /// 内側の余白と枠線を足した厚み（上・右・下・左）。
    pub(super) fn insets(
        &self,
        tag: &str,
        d: &Decls,
        size: f64,
        w: f64,
        bad: &mut bool,
    ) -> [f64; 4] {
        let default = match tag {
            "ul" | "ol" => [0.0, 0.0, 0.0, 1.3 * size],
            "li" => [0.0, 0.0, 0.0, 0.2 * size],
            "th" | "td" if !self.reset => [12.0, 16.0, 12.0, 16.0],
            "blockquote" => [4.0, 0.0, 4.0, 34.0],
            "pre" => [16.0, 20.0, 16.0, 20.0],
            _ => [0.0; 4],
        };
        let mut out = [0.0; 4];
        for (i, side) in ["top", "right", "bottom", "left"].iter().enumerate() {
            let pad = match d.len(&format!("padding-{side}"), size, Some(w)) {
                Len::Auto => default[i],
                l => or_zero(l, bad),
            };
            out[i] = pad.clamp(0.0, 5_000.0) + d.border(side);
        }
        out
    }
}
