//! 行ヘッダ（`0x001C class=0x0010`）のペイロードの解読（トラックJTD・JTD.3）。
//!
//! # ペイロードの形
//!
//! 先頭 1 ワード（`0x0000`）の後に `[tag, n, n ワードのデータ]` が並び、`0xFFFF` で終わる。
//! 読むのは次の 2 つ。
//!
//! - `0x008F` 罫線: `[全幅, 0, ?]` に続いて、4 ワードの組
//!   `[交点の種類, 0, 横罫の種類, 区間長]`（x += 区間長 + 2）と、
//!   2 ワードの継ぎ `[横罫の種類, 区間長]`（x += 区間長 + 1）が並ぶ。
//!   **組の先頭が縦罫の位置**、横罫の種類が 0 でない区間が横罫。
//! - `0x0024` 行揃え: 1 = センタリング、2 = 右寄せ、それ以外は左揃え。
//!
//! 横方向の単位は全角の 1/4（半角の半分）。
//!
//! # 組と継ぎの切り方
//!
//! 組と継ぎは見分けるための印を持たず、並びだけでは切り方が一意に決まらない。
//! 実物では「交点の種類は 1〜0x3F・2 ワード目は 0」を満たす組で切ると原本の罫線と一致し、
//! 継ぎは横罫が途中で種類を変えるところにだけ出る。よって**継ぎの数が最少になる切り方**を
//! 後ろからの動的計画法で選ぶ（入力長に線形）。
//!
//! # 読まないもの
//!
//! 罫線の種類（細線・太線・点線）。同じヘッダ列が原本では細線にも点線にもなっており、
//! 本文ストリームには入っていない。すべて細い実線として扱う（`docs/jtd` の既知の制約）。

use crate::model::Alignment;

/// 罫線のタグ。
const TAG_RULING: u16 = 0x008f;
/// 行揃えのタグ。
const TAG_ALIGNMENT: u16 = 0x0024;
/// タグ列の終端。
const TAG_END: u16 = 0xffff;
/// 罫線データの固定部（全幅・0・?）のワード数。
const RULING_PREFIX_WORDS: usize = 3;
/// 交点の種類として受け付ける範囲（これ以外は組の先頭ではない）。
const JUNCTION_KINDS: std::ops::Range<u16> = 0x0001..0x0040;

/// 行ヘッダから読み取ったもの。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct LineHeader {
    /// 罫線（罫線行でなければ `None`）。
    pub ruling: Option<Ruling>,
    /// 行揃え。
    pub alignment: Alignment,
}

/// 1 行分の罫線。座標は一太郎の横方向の単位。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Ruling {
    /// 行の全幅。
    pub total: u32,
    /// 縦罫（または交点）の x 座標。
    pub verticals: Vec<u32>,
    /// 横罫の区間 `[x0, x1)`。
    pub horizontals: Vec<(u32, u32)>,
}

/// 行ヘッダのペイロード（`w3` から len エコーの手前まで）を読む。
pub(crate) fn decode_line_header(payload: &[u16]) -> LineHeader {
    let mut header = LineHeader::default();
    let mut index = 1;
    while let (Some(&tag), Some(&len)) = (payload.get(index), payload.get(index + 1)) {
        if tag == TAG_END {
            break;
        }
        let from = index + 2;
        let Some(data) = payload.get(from..from + usize::from(len)) else {
            break;
        };
        match tag {
            TAG_RULING => header.ruling = decode_ruling(data),
            TAG_ALIGNMENT => header.alignment = decode_alignment(data),
            _ => {}
        }
        index = from + usize::from(len);
    }
    header
}

fn decode_alignment(data: &[u16]) -> Alignment {
    match data.first() {
        Some(1) => Alignment::Center,
        Some(2) => Alignment::Right,
        _ => Alignment::Left,
    }
}

/// 罫線データを区間へ分解する。
fn decode_ruling(data: &[u16]) -> Option<Ruling> {
    let total = u32::from(*data.first()?);
    let body = data.get(RULING_PREFIX_WORDS..)?;
    let steps = cheapest_split(body);

    let mut ruling = Ruling {
        total,
        ..Ruling::default()
    };
    let mut x: u32 = 0;
    let mut index = 0;
    for step in steps {
        let (style, length, advance) = match step {
            Step::Group => {
                ruling.verticals.push(x);
                (body[index + 2], body[index + 3], 2)
            }
            Step::Continuation => (body[index], body[index + 1], 1),
        };
        let next = x.saturating_add(u32::from(length)).saturating_add(advance);
        if style != 0 {
            ruling.horizontals.push((x, next));
        }
        x = next;
        index += step.words();
    }
    Some(ruling)
}

/// 組（4 ワード）か継ぎ（2 ワード）か。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Step {
    Group,
    Continuation,
}

impl Step {
    fn words(self) -> usize {
        match self {
            Step::Group => 4,
            Step::Continuation => 2,
        }
    }
}

