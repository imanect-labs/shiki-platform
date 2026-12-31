use std::ops::Bound as RangeBound;

use redb::{ReadableTable, ReadableTableMetadata, WriteTransaction};

use crate::error::{Bound, Damage, Error, Invalid, Result};
use crate::format::{self, raw, Row, OPERATIONS, QUEUE, RECORDS, SETTLED, UNSETTLED};
use crate::types::{Begin, Digest, Kind, Limits, Operation, OperationId, Outcome, Record, State};

const MAX_RECORD_KEY: usize = 1024;
const MAX_RECORD_VALUE: usize = 4096;
/// 操作 1 件の、ID と種類を除いた大きさの見積もり（固定の欄と索引）。
const OPERATION_BYTES: u64 = 160;
/// 操作を足すたびに消す、期間を過ぎた記録の件数。1 回の書き込みを長くしない。
///
/// これだけ消せば、操作 1 件・記録 1 件の分は必ず空く（64 × 160 > 1024 + 4096）。
const PRUNE_PER_ADD: usize = 64;
/// 1 回にまとめた書き込み。[`crate::Ledger::update`] の中で使う。
pub struct Tx<'a> {
    txn: &'a WriteTransaction,
    limits: &'a Limits,
    run: u64,
    now: u64,
    next_seq: u64,
    send_cursor: u64,
    bytes: u64,
    changed: bool,
}

impl std::fmt::Debug for Tx<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Tx(..)")
    }
}

impl<'a> Tx<'a> {
    pub(crate) fn new(
        txn: &'a WriteTransaction,
        limits: &'a Limits,
        run: u64,
        now: u64,
    ) -> Result<Self> {
        let meta = txn.open_table(format::META)?;
        Ok(Self {
            txn,
            limits,
            run,
            now,
            next_seq: format::meta(&meta, format::NEXT_SEQ_KEY)?,
            send_cursor: format::meta(&meta, format::SEND_CURSOR_KEY)?,
            bytes: format::meta(&meta, format::BYTES_KEY)?,
            changed: false,
        })
    }

    /// 数をファイルに書く。何も変えていなければ `false`。
    pub(crate) fn flush(&self) -> Result<bool> {
        if self.changed {
            let mut meta = self.txn.open_table(format::META)?;
            meta.insert(format::NEXT_SEQ_KEY, self.next_seq)?;
            meta.insert(format::SEND_CURSOR_KEY, self.send_cursor)?;
            meta.insert(format::BYTES_KEY, self.bytes)?;
        }
        Ok(self.changed)
    }

    /// 起動の番号を進める。前の番号で始めて終わっていない操作は「途中で止まっている」ことになる。
    pub(crate) fn start_run(&mut self) -> Result<u64> {
        let mut meta = self.txn.open_table(format::META)?;
        let run = format::meta(&meta, format::RUN_KEY)? + 1;
        meta.insert(format::RUN_KEY, run)?;
        drop(meta);
        self.changed = true;
        self.resend_unacknowledged()?;
        Ok(run)
    }

    /// 操作を未決着として登録する。
    pub fn begin(&mut self, id: &OperationId, kind: &Kind, digest: &Digest) -> Result<Begin> {
        self.add(id, kind, digest, raw::STARTED)
    }

    /// 送る待ち行列の最後に積む。送る本文は持たないので、送るときに呼ぶ側が用意する。
    ///
    /// 届いたら [`Tx::finish`] に [`Outcome::Done`] を渡す。送るのをやめた・相手に断られたときは
    /// [`Outcome::NotDone`]。決着した記録が残っている間、同じ ID は二度積まれない。
    pub fn enqueue(&mut self, id: &OperationId, kind: &Kind, digest: &Digest) -> Result<Begin> {
        self.add(id, kind, digest, raw::QUEUED)
    }

