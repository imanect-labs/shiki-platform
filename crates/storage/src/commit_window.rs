//! 「前に見た後に確定した行」を取りこぼさず二重にもせずに引くための、DB のスナップショットの範囲。
//!
//! 時刻（`now()` は Tx の開始）で続きを引くと、先に始まって後から確定した行が続きの位置より前に現れて抜ける。
//! スナップショットなら「前の位置では見えず、今の位置では見える」で確定の順に依らず判定できる。SQL の側は
//! `shiki_committed_between(行の xmin, 前::pg_snapshot, 今::pg_snapshot)`（migration 0183）。
//!
//! 使える行の条件: できごとの後に書き換えない行であること（書き換えると xmin が進み、もう一度範囲に入る）。

use std::fmt;

use chrono::{DateTime, Duration, Utc};
use sqlx::PgPool;

/// 時刻の下限に取る余裕（[`CommitPoint::floor`]）。下限は実行中の Tx の開始時刻から決めるので、これは DB の時計の
/// 戻りに備える分。
const FLOOR_MARGIN_MINUTES: i64 = 60;

/// `pg_snapshot`（実行中の最小の xid・次に払い出す xid・実行中の xid の昇順）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TxSnapshot {
    xmin: i64,
    xmax: i64,
    running: Vec<i64>,
}

impl TxSnapshot {
    /// 値の決まり（PostgreSQL の `pg_snapshot` の入力と同じ）を確かめて組む。外から来た値もここを通す。
    #[must_use]
    pub fn new(xmin: i64, xmax: i64, running: Vec<i64>) -> Option<Self> {
        let ordered = running.windows(2).all(|w| w[0] < w[1]);
        let inside = running.iter().all(|x| (xmin..xmax).contains(x));
        (xmin > 0 && xmin <= xmax && ordered && inside).then_some(TxSnapshot {
            xmin,
            xmax,
            running,
        })
    }

    /// PostgreSQL の文字の形（`xmin:xmax:xid,xid`）から読む。
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        let mut parts = text.split(':');
        let (xmin, xmax, list) = (parts.next()?, parts.next()?, parts.next()?);
        if parts.next().is_some() {
            return None;
        }
        let running = list
            .split(',')
            .filter(|s| !s.is_empty())
            .map(|s| s.parse().ok())
            .collect::<Option<Vec<i64>>>()?;
        Self::new(xmin.parse().ok()?, xmax.parse().ok()?, running)
    }

    #[must_use]
    pub fn xmin(&self) -> i64 {
        self.xmin
    }

    #[must_use]
    pub fn xmax(&self) -> i64 {
        self.xmax
    }

    #[must_use]
    pub fn running(&self) -> &[i64] {
        &self.running
    }
}

impl fmt::Display for TxSnapshot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let running: Vec<String> = self.running.iter().map(ToString::to_string).collect();
        write!(f, "{}:{}:{}", self.xmin, self.xmax, running.join(","))
    }
}

/// ある時点（スナップショットと DB の時刻）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommitPoint {
    pub snapshot: TxSnapshot,
    pub at: DateTime<Utc>,
    /// この時点より後に確定する行の時刻（`now()` = Tx の開始）の下限。このとき実行中だった Tx のうち、いちばん
    /// 先に始まったものの開始時刻まで下げてあるので、どれだけ長い Tx の行も索引の範囲から外れない。別のロールの
    /// Tx は開始時刻を読めないので、1 つでも動いていれば下限を置かない（1970 年）。
    pub floor: DateTime<Utc>,
}

impl CommitPoint {
    /// いまの時点を読む（行は読まない）。
    pub async fn now(db: &PgPool) -> Result<Self, sqlx::Error> {
        Self::read(db, Duration::minutes(FLOOR_MARGIN_MINUTES)).await
    }

