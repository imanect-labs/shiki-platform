//! 文書ごとの索引の書き込みを 1 つずつにする、プロセス内のロック。
//!
//! 取り込み・移動・削除と索引の作り直しは、どれもリーダーの 1 プロセスで動く（[`super`]）。作り直しは `rag_chunk` を
//! 読んでから埋め込みを待つので、その間に取り込みが新しい内容を書くと、後から古い内容で上書きし得る。どちらも書く間は
//! このロックを取り、作り直しはロックの中で読み直してから書く。
//!
//! DB の advisory lock にしないのは、書く間ずっと接続を 1 本占有し、取り込みの同時実行数だけ溜まると接続プールが
//! 尽きるため。

use std::sync::LazyLock;

use tokio::sync::{Mutex, MutexGuard};
use uuid::Uuid;

/// ロックの数。別の文書が同じロックに当たっても、書き込みが順番になるだけ。
const SHARDS: usize = 256;

static LOCKS: LazyLock<Vec<Mutex<()>>> =
    LazyLock::new(|| (0..SHARDS).map(|_| Mutex::new(())).collect());

/// `node_id` の索引を書く権利を取る。1 つの処理で 2 つ以上同時に取らないこと（取る順が決まらない）。
pub(super) async fn lock(node_id: Uuid) -> MutexGuard<'static, ()> {
    let shard = usize::from(node_id.as_bytes()[15]) % SHARDS;
    LOCKS[shard].lock().await
}
