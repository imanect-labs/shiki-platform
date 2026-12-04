//! 会話の読み込み（`GET /threads/{id}/messages`）で、進行中の run とメッセージを
//! **食い違わない組**で読む。
//!
//! run とメッセージは別々のクエリなので、その間に run が終わったり、別の run が始まったり
//! し得る。食い違った組（「回答は空・進行中の run も無し」）を返すと、クライアントは購読も
//! 読み直しもせず、その回答を取りこぼす（skill-editor.spec.ts の flaky の原因）。
//!
//! - **run をメッセージより先に読む。** run の確定（本文と端末 status）は単一 TX なので、
//!   「終わった」と読んだ run の本文は、その後に読むメッセージに必ず入っている。間に
//!   終わったときは「進行中」と返り、クライアントは SSE のリプレイで回答を組み直す。
//! - **読み終えた後にもう一度 run を見る。** 間に**別の** run が始まっていたら（別タブの送信など）
//!   読み直す。そのままだと新しい発話だけが見え、進行中の run は返らない。
//! - 上限まで読み直しても落ち着かなければ、食い違い得る組は返さず、読み直しを促す。
//!
//! 読み取りは関数で受け取る（間に状態を変える偽物で、取りこぼしの条件を決定的に試せる）。

use std::future::Future;

use chat::store::CurrentRun;

/// 読み直しの上限。
pub(crate) const READ_ATTEMPTS: u32 = 3;

/// 進行中の run（無ければ `None`）とメッセージ。上限まで読み直しても別の run が始まり続けたら
/// `Ok(None)`（呼び出し側は読み直しを促すエラーにする）。
pub(crate) async fn read_consistent<M, E, RF, RFut, MF, MFut>(
    mut read_run: RF,
    mut read_messages: MF,
) -> Result<Option<(Option<CurrentRun>, M)>, E>
where
    RF: FnMut() -> RFut,
    RFut: Future<Output = Result<Option<CurrentRun>, E>>,
    MF: FnMut() -> MFut,
    MFut: Future<Output = Result<M, E>>,
{
    for _ in 0..READ_ATTEMPTS {
        let before = read_run().await?;
        let messages = read_messages().await?;
        let after = read_run().await?;
        // 同じ run のまま（終わっただけを含む）なら、before と messages は食い違わない。
        if after.map(|r| r.run_id) == before.map(|r| r.run_id) {
            return Ok(Some((before.filter(|r| !r.status.is_terminal()), messages)));
        }
    }
    Ok(None)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::{cell::RefCell, convert::Infallible};

    use chat::RunStatus;
    use uuid::Uuid;

    use super::*;

    /// 読み取りの合間に起きる出来事。
    type Event = Box<dyn Fn(&mut Db)>;
    /// 読み込みの結果（進行中の run と回答の本文）。
    type Read = Option<(Option<CurrentRun>, Option<&'static str>)>;

    /// 会話の状態（run とメッセージ）。読み取りの合間に `on_messages` で状態を進める。
    struct Db {
        run: Option<CurrentRun>,
        /// 回答の本文（確定したら入る）。
        answer: Option<&'static str>,
        /// メッセージを読んだ**直後**に起きること（読み取りの合間の出来事）。
        on_messages: Vec<Event>,
    }

    fn run(id: Uuid, status: RunStatus) -> CurrentRun {
        CurrentRun {
            run_id: id,
            message_id: id,
            status,
            autonomous: false,
            last_seq: 0,
        }
    }

    async fn read(db: &RefCell<Db>) -> Read {
        read_consistent(
            || async { Ok::<_, Infallible>(db.borrow().run) },
            || async {
                let answer = db.borrow().answer;
                let mut d = db.borrow_mut();
                if !d.on_messages.is_empty() {
                    let event = d.on_messages.remove(0);
                    event(&mut d);
                }
                Ok(answer)
            },
        )
        .await
        .unwrap()
    }

    /// メッセージを読んだ直後に run が確定する（元の不具合の条件）。回答が空なら必ず進行中の
    /// run を返す（クライアントは購読して受け取れる）。逆順（メッセージ → run）だと
    /// 「空の回答・進行中の run 無し」になる。
    #[tokio::test]
    async fn run_finishing_between_reads_is_still_reported_as_active() {
        let id = Uuid::new_v4();
        let db = RefCell::new(Db {
            run: Some(run(id, RunStatus::Running)),
            answer: None,
            on_messages: vec![Box::new(move |d: &mut Db| {
                d.run = Some(run(id, RunStatus::Done));
                d.answer = Some("確定した回答");
            })],
        });
        let (active, answer) = read(&db).await.unwrap();
        assert_eq!(answer, None);
        assert_eq!(
            active.map(|r| r.run_id),
            Some(id),
            "空の回答なら進行中の run を返す"
        );
    }

    /// run を読む前に確定していれば、本文が入っていて進行中の run は無い。
    #[tokio::test]
    async fn finished_run_comes_with_its_answer() {
        let id = Uuid::new_v4();
        let db = RefCell::new(Db {
            run: Some(run(id, RunStatus::Done)),
            answer: Some("確定した回答"),
            on_messages: vec![],
        });
        let (active, answer) = read(&db).await.unwrap();
        assert!(active.is_none());
        assert_eq!(answer, Some("確定した回答"));
    }

    /// 読み取りの間に別の run が始まったら読み直し、新しい run を進行中として返す。
    #[tokio::test]
    async fn run_started_between_reads_is_picked_up_by_rereading() {
        let old = Uuid::new_v4();
        let new = Uuid::new_v4();
        let db = RefCell::new(Db {
            run: Some(run(old, RunStatus::Done)),
            answer: Some("前の回答"),
            on_messages: vec![Box::new(move |d: &mut Db| {
                d.run = Some(run(new, RunStatus::Running));
                d.answer = None;
            })],
        });
        let (active, answer) = read(&db).await.unwrap();
        assert_eq!(active.map(|r| r.run_id), Some(new));
        assert_eq!(answer, None);
    }

    /// 読み直すたびに別の run が始まり続けたら、食い違い得る組を返さない。
    #[tokio::test]
    async fn gives_up_without_an_inconsistent_pair() {
        let switch = |d: &mut Db| {
            d.run = Some(run(Uuid::new_v4(), RunStatus::Running));
        };
        let db = RefCell::new(Db {
            run: Some(run(Uuid::new_v4(), RunStatus::Done)),
            answer: Some("前の回答"),
            on_messages: (0..READ_ATTEMPTS)
                .map(|_| Box::new(switch) as Event)
                .collect(),
        });
        assert!(read(&db).await.is_none());
    }
}