    async fn read(db: &PgPool, margin: Duration) -> Result<Self, sqlx::Error> {
        // 順番が要る: 先に実行中の Tx の開始時刻、後からスナップショット。スナップショットで実行中の Tx は、先の文の
        // ときに始まっていれば開始時刻に入り、まだなら先の文の時刻より後に始まっている。
        //
        // 別のロールのセッションは、権限が無ければ `xact_start` が NULL になる。Tx の中かは、誰でも読める pg_locks で
        // 分かる（Tx は必ず自分の virtualxid のロックを持つ）。pg_locks は重いので、そういうセッションがあるときだけ見る。
        let oldest: DateTime<Utc> = sqlx::query_scalar(
            "SELECT CASE WHEN EXISTS ( \
                 SELECT 1 FROM pg_stat_activity h \
                 WHERE h.datname = current_database() AND h.usesysid IS NOT NULL \
                   AND NOT pg_has_role(h.usesysid, 'USAGE') \
                   AND NOT pg_has_role('pg_read_all_stats', 'USAGE') \
                   AND EXISTS (SELECT 1 FROM pg_locks l \
                               WHERE l.pid = h.pid AND l.locktype = 'virtualxid' \
                                 AND l.granted AND l.mode = 'ExclusiveLock')) \
             THEN to_timestamp(0) + $1 \
             ELSE (SELECT least(clock_timestamp(), min(xact_start)) FROM pg_stat_activity \
                   WHERE datname = current_database()) END",
        )
        .bind(margin)
        .fetch_one(db)
        .await?;
        let (text, at): (String, DateTime<Utc>) =
            sqlx::query_as("SELECT pg_current_snapshot()::text, now()")
                .fetch_one(db)
                .await?;
        let snapshot = TxSnapshot::parse(&text)
            .ok_or_else(|| sqlx::Error::Protocol(format!("pg_snapshot の形ではない: {text}")))?;
        Ok(CommitPoint {
            snapshot,
            at,
            floor: oldest - margin,
        })
    }
}

/// 2 つの時点の間（SQL に渡す形）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommitWindow {
    /// 前の時点（`::pg_snapshot` に渡す）。
    pub after: String,
    /// 今の時点（`::pg_snapshot` に渡す）。
    pub upto: String,
    /// 索引で範囲を絞る時刻の下限（正しさは上の 2 つが担い、これは読む行を減らすだけ）。
    pub since: DateTime<Utc>,
}

