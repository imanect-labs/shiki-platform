//! `GET /me/notifications` の `cursor`（[`super::me_notifications`]）。
//!
//! 取得済みの範囲はサーバーに残さず、この値で受け渡す。入れるのは DB の時点（スナップショットと時刻）と、読みかけの
//! ページの位置。位置は認可で落ちた候補を指すことがあるので、利用者（テナント・組織・id）に束縛して暗号化し、
//! 長さもそろえる（[`seal`]・`data::DataStore::seal_list_cursor`）。復号できない値は 400。
//!
//! 平文の形は `3.<済んだ時点>.<読みかけの時点>.<位置>.<詰め物>`（中の 2 つは空があり得る）。

use authz::AuthContext;
use chrono::{DateTime, Duration, Utc};
use storage::{CommitPoint, TxSnapshot};
use uuid::Uuid;

use crate::error::ApiError;

const VERSION: &str = "3";
/// 続きを使える期間（日）。過ぎたら初めて聞いたときと同じに扱う。
const MAX_AGE_DAYS: i64 = 7;
/// 封をする前の長さ。いつもこの長さまで詰める（読みかけの位置があるかを、暗号文の長さから推せないように）。封をした
/// 後の上限 4,096 字に収まる。
const LEN: usize = 3_000;
/// 時点 1 つの長さの上限（2 つとページの位置を合わせて [`LEN`] に収まる）。
const MAX_POINT: usize = 1_400;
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
    /// 範囲のどの候補よりも前（範囲ごとに 1 度だけ数える種別の直後）。
    pub(super) const START: EventPos = EventPos {
        at: DateTime::UNIX_EPOCH,
        rank: 0,
        id: Uuid::nil(),
    };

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
    now: &CommitPoint,
) -> Result<String, ApiError> {
    // 書き込み中の Tx が極端に多いときだけ起きる。読みかけの位置の有無に依らず、今の時点だけで決める（`cursor` に
    // 入る時点は、どれも一度ここを通っている）。
    if point_text(now).len() > MAX_POINT {
        return Err(ApiError::ServiceUnavailable(
            "notifications: 書き込み中のトランザクションが多すぎます".into(),
        ));
    }
    Ok(data.seal_list_cursor(
        data::ListCursorKind::Notifications,
        ctx.tenant_id(),
        &scope(ctx),
        &cursor.encode(),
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

fn micros(text: &str) -> Option<DateTime<Utc>> {
    let n: i64 = text.parse().ok()?;
    (0..=MAX_MICROS)
        .contains(&n)
        .then(|| DateTime::from_timestamp_micros(n))
        .flatten()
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
        }
    }

    /// 形が合わなければ `None`（呼び出し側は 400）。
    fn decode(text: &str) -> Option<Self> {
        if text.len() > LEN {
            return None;
        }
        let parts: Vec<&str> = text.split('.').collect();
        let [VERSION, after, upto, pos, pad] = parts[..] else {
            return None;
        };
        let page = match (upto, pos) {
            ("", "") => None,
            _ => Some((parse_point(upto)?, parse_pos(pos)?)),
        };
        pad.bytes().all(|b| b == b'0').then_some(Cursor {
            after: parse_point(after)?,
            page,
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
        let text = format!("{VERSION}.{}.{upto}.{pos}.", point_text(&self.after));
        format!("{text:0<LEN$}")
    }

    /// 続きとして使えるか。古すぎる続き・DB が今より先の位置（復元で位置が戻った）は使えない。
    pub(super) fn usable(&self, now: &CommitPoint) -> bool {
        let reached = |p: &CommitPoint| p.snapshot.xmax() <= now.snapshot.xmax();
        self.after.at >= now.at - Duration::days(MAX_AGE_DAYS)
            && reached(&self.after)
            && self.page.as_ref().is_none_or(|(p, _)| reached(p))
    }

    /// `now` までの出来事を読み終えたか。スナップショットが同じなら、間に確定した行は無い（時刻だけが進む）。
    pub(super) fn caught_up(&self, now: &CommitPoint) -> bool {
        self.page.is_none() && self.after.snapshot == now.snapshot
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
        let plain = c.encode().len();
        c.page = Some((
            point(1_700_000_000_000_009, 130, 130, vec![]),
            EventPos {
                at: DateTime::from_timestamp_micros(1_700_000_000_000_005).unwrap(),
                rank: 2,
                id: Uuid::from_u128(7),
            },
        ));
        assert_eq!(c.encode().len(), plain, "読みかけの有無で長さが変わらない");
        assert_eq!(Cursor::decode(&c.encode()), Some(c));
    }

    /// 時点の長さが上限いっぱいでも、読みかけの位置まで入り、長さは変わらない。
    #[test]
    fn the_length_is_fixed_up_to_the_largest_points() {
        let base = 9_000_000_000;
        let busy = |n: i64| {
            let running = (0..n).map(|i| base + i * 7_000).collect();
            point(1_700_000_000_000_001, base, base + n * 7_000 + 1, running)
        };
        let n = (1..).find(|n| point_text(&busy(n + 1)).len() > MAX_POINT);
        let largest = busy(n.unwrap());
        let mut c = Cursor::start(largest.clone());
        assert_eq!(c.encode().len(), LEN);
        c.page = Some((
            largest,
            EventPos {
                at: DateTime::from_timestamp_micros(MAX_MICROS).unwrap(),
                rank: u8::MAX,
                id: Uuid::max(),
            },
        ));
        let text = c.encode();
        assert_eq!(text.len(), LEN);
        assert_eq!(Cursor::decode(&text), Some(c));
    }

    #[test]
    fn malformed_text_is_refused() {
        let good = Cursor::start(point(2, 100, 120, vec![100])).encode();
        assert!(good.starts_with("3.2-1-100-20-0...000"));
        assert!(Cursor::decode("3.2-1-100-20-0...").is_some());
        for text in [
            "",
            "x",
            "3....",
            "2.2-1-100-20-0...",
            "3.2-1-0-20-0...",
            "3.2-1-100-20-99...",
            "3.2-1-9223372036854775807-20-0...",
            "3.2-1-100-20-0-1...",
            "3.-1-1-100-20-0...",
            "3.2-1-100-20-0...0x",
            "3.2-1-100-20-0.2-1-100-20-..",
        ] {
            assert_eq!(Cursor::decode(text), None, "{text}");
        }
        assert_eq!(Cursor::decode(&format!("{good}{}", "0".repeat(LEN))), None);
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

    /// 間に何も確定していなければ、時刻が進んでいても読み終えている。読みかけのページがあれば続きを読む。
    #[test]
    fn an_unchanged_snapshot_has_nothing_to_read() {
        let mut c = Cursor::start(point(2, 100, 120, vec![100]));
        assert!(c.caught_up(&point(9, 100, 120, vec![100])));
        assert!(!c.caught_up(&point(9, 100, 120, vec![])));
        assert!(!c.caught_up(&point(9, 100, 121, vec![100])));
        c.page = Some((c.after.clone(), EventPos::START));
        assert!(!c.caught_up(&point(9, 100, 120, vec![100])));
    }
}