    fn add(&mut self, id: &OperationId, kind: &Kind, digest: &Digest, state: u8) -> Result<Begin> {
        if let Some(found) = self.operation(id)? {
            return Ok(if found.kind != *kind || found.digest != *digest {
                Begin::Conflict
            } else if found.state.is_settled() {
                Begin::Settled(found)
            } else {
                Begin::Unsettled(found)
            });
        }
        let size = operation_bytes(id.as_str(), kind.as_str());
        self.prune(PRUNE_PER_ADD)?;
        if let Some(bound) = self.operation_room(size, state)? {
            return Err(self.no_room(bound)?);
        }
        let seq = self.next_seq;
        if state == raw::QUEUED {
            self.txn.open_table(QUEUE)?.insert(seq, id.as_str())?;
            self.next_seq += 1;
        } else {
            self.txn.open_table(UNSETTLED)?.insert(id.as_str(), ())?;
        }
        let row: Row<'_> = (
            kind.as_str(),
            *digest.as_bytes(),
            state,
            self.now,
            self.run,
            0,
            None,
            seq,
            0,
        );
        self.txn.open_table(OPERATIONS)?.insert(id.as_str(), row)?;
        self.bytes += size;
        self.changed = true;
        Ok(Begin::New)
    }

    /// 件数か大きさが上限を超えているか。足すときに断るので、上限を下げた後だけ起きる。
    pub(crate) fn is_over_limit(&self) -> Result<bool> {
        Ok(self.bytes > self.limits.max_bytes
            || self.txn.open_table(OPERATIONS)?.len()? > self.limits.max_operations)
    }

    /// 空きが無い理由。待ち行列や未決着の件数のように、掃除では空かないものは [`Error::Full`] のままにする。
    fn no_room(&self, bound: Bound) -> Result<Error> {
        let frees = matches!(bound, Bound::Operations | Bound::Bytes);
        Ok(if frees && self.is_over_limit()? && self.has_expired()? {
            Error::CleanUpRequired
        } else {
            Error::Full(bound)
        })
    }

    /// 期間を過ぎた、決着した記録があるか。
    pub(crate) fn has_expired(&self) -> Result<bool> {
        let Some(expired) = self.expired_before() else {
            return Ok(false);
        };
        let settled = self.txn.open_table(SETTLED)?;
        let found = settled.range(..(expired, ""))?.next().transpose()?;
        Ok(found.is_some())
    }

    /// これより前に決着した記録は、期間を過ぎている。
    fn expired_before(&self) -> Option<u64> {
        let keep = u64::try_from(self.limits.keep_settled.as_millis()).unwrap_or(u64::MAX);
        self.now.checked_sub(keep)
    }

    fn operation_room(&self, size: u64, state: u8) -> Result<Option<Bound>> {
        let l = self.limits;
        let (waiting, max, bound) = if state == raw::QUEUED {
            let len = self.txn.open_table(QUEUE)?.len()?;
            (len, l.max_queued, Bound::Queued)
        } else {
            let len = self.txn.open_table(UNSETTLED)?.len()?;
            (len, l.max_unsettled, Bound::Unsettled)
        };
        Ok(if waiting >= max {
            Some(bound)
        } else if self.txn.open_table(OPERATIONS)?.len()? >= l.max_operations {
            Some(Bound::Operations)
        } else if self.bytes + size > l.max_bytes {
            Some(Bound::Bytes)
        } else {
            None
        })
    }

    /// 操作の終わりを記録する。同じ終わりをもう一度書いてもよい。
    pub fn finish(
        &mut self,
        id: &OperationId,
        outcome: Outcome,
        result: Option<&Digest>,
    ) -> Result<()> {
        let id = id.as_str();
        let mut operations = self.txn.open_table(OPERATIONS)?;
        let (kind, digest, state, started, run, _, old_result, seq, attempts) = {
            let row = operations.get(id)?.ok_or(Error::NotStarted)?;
            let v = row.value();
            (v.0.to_owned(), v.1, v.2, v.3, v.4, v.5, v.6, v.7, v.8)
        };
        let next = match outcome {
            Outcome::Done => raw::DONE,
            Outcome::NotDone => raw::NOT_DONE,
            Outcome::Unknown => raw::UNKNOWN,
        };
        let result = result.map(|d| *d.as_bytes());
        match state {
            _ if state == next && old_result == result => return Ok(()),
            raw::DONE | raw::NOT_DONE => return Err(Error::AlreadySettled),
            raw::QUEUED if next == raw::UNKNOWN => return Err(Error::StillQueued),
            raw::QUEUED if next == raw::DONE && attempts == 0 => return Err(Error::NotSent),
            _ => {}
        }
        let settled = if next == raw::UNKNOWN {
            0
        } else {
            if state == raw::QUEUED {
                self.txn.open_table(QUEUE)?.remove(seq)?;
            } else {
                self.txn.open_table(UNSETTLED)?.remove(id)?;
            }
            self.txn.open_table(SETTLED)?.insert((self.now, id), ())?;
            self.now
        };
        let row: Row<'_> = (
            &kind, digest, next, started, run, settled, result, seq, attempts,
        );
        operations.insert(id, row)?;
        self.changed = true;
        Ok(())
    }

    /// 次に送るものを、積んだ順に最大 `limit` 件返し、送ろうとしたと記録する。
    ///
    /// 送る前に記録するので、`attempts` が 0 のものは送っていないと言い切れる。返されたものを送る前に落ちても、
    /// 次に開いたときにもう一度返る。
    pub fn send_next(&mut self, limit: usize) -> Result<Vec<Operation>> {
        let ids = self
            .txn
            .open_table(QUEUE)?
            .range(self.send_cursor..)?
            .take(limit)
            .map(|entry| entry.map(|(seq, id)| (seq.value(), id.value().to_owned())))
            .collect::<std::result::Result<Vec<_>, _>>()?;
        let mut operations = self.txn.open_table(OPERATIONS)?;
        let mut sent = Vec::with_capacity(ids.len());
        for (seq, id) in ids {
            let mut found = operation(&operations, &id, self.run)?.ok_or(CORRUPTED)?;
            found.attempts = found.attempts.saturating_add(1);
            let row: Row<'_> = (
                found.kind.as_str(),
                *found.digest.as_bytes(),
                raw::QUEUED,
                found.started_ms,
                self.run,
                0,
                None,
                seq,
                found.attempts,
            );
            operations.insert(id.as_str(), row)?;
            self.send_cursor = seq + 1;
            self.changed = true;
            sent.push(found);
        }
        Ok(sent)
    }

    /// 送ったが届いたと分かっていないものを、もう一度最初から送るようにする。
    pub fn resend_unacknowledged(&mut self) -> Result<()> {
        let first = self
            .txn
            .open_table(QUEUE)?
            .first()?
            .map_or(self.next_seq, |(seq, _)| seq.value());
        if first < self.send_cursor {
            self.send_cursor = first;
            self.changed = true;
        }
        Ok(())
    }

    /// 記録のある操作を 1 つ返す。
    pub fn operation(&self, id: &OperationId) -> Result<Option<Operation>> {
        operation(&self.txn.open_table(OPERATIONS)?, id.as_str(), self.run)
    }

    /// 製品ごとの小さな記録を置く。同じ鍵があれば置き換える。鍵は 1024 バイト、値は 4096 バイトまで。
    ///
    /// 会話や文書の本文は入れない。台帳は暗号化されない。
    pub fn put_record(&mut self, key: &[u8], value: &[u8]) -> Result<()> {
        if !(1..=MAX_RECORD_KEY).contains(&key.len()) {
            return Err(Error::Invalid(Invalid::RecordKey));
        }
        if value.len() > MAX_RECORD_VALUE {
            return Err(Error::Invalid(Invalid::RecordValue));
        }
        let mut records = self.txn.open_table(RECORDS)?;
        let old = records.get(key)?.map(|v| v.value().len());
        let size = |len: usize| (key.len() + len) as u64;
        let (removed, added) = (old.map_or(0, size), size(value.len()));
        if old.is_none() && records.len()? >= self.limits.max_records {
            return Err(Error::Full(Bound::Records));
        }
        // 上限に達していても、大きくならない置き換えは受け付ける。
        let grows = added > removed;
        let is_over = |tx: &Self| grows && tx.bytes - removed + added > tx.limits.max_bytes;
        if is_over(self) {
            self.prune(PRUNE_PER_ADD)?;
        }
        if is_over(self) {
            return Err(self.no_room(Bound::Bytes)?);
        }
        records.insert(key, value)?;
        self.bytes = self.bytes - removed + added;
        self.changed = true;
        Ok(())
    }

    /// 製品ごとの記録を消す。無くてもよい。
    pub fn remove_record(&mut self, key: &[u8]) -> Result<()> {
        if let Some(old) = self.txn.open_table(RECORDS)?.remove(key)? {
            self.bytes -= (key.len() + old.value().len()) as u64;
            self.changed = true;
        }
        Ok(())
    }

    /// 製品ごとの記録を 1 つ返す。
    pub fn record(&self, key: &[u8]) -> Result<Option<Record>> {
        record(&self.txn.open_table(RECORDS)?, key)
    }

    /// 期間を過ぎた、決着した記録を古い順に最大 `limit` 件消し、消した件数を返す。
    pub(crate) fn prune(&mut self, limit: usize) -> Result<usize> {
        let Some(expired) = self.expired_before() else {
            return Ok(0);
        };
        let mut settled = self.txn.open_table(SETTLED)?;
        let ids = settled
            .range(..(expired, ""))?
            .take(limit)
            .map(|entry| entry.map(|(key, _)| (key.value().0, key.value().1.to_owned())))
            .collect::<std::result::Result<Vec<_>, _>>()?;
        if ids.is_empty() {
            return Ok(0);
        }
        let count = ids.len();
        let mut operations = self.txn.open_table(OPERATIONS)?;
        for (at, id) in ids {
            settled.remove((at, id.as_str()))?;
            let row = operations.remove(id.as_str())?.ok_or(CORRUPTED)?;
            self.bytes -= operation_bytes(&id, row.value().0);
        }
        self.changed = true;
        Ok(count)
    }
}

