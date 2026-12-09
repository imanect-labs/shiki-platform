//! サーバーの中で変換するときの防御（トラックJTD・JTD.7）。
//!
//! 変換は shiki-server のプロセス内で走る（`docs/design.md` の決定）。入力はユーザーが
//! アップロードしたバイナリなので、パーサ自体の上限（[`crate::JtdLimits`]）に加えて、
//! 呼び出しの外側でも次の 3 つを必ず掛ける。
//!
//! - **ブロッキングスレッドで回す**（`spawn_blocking`）。非同期ランタイムのワーカーを塞がない。
//! - **同時実行数の上限**（[`MAX_CONCURRENT`]）。上限を超えた分は待たせる。
//! - **時間の上限**（[`TIMEOUT`]）。待ち時間を含めて打ち切り、[`JtdError::TimedOut`] を返す。
//!
//! 打ち切ってもブロッキングスレッドは止められないので、**同時実行の枠はスレッドが本当に
//! 終わるまで返さない**。打ち切りを繰り返されても、走っている変換の数は上限を超えない。

use std::sync::{Arc, LazyLock};
use std::time::Duration;

use tokio::sync::Semaphore;

use crate::{JtdError, JtdFile};

/// プロセス全体で同時に走らせる変換の数。
pub const MAX_CONCURRENT: usize = 2;
/// 1 件の変換（順番待ちを含む）の時間の上限。実物（100 KB 前後）は 0.1 秒かからない。
pub const TIMEOUT: Duration = Duration::from_secs(20);

static SLOTS: LazyLock<Arc<Semaphore>> = LazyLock::new(|| Arc::new(Semaphore::new(MAX_CONCURRENT)));

/// JTD のバイト列を docx に変換する（サーバーの中から呼ぶ入口）。
pub async fn convert_to_docx(bytes: Vec<u8>) -> Result<Vec<u8>, JtdError> {
    convert_with(&SLOTS, bytes, TIMEOUT, |bytes| {
        JtdFile::open(&bytes)?.to_docx()
    })
    .await
}

/// JTD のバイト列を検索用のプレーンテキストにする（同じ防御の下で）。
pub async fn extract_text(bytes: Vec<u8>) -> Result<String, JtdError> {
    convert_with(&SLOTS, bytes, TIMEOUT, |bytes| {
        JtdFile::open(&bytes).map(|file| file.plain_text().to_string())
    })
    .await
}

async fn convert_with<T: Send + 'static>(
    slots: &Arc<Semaphore>,
    bytes: Vec<u8>,
    timeout: Duration,
    work: impl FnOnce(Vec<u8>) -> Result<T, JtdError> + Send + 'static,
) -> Result<T, JtdError> {
    let slots = Arc::clone(slots);
    let run = async move {
        let permit = slots
            .acquire_owned()
            .await
            .map_err(|_| JtdError::TimedOut)?;
        let task = tokio::task::spawn_blocking(move || {
            // 枠はスレッドが終わるまで持ち続ける（打ち切られても返さない）。
            let _permit = permit;
            work(bytes)
        });
        match task.await {
            Ok(result) => result,
            Err(error) => {
                // `JtdFile::open` は上流のパニックを捕まえるので、ここに来るのは我々の側のパニック。
                tracing::warn!(%error, "jtd: 変換スレッドが異常終了しました");
                Err(JtdError::Malformed)
            }
        }
    };
    tokio::time::timeout(timeout, run)
        .await
        .unwrap_or_else(|_| {
            tracing::warn!(?timeout, "jtd: 変換が時間の上限に達しました");
            Err(JtdError::TimedOut)
        })
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::Duration;

    use tokio::sync::Semaphore;

    use super::{convert_to_docx, convert_with, MAX_CONCURRENT};
    use crate::JtdError;

    fn slots() -> Arc<Semaphore> {
        Arc::new(Semaphore::new(MAX_CONCURRENT))
    }

    #[tokio::test]
    async fn rejects_non_jtd_bytes() {
        assert!(matches!(
            convert_to_docx(b"not a jtd".to_vec()).await,
            Err(JtdError::NotJtd)
        ));
    }

    #[tokio::test]
    async fn slow_work_times_out() {
        let result = convert_with(&slots(), Vec::new(), Duration::from_millis(50), |_| {
            std::thread::sleep(Duration::from_millis(400));
            Ok(())
        })
        .await;
        assert!(matches!(result, Err(JtdError::TimedOut)));
    }

    #[tokio::test]
    #[allow(clippy::panic)] // 変換中のパニックを 1 リクエストの誤りに閉じ込めることを確かめる。
    async fn panics_become_malformed() {
        let result: Result<(), _> =
            convert_with(&slots(), Vec::new(), Duration::from_secs(5), |_| {
                panic!("boom");
            })
            .await;
        assert!(matches!(result, Err(JtdError::Malformed)));
    }

    #[tokio::test]
    async fn timed_out_work_keeps_its_slot_until_it_finishes() {
        // 打ち切られた変換が枠を埋めている間、次の変換は待たされて打ち切られる。
        let slots = slots();
        for _ in 0..MAX_CONCURRENT {
            let _ = convert_with(&slots, Vec::new(), Duration::from_millis(10), |_| {
                std::thread::sleep(Duration::from_millis(500));
                Ok(())
            })
            .await;
        }
        let blocked = convert_with(&slots, Vec::new(), Duration::from_millis(50), |_| Ok(())).await;
        assert!(matches!(blocked, Err(JtdError::TimedOut)));

        // スレッドが終われば枠は戻る。
        tokio::time::sleep(Duration::from_millis(700)).await;
        let freed = convert_with(&slots, Vec::new(), Duration::from_secs(5), |_| Ok(())).await;
        assert!(freed.is_ok());
    }
}
