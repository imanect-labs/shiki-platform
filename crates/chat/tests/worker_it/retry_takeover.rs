//! 一時障害で失敗した生成の再試行が、本当に取り直されること（#1401）。
//!
//! 失敗したワーカーは確定せずにジョブを backoff 後へ回す（`jobq::fail`）。このとき run のリースを
//! 握ったままだと、backoff（初回 30 秒）がリース（ここでは 120 秒）より短いので、再配信された
//! ジョブの `claim_run` が取れずに ack され、run は `running` のまま誰にも続けられなかった。同じ
//! スレッドの後続の発話も先行 run 待ちで止まり、孤児回収（リースの 4 倍の猶予）まで動かない。
//! `messages_sent_during_generation_are_queued_and_run_in_order` が Coverage ジョブで 3 分待って
//! 落ちていたのはこの形（1 本目の生成が一時的に失敗すると、3 本ともそろわない）。
//!
//! 時間では待たない: backoff の経過は、ジョブの可視期限を今に戻して再現する。
//! 解放にも失敗した（または落ちた）ワーカーのリースが残っていても、ジョブは捨てずに先送りする。

use super::*;

/// どの要求にも 503 を返す OpenAI 互換のエンドポイント（再試行する一時障害を再現する）。
async fn unavailable_provider() -> String {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        while let Ok((mut sock, _)) = listener.accept().await {
            tokio::spawn(async move {
                let mut buf = [0u8; 16384];
                let _ = sock.read(&mut buf).await;
                let body =
                    r#"{"error":{"message":"temporarily unavailable","type":"server_error"}}"#;
                let resp = format!(
                    "HTTP/1.1 503 Service Unavailable\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            });
        }
    });
    format!("http://{addr}/v1")
}

/// run の状態・リースを手放したか・ジョブの id・ジョブが見えるまでの秒数（1 文で読んだもの）。
type Snapshot = (String, bool, Option<i64>, Option<f64>);

/// 一時障害の失敗は、試行のたびに run を取り直し（fencing +1）、上限で失敗を確定する。
///
/// 失敗したワーカーはリースを手放してからジョブを backoff へ回す。手放さないと、再配信された
/// ジョブが ack されて消え、run は `running` のまま残る（下のループが「ジョブが消えた」で落ちる）。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn transient_failure_is_retried_by_reclaiming_the_run() {
    let Some((pool, _db)) = isolated_setup("chat_retry_takeover").await else {
        return;
    };
    let tenant = format!("t-{}", uuid::Uuid::new_v4());
    let store = ChatStore::connect(pool.clone(), Arc::new(AllowAll), None)
        .await
        .unwrap();
    let workers = ChatWorker::new(
        pool.clone(),
        store.clone(),
        test_deps(rejecting_gateway(
            pool.clone(),
            unavailable_provider().await,
        )),
        WorkerConfig {
            system_prompt: "あなたはアシスタントです。".into(),
            model: Some("m".into()),
            // 初回の backoff（30 秒）より長いリース。取り直しがリースの失効に頼っていると取れない。
            lease_secs: 120,
            max_steps: 4,
            ..Default::default()
        },
    )
    .spawn(1);
    let _workers = AbortOnDrop(workers);

    let c = ctx(&tenant);
    let thread = store
        .create_thread(&c, "t", false, None, None)
        .await
        .unwrap();
    let res = store
        .post_message(
            &c,
            thread.id,
            "hi",
            &[],
            None,
            Some(false),
            false,
            &[],
            None,
        )
        .await
        .unwrap();

    // 状態を見て進める。backoff 中のジョブは可視期限を今に戻す（時間の経過の代わり）。
    // 処理中のジョブの可視期限はリースの 2 倍（240 秒）先、backoff は 30 秒・120 秒先なので、
    // 残りが 200 秒未満なら backoff 中と分かる。
    let mut fast_forwarded = 0;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(90);
    loop {
        // run とジョブは 1 文で読む（同じスナップショット）。2 文に分けると、間にワーカーが
        // リースの解放→backoff や失敗の確定→DLQ を済ませたとき、正常な再試行でも誤って落ちる。
        let (status, lease_released, job_id, wait): Snapshot = sqlx::query_as(
            "SELECT r.status, coalesce(r.lease_until <= now(), true), j.id, \
                    extract(epoch FROM j.visible_at - now())::float8 \
             FROM generation_run r \
             LEFT JOIN job_queue j ON j.queue = $3 AND j.payload->>'run_id' = r.run_id::text \
             WHERE r.run_id = $1 AND r.tenant_id = $2",
        )
        .bind(res.run_id)
        .bind(&tenant)
        .bind(chat::CHAT_GENERATION_QUEUE)
        .fetch_one(&pool)
        .await
        .unwrap();
        if status == "failed" {
            break;
        }
        let job = job_id.zip(wait);
        match job {
            None => panic!(
                "run が終わる前にジョブが消えた（再試行が run を取り直せずに ack された）: \
                 status={status}, 早送り {fast_forwarded} 回"
            ),
            Some((id, wait)) if wait > 5.0 && wait < 200.0 => {
                assert!(
                    lease_released,
                    "backoff へ回す前に、失敗したワーカーがリースを手放していること"
                );
                sqlx::query("UPDATE job_queue SET visible_at = now() WHERE id = $1")
                    .bind(id)
                    .execute(&pool)
                    .await
                    .unwrap();
                fast_forwarded += 1;
            }
            Some(_) => {}
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "失敗の確定まで進まない: status={status}, 早送り {fast_forwarded} 回"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    // 3 回とも run を取り直して生成し（fencing が試行ごとに進む）、最後の試行で失敗を確定した。
    let (attempt, fencing): (i32, i64) = sqlx::query_as(
        "SELECT attempt, fencing_token FROM generation_run WHERE run_id = $1 AND tenant_id = $2",
    )
    .bind(res.run_id)
    .bind(&tenant)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(fast_forwarded, 2, "backoff を挟んだ再試行が 2 回あること");
    assert_eq!(attempt, 3, "試行の上限（3 回）まで生成したこと");
    assert_eq!(fencing, 3, "試行のたびに run を取り直したこと");
}

/// 有効なリースを持つ別のワーカーがいて取れない run のジョブは、捨てずに先送りする。
///
/// 失敗したワーカーがリースの解放にも失敗した（DB 障害など）・プロセスごと落ちた場合が該当する。
/// ack すると run を続ける者がいなくなり、同じスレッドの後続も止まる。ここでは「解放できずに
/// 消えたワーカー」を、テストが直接 `claim_run` して有効なリースを残すことで作る。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn job_for_run_held_by_another_lease_is_deferred_not_dropped() {
    let Some((pool, _db)) = isolated_setup("chat_held_lease").await else {
        return;
    };
    let tenant = format!("t-{}", uuid::Uuid::new_v4());
    let store = ChatStore::connect(pool.clone(), Arc::new(AllowAll), None)
        .await
        .unwrap();
    let c = ctx(&tenant);
    let thread = store
        .create_thread(&c, "t", false, None, None)
        .await
        .unwrap();
    let res = store
        .post_message(
            &c,
            thread.id,
            "hi",
            &[],
            None,
            Some(false),
            false,
            &[],
            None,
        )
        .await
        .unwrap();
    // 失敗してリースを手放せずに消えたワーカー（有効なリースが 120 秒残る）。
    store
        .claim_run(res.run_id, "ghost", 120)
        .await
        .unwrap()
        .expect("queued の run は取れる");

    let workers = ChatWorker::new(
        pool.clone(),
        store.clone(),
        test_deps(stub_gateway(pool.clone())),
        WorkerConfig {
            system_prompt: "あなたはアシスタントです。".into(),
            model: Some("m".into()),
            lease_secs: 120,
            max_steps: 4,
            ..Default::default()
        },
    )
    .spawn(1);
    let _workers = AbortOnDrop(workers);

    // ワーカーがジョブを取り、取れない run なので先送りした（ジョブが残り、少し先に見える）ことを待つ。
    let mut lease_expired = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(90);
    loop {
        let (status, _released, job_id, wait): Snapshot = sqlx::query_as(
            "SELECT r.status, coalesce(r.lease_until <= now(), true), j.id, \
                    extract(epoch FROM j.visible_at - now())::float8 \
             FROM generation_run r \
             LEFT JOIN job_queue j ON j.queue = $3 AND j.payload->>'run_id' = r.run_id::text \
             WHERE r.run_id = $1 AND r.tenant_id = $2",
        )
        .bind(res.run_id)
        .bind(&tenant)
        .bind(chat::CHAT_GENERATION_QUEUE)
        .fetch_one(&pool)
        .await
        .unwrap();
        if status == "done" {
            assert!(lease_expired, "持ち主のリースが切れる前に生成しないこと");
            break;
        }
        assert!(
            job_id.is_some(),
            "run が終わる前にジョブが消えた（別のリースで取れない run のジョブを ack した）: status={status}"
        );
        // 持ち主のリースが切れる頃（残り約 120 秒＋1 秒）まで先送りされた。処理中なら 240 秒先、
        // 数秒ごとの見直しなら 2 秒先になる。
        if !lease_expired && wait.is_some_and(|w| w > 100.0 && w < 200.0) {
            // 持ち主が消えたままリースが切れ、先送りの期限が来た状態にする（時間の経過の代わり）。
            sqlx::query("UPDATE generation_run SET lease_until = now() WHERE run_id = $1")
                .bind(res.run_id)
                .execute(&pool)
                .await
                .unwrap();
            sqlx::query("UPDATE job_queue SET visible_at = now() WHERE id = $1")
                .bind(job_id)
                .execute(&pool)
                .await
                .unwrap();
            lease_expired = true;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "生成まで進まない: status={status}, リース失効済み={lease_expired}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}
