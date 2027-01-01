//! `shiki-admin resync-direct-shares`。
//!
//! ドライブの一覧に「共有」と出すための写し（`node_direct_share`）を、全テナントぶん OpenFGA に合わせ直す: 無い行を足し、
//! 権限の無くなった相手の行を消す。写しは表示だけに使うので、権限は変わらない。
//!
//! 起動時の埋め戻しは 1 回だけ走る。版の入れ替えの途中で済むと、その後に前の版のサーバーが変えた会話の共有は
//! 写しに入らない。入れ替えが終わってからこれを実行する。冪等で、稼働中に実行できる。

use anyhow::{bail, Context};
use api::config::AppConfig;
use authz::{
    client::{OpenFgaClient, OpenFgaConfig},
    model,
};
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use storage::DirectShareBackfill;

pub(crate) async fn run(args: &[String]) -> anyhow::Result<()> {
    if let Some(other) = args.first() {
        bail!("不明な引数: {other}");
    }
    let config = AppConfig::load().context("設定のロードに失敗")?;
    let db_options: PgConnectOptions = config
        .database
        .url
        .parse()
        .context("DATABASE_URL の解析に失敗")?;
    let db = PgPoolOptions::new()
        .max_connections(2)
        .connect_with(db_options.application_name("shiki-admin"))
        .await
        .context("Postgres へ接続できません")?;
    let http = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(10))
        .build()
        .context("HTTP クライアントの初期化に失敗")?;
    let fga = OpenFgaClient::connect(
        http,
        &OpenFgaConfig {
            base_url: config.authz.base_url.clone(),
            store_name: config.authz.store_name.clone(),
        },
        &model::default_model(),
    )
    .await
    .context("OpenFGA へ接続できません")?;
    match storage::redo_direct_share_backfill(&db, &fga)
        .await
        .context("写しを合わせ直せませんでした（もう一度実行してください）")?
    {
        DirectShareBackfill::Done { nodes, empty, .. } if nodes > 0 && nodes == empty => {
            bail!(
                "どのノードにも OpenFGA のタプルがありません。ストア名（{}）がサーバーと同じか確かめてください（写しは変えていません）",
                config.authz.store_name
            )
        }
        DirectShareBackfill::Done { nodes, copied, .. } => {
            println!("写しを合わせ直しました: 確かめたノード {nodes} 件・足した行 {copied} 件");
            Ok(())
        }
        DirectShareBackfill::AlreadyDone | DirectShareBackfill::Busy => {
            bail!("サーバーの埋め戻しと重なりました。終わってから、もう一度実行してください")
        }
    }
}
