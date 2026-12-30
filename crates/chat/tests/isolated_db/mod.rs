//! テスト専用の Postgres DB を作り、持ち主が抜けるときに**必ず**消す（#990）。
//!
//! 専用 DB は 1 つ約 110 MB あり、消し忘れると共有の Postgres に流すたびに溜まる。テストの途中の
//! assert で落ちても消えるよう、片付けは [`IsolatedDb`] の `Drop` で行う。
//!
//! storage・data の結合テストも `#[path]` でこのファイルを読む（`outbox_gc_isolated_it`・`record_stream_it`）。

use std::future::Future;
use std::time::Duration;

use sqlx::postgres::PgPoolOptions;

/// マイグレーションを 1 つずつ流すための advisory lock のキー（管理用 DB の上で取る）。
///
/// 空の DB へのマイグレーションは 1 回で約 4 千のロックを取り、ロック表は全データベースで共有なので、4 つ
/// 重なると既定の上限すれすれになる（溢れると `out of shared memory` で、無関係の接続も落ちる）。
const MIGRATE_LOCK: &str = "shiki:test:isolated-db-migrate";

/// 片付け 1 つにかける時間の上限。Postgres や OpenFGA が応答しなくても、テストの結果の報告と
/// ほかの片付けを止めない。
pub(crate) const CLEANUP_TIMEOUT: Duration = Duration::from_secs(30);

/// テスト専用 DB の持ち主。落とすと（成功でも panic でも）DB を `DROP ... WITH (FORCE)` で消す。
///
/// ワーカーのタスクが接続を握ったままでも、FORCE がそれを切ってから消す。
pub(crate) struct IsolatedDb {
    admin_url: String,
    name: String,
    url: String,
}

impl IsolatedDb {
    /// `<prefix>_<uuid>` の DB を作り、マイグレーションを当てて返す。
    /// `STORAGE_TEST_DATABASE_URL` が無ければ `None`（スキップ）。
    pub(crate) async fn create(prefix: &str) -> Option<IsolatedDb> {
        let Ok(admin_url) = shiki_testenv::var("STORAGE_TEST_DATABASE_URL") else {
            eprintln!("STORAGE_TEST_DATABASE_URL 未設定のためスキップ");
            return None;
        };
        let admin = PgPoolOptions::new()
            .max_connections(1)
            .connect(&admin_url)
            .await
            .expect("Postgres へ接続できること");
        // 持ち主は CREATE の前に作る（消すのは `DROP DATABASE IF EXISTS` なので、作れなかったときも
        // 害は無い）。CREATE の途中で panic・キャンセルされても DB が残らない。
        let name = format!("{prefix}_{}", uuid::Uuid::new_v4().simple());
        let mut url = reqwest::Url::parse(&admin_url).expect("DB URL");
        url.set_path(&name);
        let db = IsolatedDb {
            admin_url,
            name,
            url: url.to_string(),
        };
        // 接続を閉じるとロックは外れる（途中で panic しても、ほかのテストを待たせ続けない）。
        sqlx::query("SELECT pg_advisory_lock(hashtextextended($1, 0))")
            .bind(MIGRATE_LOCK)
            .execute(&admin)
            .await
            .expect("マイグレーションの順番を待てること");
        sqlx::query(&format!("CREATE DATABASE {}", db.name))
            .execute(&admin)
            .await
            .expect("テスト用 DB を作れること");
        let pool = PgPoolOptions::new()
            .max_connections(1)
            .connect(db.url())
            .await
            .expect("テスト用 DB へ接続できること");
        sqlx::migrate!("../../migrations")
            .run(&pool)
            .await
            .expect("マイグレーション適用");
        pool.close().await;
        admin.close().await;
        Some(db)
    }

    /// テスト専用 DB の接続先。
    pub(crate) fn url(&self) -> &str {
        &self.url
    }

    /// テスト専用 DB の名前（片付けの回帰テストが `pg_database` を引くのに使う）。
    #[allow(dead_code)] // worker_it の回帰テストだけが使う（approval_pool_it では使わない）
    pub(crate) fn name(&self) -> &str {
        &self.name
    }
}

