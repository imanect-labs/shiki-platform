//! 評価を始める前の確認: 評価専用 DB の用意と、worker が評価の設定と同じモデルを積んでいるか。

use std::str::FromStr as _;

use sqlx::postgres::PgConnectOptions;
use sqlx::{ConnectOptions as _, Connection as _};

use crate::settings::Settings;
use crate::BoxError;

/// `RAG_EVAL_DATABASE_URL` のデータベースが無ければ作る（同じサーバの `postgres` DB から）。
///
/// 評価は relay / consumer を自分で回すので、開発用の DB と分けて他の取り込みを拾わないようにする。
pub(crate) async fn ensure_database(url: &str) -> Result<(), BoxError> {
    let options = PgConnectOptions::from_str(url)?;
    let name = options
        .get_database()
        .ok_or("RAG_EVAL_DATABASE_URL にデータベース名がありません")?
        .to_owned();
    if !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
        return Err(format!("データベース名は英数字と _ に限ります: {name}").into());
    }
    let mut admin = options
        .database("postgres")
        .connect()
        .await
        .map_err(|e| format!("Postgres に接続できません（RAG_EVAL_DATABASE_URL）: {e}"))?;
    let exists: bool =
        sqlx::query_scalar("select exists(select 1 from pg_database where datname = $1)")
            .bind(&name)
            .fetch_one(&mut admin)
            .await?;
    if !exists {
        // 名前は上で英数字と _ に限っているので、識別子として埋め込んでよい。
        sqlx::query(&format!("create database \"{name}\""))
            .execute(&mut admin)
            .await?;
        eprintln!("rag_eval: データベース {name} を作りました");
    }
    admin.close().await?;
    Ok(())
}

/// worker が積んでいる埋め込み・リランカのモデルが評価の設定と同じか確かめる。
///
/// `HttpReranker::expect_model` は食い違っても警告するだけなので、そのままだと別のモデルで
/// 採点した結果が設定のモデル名で記録される。評価では食い違いをエラーにする。
pub(crate) async fn check_worker_models(settings: &Settings) -> Result<(), BoxError> {
    let url = format!("{}/healthz", settings.worker_url.trim_end_matches('/'));
    let health: serde_json::Value = reqwest::get(&url)
        .await
        .map_err(|e| format!("ingestion-worker に接続できません（RAG_EVAL_WORKER_URL）: {e}"))?
        .error_for_status()?
        .json()
        .await?;
    let model = |kind: &str| {
        health
            .pointer(&format!("/models/{kind}/id"))
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned)
    };
    for (kind, expected, var) in [
        (
            "embed",
            &settings.rag.embedding_model_version,
            "RAG_EVAL_EMBEDDING_MODEL",
        ),
        (
            "rerank",
            &settings.rag.relevance_model,
            "RAG_EVAL_RERANK_MODEL",
        ),
    ] {
        let actual =
            model(kind).ok_or_else(|| format!("{url} に models.{kind}.id がありません"))?;
        if &actual != expected {
            return Err(format!(
                "worker の {kind} モデル {actual} が {var}={expected} と違います（揃えてから回す）"
            )
            .into());
        }
    }
    Ok(())
}
