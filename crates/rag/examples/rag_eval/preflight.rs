//! 評価を始める前の確認: 評価専用 DB の用意と、worker が評価の設定と同じモデルを積んでいるか。

use std::str::FromStr as _;

use sqlx::postgres::PgConnectOptions;
use sqlx::{ConnectOptions as _, Connection as _};

use crate::settings::Settings;
use crate::BoxError;

/// 評価が作った DB に置く印の表。これがある DB だけを評価専用とみなす（名前では判断しない）。
const OWNER_MARK: &str = "rag_eval_owner";

/// `RAG_EVAL_DATABASE_URL` のデータベースが無ければ作り、評価専用の印を置く。
///
/// 評価は relay / consumer を自分で回し、それらは全テナントの待ちを処理する。他の書き込みと混ざらない
/// よう、評価は **自分が作った（印のある）DB でしか動かない**。既にある DB に印が無ければ、名前に
/// かかわらず移行も取り込みもせずに止める（開発用・共有の DB を評価が変えない）。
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
        .clone()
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
    }
    admin.close().await?;

    let mut conn = options.connect().await?;
    if !exists {
        sqlx::query(&format!(
            "create table {OWNER_MARK} (created_at timestamptz not null default now())"
        ))
        .execute(&mut conn)
        .await?;
        eprintln!("rag_eval: 評価専用のデータベース {name} を作りました");
    }
    let owned: bool = sqlx::query_scalar("select to_regclass($1) is not null")
        .bind(OWNER_MARK)
        .fetch_one(&mut conn)
        .await?;
    conn.close().await?;
    if !owned {
        return Err(format!(
            "データベース {name} は評価が作ったものではありません（{OWNER_MARK} の印が無い）。\
             評価は他の取り込みを拾ったりスキーマを変えたりしないよう、自分で作った DB でしか動かない。\
             RAG_EVAL_DATABASE_URL に存在しない DB 名を指定する（CLI が作る）"
        )
        .into());
    }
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