/// 継ぎの数が最少になる切り方を返す。切り切れない端数は捨てる。
fn cheapest_split(body: &[u16]) -> Vec<Step> {
    let len = body.len();
    // cost[i] = body[i..] を切り切ったときの継ぎの最少数（切り切れなければ None）。
    let mut cost: Vec<Option<usize>> = vec![None; len + 1];
    let mut choice: Vec<Option<Step>> = vec![None; len + 1];
    cost[len] = Some(0);
    for index in (0..len).rev() {
        if index + 4 <= len
            && body[index + 1] == 0
            && JUNCTION_KINDS.contains(&body[index])
            && cost[index + 4].is_some()
        {
            cost[index] = cost[index + 4];
            choice[index] = Some(Step::Group);
        }
        if index + 2 <= len {
            if let Some(rest) = cost[index + 2] {
                if cost[index].is_none_or(|best| rest + 1 < best) {
                    cost[index] = Some(rest + 1);
                    choice[index] = Some(Step::Continuation);
                }
            }
        }
    }

    let mut steps = Vec::new();
    let mut index = 0;
    while let Some(step) = choice.get(index).copied().flatten() {
        steps.push(step);
        index += step.words();
    }
    steps
}

#[cfg(test)]
mod tests {
    use super::{decode_line_header, Ruling};
    use crate::model::Alignment;

    /// `[0, tag, n, data…, 0xFFFF]` を組む。
    fn payload(items: &[(u16, &[u16])]) -> Vec<u16> {
        let mut out = vec![0x0000];
        for (tag, data) in items {
            out.push(*tag);
            out.push(data.len() as u16);
            out.extend_from_slice(data);
        }
        out.push(0xffff);
        out
    }

    #[test]
    fn decodes_verticals_and_horizontals() {
        // 全幅 40。x=0 に交点（横罫あり・長さ 18）、x=20 に交点（横罫あり・長さ 16）、
        // x=38 に右端の縦罫（横罫なし・長さ 0）。
        let ruling = [
            40, 0, 0, 0x26, 0, 0x24, 18, 0x26, 0, 0x24, 16, 0x22, 0, 0, 0,
        ];
        let header = decode_line_header(&payload(&[(0x008f, &ruling)]));

        assert_eq!(
            header.ruling,
            Some(Ruling {
                total: 40,
                verticals: vec![0, 20, 38],
                horizontals: vec![(0, 20), (20, 38)],
            })
        );
        assert_eq!(header.alignment, Alignment::Left);
    }

    #[test]
    fn continuation_extends_by_one_unit() {
        // 組（x=0・長さ 8 → 10）の後に継ぎ（横罫・長さ 9 → 20）、最後に縦罫だけの組。
        let ruling = [20, 0, 0, 0x26, 0, 0x24, 8, 0x24, 9, 0x22, 0, 0, 0];
        let ruling = decode_line_header(&payload(&[(0x008f, &ruling)]))
            .ruling
            .expect("罫線行");

        assert_eq!(ruling.verticals, vec![0, 20]);
        assert_eq!(ruling.horizontals, vec![(0, 10), (10, 20)]);
    }

    #[test]
    fn text_row_has_verticals_only() {
        let ruling = [40, 0, 0, 0x23, 0, 0, 18, 0x23, 0, 0, 16, 0x23, 0, 0, 0];
        let ruling = decode_line_header(&payload(&[(0x008f, &ruling)]))
            .ruling
            .expect("罫線行");

        assert_eq!(ruling.verticals, vec![0, 20, 38]);
        assert!(ruling.horizontals.is_empty());
    }

    #[test]
    fn reads_alignment() {
        for (value, expected) in [
            (0, Alignment::Left),
            (1, Alignment::Center),
            (2, Alignment::Right),
            (9, Alignment::Left),
        ] {
            let header = decode_line_header(&payload(&[(0x0024, &[value])]));
            assert_eq!(header.alignment, expected);
            assert!(header.ruling.is_none());
        }
    }

    #[test]
    fn skips_unknown_tags_and_stops_at_truncation() {
        let mut units = payload(&[(0x0020, &[6, 0, 6, 0]), (0x0024, &[1])]);
        assert_eq!(decode_line_header(&units).alignment, Alignment::Center);

        // 宣言長がペイロードを越えるタグで止まる（範囲外を読まない）。
        units = vec![0x0000, 0x0024, 0x0100, 0x0001];
        assert_eq!(decode_line_header(&units), super::LineHeader::default());
    }

    #[test]
    fn short_or_odd_ruling_data_is_bounded() {
        assert!(decode_line_header(&payload(&[(0x008f, &[10, 0])]))
            .ruling
            .is_none());
        // 切り切れない端数は捨てる。
        let ruling = decode_line_header(&payload(&[(0x008f, &[10, 0, 0, 0x23])]))
            .ruling
            .expect("全幅は読める");
        assert!(ruling.verticals.is_empty());
    }

    #[test]
    fn huge_lengths_do_not_overflow() {
        let ruling = [
            0xffff, 0, 0, 0x26, 0, 0x24, 0xffff, 0x24, 0xffff, 0x24, 0xffff,
        ];
        let ruling = decode_line_header(&payload(&[(0x008f, &ruling)]))
            .ruling
            .expect("罫線行");
        assert_eq!(ruling.horizontals.len(), 3);
    }
}
