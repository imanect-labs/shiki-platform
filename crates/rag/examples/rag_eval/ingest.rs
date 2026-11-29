//! 見本文書の取り込み: 本人の権限で StorageService に書き、取り込みパイプラインを回して待つ。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use rag::pipeline::{consumer, relay};
use uuid::Uuid;

use crate::settings::Settings;
use crate::wiring::Env;
use crate::BoxError;

/// 取り込む見本文書（`corpus.json` の 1 行）。
pub(crate) struct Doc {
    pub name: String,
    pub path: PathBuf,
}

/// 取り込んだ文書: 名前 → (file の id, 取り込みジョブの最終状態)。
pub(crate) type Ingested = HashMap<String, (Uuid, String)>;

/// `<corpus_dir>/corpus.json` の文書と、生成物の置き場（`<corpus_dir>/out/`）。
pub(crate) fn corpus_files(corpus_dir: &Path) -> Result<Vec<Doc>, BoxError> {
    let manifest: serde_json::Value =
        serde_json::from_slice(&std::fs::read(corpus_dir.join("corpus.json"))?)?;
    let docs = manifest
        .get("documents")
        .and_then(serde_json::Value::as_array)
        .ok_or("corpus.json に documents がありません")?;
    docs.iter()
        .map(|d| {
            let name = d
                .get("name")
                .and_then(serde_json::Value::as_str)
                .ok_or("corpus.json の name がありません")?;
            // 生成物の置き場の外を指す名前は読まない（build.py と同じ制約）。
            if name.contains(['/', '\\']) || name.starts_with('.') {
                return Err(format!("corpus.json の name が不正です: {name}").into());
            }
            let path = corpus_dir.join("out").join(name);
            if !path.is_file() {
                return Err(format!(
                    "{} がありません（先に corpus/build.py を実行する）",
                    path.display()
                )
                .into());
            }
            Ok(Doc {
                name: name.to_owned(),
                path,
            })
        })
        .collect()
}

fn content_type(name: &str) -> &'static str {
    match name.rsplit_once('.').map(|(_, ext)| ext) {
        Some("pdf") => "application/pdf",
        Some("docx") => "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        Some("md") => "text/markdown",
        _ => "text/plain",
    }
}

/// 取り込みジョブが終わった状態（`failed` は再試行の途中なので待つ）。
fn is_terminal(status: &str) -> bool {
    matches!(status, "succeeded" | "skipped" | "dead")
}

/// 評価以外のテナントの取り込み待ちがあれば止める。
///
/// relay は全テナントの outbox を、consumer は `rag_ingest` キュー全体を処理する。評価以外の文書を
/// 拾うと、その全文索引が評価の一時ディレクトリに書かれたまま ack され（実行後に消える）、blob も
/// 評価用バケットに無いので失敗・DLQ になり得る。書き込む前と、relay / consumer を回す**毎回の前**に
/// 確かめる（途中で他の書き込みが来ても拾う前に止まる）。
async fn ensure_no_foreign_work(env: &Env) -> Result<(), BoxError> {
    let tenant = env.ctx.tenant_id();
    let outbox: i64 = sqlx::query_scalar(
        "select count(*) from storage_event_outbox where processed_at is null and tenant_id <> $1",
    )
    .bind(tenant)
    .fetch_one(&env.pool)
    .await?;
    let queued: i64 =
        sqlx::query_scalar("select count(*) from job_queue where queue = $1 and tenant_id <> $2")
            .bind(rag::RAG_INGEST_QUEUE)
            .bind(tenant)
            .fetch_one(&env.pool)
            .await?;
    if outbox > 0 || queued > 0 {
        return Err(format!(
            "評価以外の取り込み待ちがあります（未処理の outbox {outbox} 件・rag_ingest のジョブ \
             {queued} 件）。評価はそれらまで処理してしまうので、評価専用の DB \
             （RAG_EVAL_DATABASE_URL の既定 shiki_rag_eval）で回すか、shiki-server に処理させてから回す"
        )
        .into());
    }
    Ok(())
}

/// 専用フォルダに見本文書を書き込み、全文書の取り込みが終わるまでパイプラインを回す。
pub(crate) async fn ingest(
    env: &Env,
    settings: &Settings,
    docs: &[Doc],
) -> Result<Ingested, BoxError> {
    ensure_no_foreign_work(env).await?;
    let folder = env
        .storage
        .create_folder(&env.ctx, None, "rag-eval", Some("rag-eval"))
        .await?;
    let mut files = Vec::with_capacity(docs.len());
    for doc in docs {
        let bytes = std::fs::read(&doc.path)?;
        let node = env
            .storage
            .write_file_internal(
                &env.ctx,
                Some(folder.id),
                &doc.name,
                &bytes,
                content_type(&doc.name),
                Some("rag-eval"),
            )
            .await?;
        files.push((doc.name.clone(), node.id));
    }
    let ids: Vec<Uuid> = files.iter().map(|(_, id)| *id).collect();
    let started = Instant::now();
    let deadline = Duration::from_secs(settings.ingest_timeout_secs);
    loop {
        ensure_no_foreign_work(env).await?;
        relay::relay_once(&env.pool, &env.pipeline.config).await?;
        let consumed = consumer::consume_once(&env.pipeline).await?;
        let statuses = job_statuses(env, &ids).await?;
        let done = ids
            .iter()
            .all(|id| statuses.get(id).is_some_and(|s| is_terminal(s)));
        if done {
            eprintln!(
                "rag_eval: 取り込み完了（{} 秒）",
                started.elapsed().as_secs()
            );
            return Ok(files
                .into_iter()
                .map(|(name, id)| {
                    let status = statuses.get(&id).cloned().unwrap_or_default();
                    (name, (id, status))
                })
                .collect());
        }
        if started.elapsed() > deadline {
            return Err(format!(
                "取り込みが {} 秒で終わりませんでした（状態: {statuses:?}）。shiki-server が同じ DB で \
                 動いていると outbox を取り合うので止める。worker の起動も確かめる",
                settings.ingest_timeout_secs
            )
            .into());
        }
        if consumed == 0 {
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    }
}

/// 各文書の最新の取り込みジョブの状態（本人のテナント・組織に絞る）。
async fn job_statuses(env: &Env, ids: &[Uuid]) -> Result<HashMap<Uuid, String>, BoxError> {
    let rows: Vec<(Uuid, String)> = sqlx::query_as(
        "select distinct on (node_id) node_id, status from rag_ingest_job \
         where tenant_id = $1 and org = $2 and node_id = any($3) \
         order by node_id, version desc, updated_at desc",
    )
    .bind(env.ctx.tenant_id())
    .bind(env.ctx.org())
    .bind(ids)
    .fetch_all(&env.pool)
    .await?;
    Ok(rows.into_iter().collect())
}
