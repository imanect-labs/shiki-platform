//! 本人への知らせの「続きの位置」（[`super::me_notifications`]）。
//!
//! サーバーは既読を持たず、どこまで聞いたかは呼び出し側がこの文字列で持つ。中身は DB の時点（トランザクションの
//! 見え方）、ページの位置、チャットの承認待ちの指紋。ページの位置と指紋は**本人に見えない候補のものでもあり得る**ので、
//! 外へ出すときは本人（テナント・組織・id）に束縛して暗号化する（[`seal`]・`data::DataStore::seal_list_cursor`）。
//! 別の人の続き・改竄・別の鍵の続きは読めない（400）。
//!
//! 封の中の形は `2.<前の時点>.<今の時点>.<ページの位置>.<指紋の並び>`（後ろの 3 つは空があり得る）。

use authz::AuthContext;
use chrono::{DateTime, Duration, Utc};
use sha2::{Digest, Sha256};
use storage::{CommitPoint, TxSnapshot};
use uuid::Uuid;

use crate::error::ApiError;

const VERSION: &str = "2";
/// 続きを使える期間（日）。過ぎたら初めて聞いたときと同じに扱う。
const MAX_AGE_DAYS: i64 = 7;
/// 覚えておくチャットの承認待ちの数（候補の上限 50 より多く取り、待ちを抜けた直後のものも残す）。
const MAX_SEEN: usize = 64;
/// 封をする前の長さの上限（封をした後の上限 4,096 字に収まる長さ）。
const MAX_LEN: usize = 3_000;
/// 時刻として受け取る範囲（マイクロ秒・1970〜2100 年）。
const MAX_MICROS: i64 = 4_102_444_800_000_000;

/// できごとの並びの中の位置（時刻・種類の順番・id）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct EventPos {
    pub at: DateTime<Utc>,
    pub rank: u8,
    pub id: Uuid,
}