impl CommitWindow {
    #[must_use]
    pub fn between(after: &CommitPoint, upto: &CommitPoint) -> Self {
        CommitWindow {
            after: after.snapshot.to_string(),
            upto: upto.snapshot.to_string(),
            since: after.floor,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 32 ビットの xmin が 1 周した後でも、範囲の内と外を取り違えない。
    #[tokio::test]
    async fn wrapped_xids_stay_in_order() {
        let Ok(url) = shiki_testenv::var("STORAGE_TEST_DATABASE_URL") else {
            eprintln!("STORAGE_TEST_DATABASE_URL 未設定のためスキップ");
            return;
        };
        let db = PgPool::connect(&url).await.unwrap();
        sqlx::migrate!("../../migrations").run(&db).await.unwrap();
        let round = 1_i64 << 32;
        let snap = |x: i64| TxSnapshot::new(x, x, vec![]).unwrap().to_string();
        let running = TxSnapshot::new(round - 2, round + 5, vec![round - 2, round + 4]).unwrap();
        for (xid, after, upto, want) in [
            // 周の境目をまたぐ範囲（前 = 周の終わりの 10 前・今 = 次の周の 10）。
            (round - 5, snap(round - 10), snap(round + 10), true),
            (round + 5, snap(round - 10), snap(round + 10), true),
            (round - 11, snap(round - 10), snap(round + 10), false),
            (round + 10, snap(round - 10), snap(round + 10), false),
            // 前の時点で実行中だった Tx は範囲に入り、終わっていた Tx は入らない。
            (round - 2, running.to_string(), snap(round + 10), true),
            (round + 3, running.to_string(), snap(round + 10), false),
            // 今の時点でまだ実行中なら入らない（次の範囲に回る）。
            (round + 4, snap(round - 10), running.to_string(), false),
            // 1 周目（遡ると負になる xid は、とても古い行として扱う）。
            (900, snap(50), snap(100), false),
        ] {
            let got: bool = sqlx::query_scalar(
                "SELECT shiki_committed_between($1::text::xid, $2::pg_snapshot, $3::pg_snapshot)",
            )
            .bind((xid % round).to_string())
            .bind(&after)
            .bind(&upto)
            .fetch_one(&db)
            .await
            .unwrap();
            assert_eq!(got, want, "{xid} in {after} .. {upto}");
        }
    }

    /// 前の時点で実行中だった Tx の行は、どれだけ前に始まっていても範囲の時刻に入る（余裕に頼らない）。
    #[tokio::test]
    async fn the_floor_reaches_back_to_the_oldest_running_transaction() {
        let Ok(url) = shiki_testenv::var("STORAGE_TEST_DATABASE_URL") else {
            eprintln!("STORAGE_TEST_DATABASE_URL 未設定のためスキップ");
            return;
        };
        let db = PgPool::connect(&url).await.unwrap();
        let mut tx = db.begin().await.unwrap();
        let started: DateTime<Utc> = sqlx::query_scalar("SELECT now()")
            .fetch_one(&mut *tx)
            .await
            .unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        let point = CommitPoint::read(&db, Duration::zero()).await.unwrap();
        assert!(point.floor <= started, "{point:?} / {started}");
        assert!(point.at > started);
        let window = CommitWindow::between(&point, &point);
        assert_eq!(window.since, point.floor);
        tx.rollback().await.unwrap();
    }

    /// 別のロールの Tx は開始時刻が読めない。動いている間は下限を置かない。
    #[tokio::test]
    async fn an_unreadable_transaction_removes_the_floor() {
        let Ok(url) = shiki_testenv::var("STORAGE_TEST_DATABASE_URL") else {
            eprintln!("STORAGE_TEST_DATABASE_URL 未設定のためスキップ");
            return;
        };
        let admin = PgPool::connect(&url).await.unwrap();
        let role = format!("floor_{}", uuid::Uuid::new_v4().simple());
        sqlx::query(&format!("CREATE ROLE {role} LOGIN PASSWORD '{role}'"))
            .execute(&admin)
            .await
            .unwrap();
        let options: sqlx::postgres::PgConnectOptions = url.parse().unwrap();
        let reader = PgPool::connect_with(options.username(&role).password(&role))
            .await
            .unwrap();
        // 読むだけの Tx でも、後から書いて確定し得る。
        let mut tx = admin.begin().await.unwrap();
        sqlx::query("SELECT 1").execute(&mut *tx).await.unwrap();
        let hidden: Option<DateTime<Utc>> = sqlx::query_scalar(
            "SELECT max(xact_start) FROM pg_stat_activity WHERE usename <> current_user",
        )
        .fetch_one(&reader)
        .await
        .unwrap();
        assert_eq!(hidden, None, "読み手からは開始時刻が見えない");
        let point = CommitPoint::now(&reader).await.unwrap();
        assert_eq!(point.floor, DateTime::UNIX_EPOCH);
        tx.rollback().await.unwrap();
        reader.close().await;
        sqlx::query(&format!("DROP ROLE {role}"))
            .execute(&admin)
            .await
            .unwrap();
    }

    /// 索引を先に作ってあれば、索引の migration は対象表への書き込みを止めない（SHARE ロックを取らない）。
    #[tokio::test]
    async fn the_index_migration_takes_no_lock_when_the_indexes_exist() {
        let Ok(url) = shiki_testenv::var("STORAGE_TEST_DATABASE_URL") else {
            eprintln!("STORAGE_TEST_DATABASE_URL 未設定のためスキップ");
            return;
        };
        let db = PgPool::connect(&url).await.unwrap();
        sqlx::migrate!("../../migrations").run(&db).await.unwrap();
        let mut tx = db.begin().await.unwrap();
        sqlx::raw_sql(include_str!(
            "../../../migrations/0184_me_notifications_indexes.sql"
        ))
        .execute(&mut *tx)
        .await
        .unwrap();
        let locked: Vec<String> = sqlx::query_scalar(
            "SELECT relation::regclass::text FROM pg_locks \
             WHERE pid = pg_backend_pid() AND locktype = 'relation' AND mode = 'ShareLock'",
        )
        .fetch_all(&mut *tx)
        .await
        .unwrap();
        assert!(locked.is_empty(), "{locked:?}");
        tx.rollback().await.unwrap();
    }

    #[test]
    fn snapshots_round_trip_and_reject_what_postgres_rejects() {
        for text in ["10:10:", "10:20:10,14,19"] {
            assert_eq!(TxSnapshot::parse(text).unwrap().to_string(), text);
        }
        for text in [
            "",
            "10:20",
            "10:20:9",
            "10:20:20",
            "10:20:14,12",
            "10:20:12,12",
            "20:10:",
            "0:5:",
            "a:b:",
            "1:2:3:4",
        ] {
            assert_eq!(TxSnapshot::parse(text), None, "{text}");
        }
    }
}