const CORRUPTED: Error = Error::Damaged(Damage::Corrupted);

fn operation_bytes(id: &str, kind: &str) -> u64 {
    // ID は、操作の表と索引の両方に入る。
    (id.len() * 2 + kind.len()) as u64 + OPERATION_BYTES
}

pub(crate) fn operation(
    operations: &impl ReadableTable<&'static str, Row<'static>>,
    id: &str,
    current_run: u64,
) -> Result<Option<Operation>> {
    let Some(row) = operations.get(id)? else {
        return Ok(None);
    };
    let (kind, digest, state, started_ms, run, _, result, _, attempts) = row.value();
    let state = match state {
        raw::STARTED if run == current_run => State::Running,
        raw::STARTED => State::Interrupted,
        raw::UNKNOWN => State::Unknown,
        raw::DONE => State::Done,
        raw::NOT_DONE => State::NotDone,
        raw::QUEUED => State::Queued,
        _ => return Err(CORRUPTED),
    };
    Ok(Some(Operation {
        id: OperationId::new(id).map_err(|_| CORRUPTED)?,
        kind: Kind::new(kind).map_err(|_| CORRUPTED)?,
        digest: Digest::new(digest),
        state,
        result: result.map(Digest::new),
        started_ms,
        attempts,
    }))
}

