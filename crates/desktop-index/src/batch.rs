//! 書き込み口。まとめて書くために溜める分を持つ。

use std::sync::Arc;
use std::time::Instant;

use tantivy::IndexWriter;

use crate::error::{IndexError, Result};
use crate::store::OpenIndex;
use crate::types::{Config, FolderId};
use crate::Folder;

/// 溜めている書き込み。
struct Batch {
    folder: Arc<Folder>,
    writer: IndexWriter,
    files: usize,
    bytes: usize,
    since: Instant,
}

impl Batch {
    /// 溜めた分を捨てて閉じる。
    fn discard(self) {
        // 裏のマージが終わるまで待つ。待たずに捨てると、フォルダを消した・作り直した後にファイルを書かれる。
        // 捨てるので、失敗は問わない。
        drop(self.writer.wait_merging_threads());
    }
}

/// 書き込み口。全体で同時に 1 フォルダ分だけ開く（メモリとスレッドの上限のため）。
#[derive(Default)]
pub(crate) struct Writer {
    batch: Option<Batch>,
    /// 溜めた分を失った理由。入れた側（`put`・`remove`・`commit`）に伝えるまで残す。
    ///
    /// 溜めた分は、定期の仕事や検査のついでにも書く。そこで失敗したことを入れた側が知らないと、書けていないものを
    /// 書けたと思い込む。
    lost: Option<IndexError>,
}

impl Writer {
    /// 入れた側に、まだ伝えていない失敗があれば返す。
    pub(crate) fn report_loss(&mut self) -> Result<()> {
        self.lost.take().map_or(Ok(()), Err)
    }

    pub(crate) fn is_open_for(&self, folder: FolderId) -> bool {
        self.batch.as_ref().is_some_and(|b| b.folder.id == folder)
    }

    pub(crate) fn open(&mut self, folder: Arc<Folder>, config: &Config) -> Result<()> {
        let writer = folder.with(|i| i.writer(config))?;
        self.batch = Some(Batch {
            folder,
            writer,
            files: 0,
            bytes: 0,
            since: Instant::now(),
        });
        Ok(())
    }

    /// 1 ファイル分を溜める。失敗したら、途中まで積んだ分が次の確定に混ざらないよう、溜めた分をすべて捨てる。
    pub(crate) fn stage(
        &mut self,
        bytes: usize,
        op: impl FnOnce(&OpenIndex, &IndexWriter) -> Result<()>,
    ) -> Result<()> {
        let Some(batch) = self.batch.as_mut() else {
            return Err(IndexError::Internal { op: "書き込み" });
        };
        if batch.files == 0 {
            batch.since = Instant::now();
        }
        batch.files += 1;
        batch.bytes = batch.bytes.saturating_add(bytes);
        let staged = batch.folder.with(|i| op(i, &batch.writer));
        if staged.is_err() {
            self.discard();
        }
        staged
    }

    pub(crate) fn is_due(&self, config: &Config) -> bool {
        self.batch.as_ref().is_some_and(|b| {
            b.files >= config.batch_files
                || b.bytes >= config.batch_bytes
                || b.since.elapsed() >= config.batch_delay
        })
    }

    pub(crate) fn is_overdue(&self, config: &Config) -> bool {
        self.batch
            .as_ref()
            .is_some_and(|b| b.since.elapsed() >= config.batch_delay)
    }

    /// 溜めた分をディスクに書き、検索に出す。失敗したら溜めた分を捨てる。
    pub(crate) fn commit(&mut self, config: &Config) -> Result<()> {
        let Some(batch) = self.batch.as_mut().filter(|b| b.files > 0) else {
            return Ok(());
        };
        let committed = batch
            .writer
            .commit()
            .map_err(IndexError::engine("書き込みの確定", batch.folder.id));
        if let Err(e) = committed {
            self.lost = Some(e.clone());
            self.discard();
            return Err(e);
        }
        (batch.files, batch.bytes) = (0, 0);
        batch.folder.after_write(config)
    }

    /// 溜めた分を書き、書き込み口も閉じる（スレッドとメモリを返す）。
    pub(crate) fn finish(&mut self, config: &Config) -> Result<()> {
        self.commit(config)?;
        let Some(batch) = self.batch.take() else {
            return Ok(());
        };
        let closed = batch
            .writer
            .wait_merging_threads()
            .map_err(IndexError::engine("書き込みの終了", batch.folder.id));
        // 裏のマージで捨てた区分を、読み手にも放させる。
        closed.and(batch.folder.after_write(config))
    }

    pub(crate) fn discard(&mut self) {
        if let Some(batch) = self.batch.take() {
            batch.discard();
        }
    }
}

impl Drop for Writer {
    fn drop(&mut self) {
        self.discard();
    }
}