impl EventPos {
    /// 順番が `rank` の種類だけを（時刻, id）で引くときの、この位置の後ろの始まり。
    pub(super) fn for_rank(self, rank: u8) -> (DateTime<Utc>, Uuid) {
        let id = match rank.cmp(&self.rank) {
            std::cmp::Ordering::Less => Uuid::max(),
            std::cmp::Ordering::Equal => self.id,
            std::cmp::Ordering::Greater => Uuid::nil(),
        };
        (self.at, id)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Cursor {
    /// ここまでは知らせた。
    pub after: CommitPoint,
    /// 読みかけのページ（範囲の終わりと、その中の位置）。
    pub page: Option<(CommitPoint, EventPos)>,
    /// 知らせ済みのチャットの承認待ちの指紋（新しい順）。
    seen: Vec<String>,
}

fn digest(parts: &[&str]) -> String {
    let mut h = Sha256::new();
    for p in parts {
        h.update((p.len() as u64).to_be_bytes());
        h.update(p.as_bytes());
    }
    h.finalize().iter().take(8).fold(String::new(), |s, b| {
        use std::fmt::Write as _;
        let mut s = s;
        // String への書き込みは失敗しない。
        write!(s, "{b:02x}").ok();
        s
    })
}

/// 続きを使ってよい人（封の束縛）。長さで区切るので、組織と id の境目をずらしても同じにならない。
fn scope(ctx: &AuthContext) -> String {
    format!("{}:{}:{}", ctx.org().len(), ctx.org(), ctx.principal().id)
}

/// 本人に束縛して暗号化する。
pub(super) fn seal(
    data: &data::DataStore,
    ctx: &AuthContext,
    cursor: &Cursor,
) -> Result<String, ApiError> {
    let raw = cursor.encode();
    // 実行中の Tx が極端に多いときだけ起きる。読めない続きを渡すと間のできごとを失うので、渡さずに聞き直してもらう。
    if raw.len() > MAX_LEN {
        return Err(ApiError::ServiceUnavailable(
            "notifications: 続きの位置が長すぎます".into(),
        ));
    }
    Ok(data.seal_list_cursor(
        data::ListCursorKind::Notifications,
        ctx.tenant_id(),
        &scope(ctx),
        &raw,
    )?)
}

/// [`seal`] の逆。読めない続きは 400（`cursor_invalid`）。
pub(super) fn open(
    data: &data::DataStore,
    ctx: &AuthContext,
    token: &str,
) -> Result<Cursor, ApiError> {
    let raw = data.open_list_cursor(
        data::ListCursorKind::Notifications,
        ctx.tenant_id(),
        &scope(ctx),
        token,
    )?;
    Cursor::decode(&raw).ok_or_else(|| ApiError::invalid_input("cursor が不正です"))
}

/// チャットの承認待ちの指紋（同じ呼び出しは、ワーカーが取り直して待ち直しても同じ）。
pub(super) fn approval_mark(run_id: Uuid, tool_call_id: &str) -> String {
    digest(&[&run_id.to_string(), tool_call_id])
}

fn micros(text: &str) -> Option<DateTime<Utc>> {
    let n: i64 = text.parse().ok()?;
    (0..=MAX_MICROS)
        .contains(&n)
        .then(|| DateTime::from_timestamp_micros(n))
        .flatten()
}

fn is_mark(s: &str) -> bool {
    s.len() == 16 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// `<時刻>-<下限>-<xmin>-<xmax の差>-<実行中の差>_<…>`（xmax の差は xmin から、実行中の差は 1 つ前から）。
fn point_text(p: &CommitPoint) -> String {
    let base = p.snapshot.xmin();
    let mut before = base;
    let running: Vec<String> = p
        .snapshot
        .running()
        .iter()
        .map(|x| {
            let gap = x - before;
            before = *x;
            gap.to_string()
        })
        .collect();
    format!(
        "{}-{}-{base}-{}-{}",
        p.at.timestamp_micros(),
        p.floor.timestamp_micros(),
        p.snapshot.xmax() - base,
        running.join("_")
    )
}

fn parse_point(text: &str) -> Option<CommitPoint> {
    let mut parts = text.split('-');
    let at = micros(parts.next()?)?;
    let floor = micros(parts.next()?)?;
    let base: i64 = parts.next()?.parse().ok()?;
    let xmax = base.checked_add(parts.next()?.parse().ok()?)?;
    let mut before = base;
    let running = parts
        .next()?
        .split('_')
        .filter(|s| !s.is_empty())
        .map(|s| {
            before = before.checked_add(s.parse().ok()?)?;
            Some(before)
        })
        .collect::<Option<Vec<i64>>>()?;
    if parts.next().is_some() {
        return None;
    }
    Some(CommitPoint {
        snapshot: TxSnapshot::new(base, xmax, running)?,
        at,
        floor,
    })
}

fn parse_pos(text: &str) -> Option<EventPos> {
    let mut parts = text.split('-');
    let pos = EventPos {
        at: micros(parts.next()?)?,
        rank: parts.next()?.parse().ok()?,
        id: Uuid::try_parse(parts.next()?).ok()?,
    };
    parts.next().is_none().then_some(pos)
}

impl Cursor {
    /// `now` までを知らせた位置。
    pub(super) fn start(now: CommitPoint) -> Self {
        Cursor {
            after: now,
            page: None,
            seen: Vec::new(),
        }
    }

    /// 形が合わなければ `None`（呼び出し側は 400）。
    fn decode(text: &str) -> Option<Self> {
        if text.len() > MAX_LEN {
            return None;
        }
        let parts: Vec<&str> = text.split('.').collect();
        let [VERSION, after, upto, pos, seen] = parts[..] else {
            return None;
        };
        let page = match (upto, pos) {
            ("", "") => None,
            _ => Some((parse_point(upto)?, parse_pos(pos)?)),
        };
        let seen: Vec<String> = seen
            .split('-')
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect();
        let after = parse_point(after)?;
        (seen.len() <= MAX_SEEN && seen.iter().all(|s| is_mark(s))).then_some(Cursor {
            after,
            page,
            seen,
        })
    }

    fn encode(&self) -> String {
        let (upto, pos) = self.page.as_ref().map_or_else(
            || (String::new(), String::new()),
            |(p, e)| {
                (
                    point_text(p),
                    format!("{}-{}-{}", e.at.timestamp_micros(), e.rank, e.id.simple()),
                )
            },
        );
        format!(
            "{VERSION}.{}.{upto}.{pos}.{}",
            point_text(&self.after),
            self.seen.join("-")
        )
    }

    /// 続きとして使えるか。古すぎる続き・DB が今より先の位置（復元で位置が戻った）は使えない。
    pub(super) fn usable(&self, now: &CommitPoint) -> bool {
        let reached = |p: &CommitPoint| p.snapshot.xmax() <= now.snapshot.xmax();
        self.after.at >= now.at - Duration::days(MAX_AGE_DAYS)
            && reached(&self.after)
            && self.page.as_ref().is_none_or(|(p, _)| reached(p))
    }

    pub(super) fn has_seen(&self, mark: &str) -> bool {
        self.seen.iter().any(|s| s == mark)
    }

    /// いま待っているもの（`marks`）を先頭に置き、空きの分だけ前から覚えていたものを残す。
    pub(super) fn remember(&mut self, marks: Vec<String>) {
        let old = std::mem::take(&mut self.seen);
        let kept: Vec<String> = old.into_iter().filter(|s| !marks.contains(s)).collect();
        self.seen = marks.into_iter().chain(kept).take(MAX_SEEN).collect();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn point(at: i64, xmin: i64, xmax: i64, running: Vec<i64>) -> CommitPoint {
        CommitPoint {
            snapshot: TxSnapshot::new(xmin, xmax, running).unwrap(),
            at: DateTime::from_timestamp_micros(at).unwrap(),
            floor: DateTime::from_timestamp_micros(at / 2).unwrap(),
        }
    }

    #[test]
    fn round_trips_with_and_without_a_page() {
        let mut c = Cursor::start(point(1_700_000_000_000_001, 100, 120, vec![100, 111, 119]));
        assert_eq!(Cursor::decode(&c.encode()), Some(c.clone()));
        c.remember(vec![approval_mark(Uuid::nil(), "tc-1")]);
        c.page = Some((
            point(1_700_000_000_000_009, 130, 130, vec![]),
            EventPos {
                at: DateTime::from_timestamp_micros(1_700_000_000_000_005).unwrap(),
                rank: 2,
                id: Uuid::from_u128(7),
            },
        ));
        assert_eq!(Cursor::decode(&c.encode()), Some(c));
    }

    /// 書き込み中の Tx が 200 ずつあり、指紋が上限まで並んでも、封をした後に読める長さに収まる。
    #[test]
    fn a_crowded_cursor_still_fits() {
        let base = 9_000_000_000;
        let running: Vec<i64> = (0..200).map(|i| base + i * 7).collect();
        let busy = || point(1_700_000_000_000_001, base, base + 5_000, running.clone());
        let mut c = Cursor::start(busy());
        c.remember((0..MAX_SEEN).map(|i| format!("{i:016x}")).collect());
        c.page = Some((
            busy(),
            EventPos {
                at: DateTime::from_timestamp_micros(1_700_000_000_000_005).unwrap(),
                rank: 2,
                id: Uuid::max(),
            },
        ));
        let text = c.encode();
        assert!(text.len() <= MAX_LEN, "{}", text.len());
        assert_eq!(Cursor::decode(&text), Some(c));
    }

    #[test]
    fn malformed_text_is_refused() {
        let good = Cursor::start(point(2, 100, 120, vec![100])).encode();
        assert_eq!(good, "2.2-1-100-20-0...");
        for text in [
            "",
            "x",
            "2....",
            "1.2-1-100-20-0...",
            "2.2-1-0-20-0...",
            "2.2-1-100-20-99...",
            "2.2-1-9223372036854775807-20-0...",
            "2.2-1-100-20-0-1...",
            "2.-1-1-100-20-0...",
            "2.2-1-100-20-0...zz",
            "2.2-1-100-20-0.2-1-100-20-..",
        ] {
            assert_eq!(Cursor::decode(text), None, "{text}");
        }
        assert_eq!(
            Cursor::decode(&format!("{good}{}", "a".repeat(MAX_LEN))),
            None
        );
    }

    #[test]
    fn stale_and_future_positions_are_not_resumed() {
        let day = 86_400_000_000;
        let now = point(100 * day, 500, 500, vec![]);
        let at = |days: i64, x: i64| Cursor::start(point(days * day, x, x, vec![]));
        assert!(at(99, 400).usable(&now));
        assert!(!at(92, 400).usable(&now));
        assert!(!at(99, 501).usable(&now));
    }

    #[test]
    fn remembers_current_marks_first_within_the_limit() {
        let mut c = Cursor::start(point(1, 1, 1, vec![]));
        let marks = |r: std::ops::Range<usize>| r.map(|i| format!("{i:016x}")).collect::<Vec<_>>();
        c.remember(marks(0..50));
        c.remember(marks(40..90));
        assert_eq!(c.seen.len(), MAX_SEEN);
        assert!(marks(40..90).iter().all(|m| c.has_seen(m)));
        assert!(c.has_seen(&marks(0..1)[0]) && !c.has_seen(&marks(39..40)[0]));
    }
}