impl Drop for IsolatedDb {
    fn drop(&mut self) {
        let admin_url = self.admin_url.clone();
        let name = self.name.clone();
        let dropped = run_detached(async move {
            let admin = PgPoolOptions::new()
                .max_connections(1)
                .acquire_timeout(CLEANUP_TIMEOUT)
                .connect(&admin_url)
                .await
                .map_err(|e| e.to_string())?;
            let res = drop_after_create_settles(&admin, &name).await;
            admin.close().await;
            res
        });
        report_cleanup(&format!("テスト用 DB {}", self.name), dropped);
    }
}

/// 同じ名前の `CREATE DATABASE` がまだ走っていれば終わるのを待ってから消す。
///
/// 持ち主は CREATE の前に作るので、CREATE の送信後・完了前にテストがキャンセルされると、サーバ側では
/// CREATE が続いている。そのまま DROP すると空振りし、あとから DB が現れる。待ちは
/// [`CLEANUP_TIMEOUT`]（`run_detached`）で打ち切られ、そのときは消せなかったと報告する。
async fn drop_after_create_settles(admin: &sqlx::PgPool, name: &str) -> Result<(), String> {
    let creating = format!("CREATE DATABASE {name}");
    loop {
        let busy: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM pg_stat_activity \
             WHERE pid <> pg_backend_pid() AND state <> 'idle' AND query = $1",
        )
        .bind(&creating)
        .fetch_one(admin)
        .await
        .map_err(|e| e.to_string())?;
        if busy == 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    sqlx::query(&format!("DROP DATABASE IF EXISTS {name} WITH (FORCE)"))
        .execute(admin)
        .await
        .map(|_| ())
        .map_err(|e| e.to_string())
}

/// `Drop` から非同期の片付けを走らせる。別のスレッドに小さなランタイムを立てて待つ
/// （テストのランタイムの中では `block_on` できないため）。[`CLEANUP_TIMEOUT`] を過ぎたら諦めて
/// `Err` を返す。
///
/// 期限は 2 段で守る。ランタイムの中では `timeout` で Future を打ち切り、ランタイムは
/// `shutdown_background` で、DNS の解決などのブロッキング処理の終わりを待たずに捨てる。呼び出し側は
/// スレッドを `join` せず、結果を期限付きで受け取る（それでも戻らないスレッドは置いていく）。
pub(crate) fn run_detached<F>(fut: F) -> Result<(), String>
where
    F: Future<Output = Result<(), String>> + Send + 'static,
{
    let (tx, rx) = std::sync::mpsc::channel();
    // スレッドを作れなくても panic しない（panic 中の `Drop` から呼ばれると二重 panic で abort する）。
    let spawned = std::thread::Builder::new().spawn(move || {
        let result = match tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
        {
            Ok(rt) => {
                let result = rt.block_on(async {
                    tokio::time::timeout(CLEANUP_TIMEOUT, fut)
                        .await
                        .unwrap_or_else(|_| Err(format!("{CLEANUP_TIMEOUT:?} 待っても終わらない")))
                });
                rt.shutdown_background();
                result
            }
            Err(e) => Err(e.to_string()),
        };
        let _ = tx.send(result);
    });
    if let Err(e) = spawned {
        return Err(format!("片付けのスレッドを作れない: {e}"));
    }
    // ランタイム内の期限に、立ち上げと後始末のぶんの余裕を足して待つ。
    match rx.recv_timeout(CLEANUP_TIMEOUT + Duration::from_secs(5)) {
        Ok(result) => result,
        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => Err(format!(
            "{CLEANUP_TIMEOUT:?} 待っても片付けのスレッドが戻らない"
        )),
        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
            Err("片付けのスレッドが panic した".into())
        }
    }
}

/// 片付けの失敗を知らせる。テスト本体が既に落ちているときは、元の失敗を隠さないよう panic せずに
/// 書き出すだけにする（`Drop` 中の二重 panic はプロセスを abort させる）。
pub(crate) fn report_cleanup(what: &str, result: Result<(), String>) {
    let Err(e) = result else { return };
    if std::thread::panicking() {
        eprintln!("{what} を消せなかった: {e}");
    } else {
        panic!("{what} を消せなかった: {e}");
    }
}