pub(crate) fn unsettled(
    unsettled: &impl ReadableTable<&'static str, ()>,
    operations: &impl ReadableTable<&'static str, Row<'static>>,
    current_run: u64,
) -> Result<Vec<Operation>> {
    unsettled
        .iter()?
        .map(|entry| operation(operations, entry?.0.value(), current_run)?.ok_or(CORRUPTED))
        .collect()
}

pub(crate) fn record(
    records: &impl ReadableTable<&'static [u8], &'static [u8]>,
    key: &[u8],
) -> Result<Option<Record>> {
    Ok(records.get(key)?.map(|value| Record {
        key: key.to_vec(),
        value: value.value().to_vec(),
    }))
}

pub(crate) fn records(
    records: &impl ReadableTable<&'static [u8], &'static [u8]>,
    prefix: &[u8],
    after: Option<&[u8]>,
    limit: usize,
) -> Result<Vec<Record>> {
    let start = match after {
        Some(after) if after >= prefix => RangeBound::Excluded(after),
        _ => RangeBound::Included(prefix),
    };
    let mut found = Vec::new();
    for entry in records.range((start, RangeBound::Unbounded))?.take(limit) {
        let (key, value) = entry?;
        if !key.value().starts_with(prefix) {
            break;
        }
        found.push(Record {
            key: key.value().to_vec(),
            value: value.value().to_vec(),
        });
    }
    Ok(found)
}
