//! `shiki-admin initial-admin --email <e> [--username <u>] [--org <o>] [--actor <id>]`（Phase 8.8）。
//!
//! 1 社専有（`auth.tenancy=single`）の組織に、最初の管理者を作る。中身は [`api::initial_admin`]。
//! 一時パスワードは標準出力にだけ出す（ログと監査には残さない）。

use anyhow::{bail, Context};
use api::{
    config::AppConfig,
    initial_admin::{ensure, ClaimedActor, InitialAdmin},
};
use authz::{
    client::{OpenFgaClient, OpenFgaConfig},
    model,
};
use sqlx::postgres::PgPoolOptions;

/// 引数をパースする。返す 2 つ目は `--actor`。
pub(crate) fn parse(args: &[String]) -> anyhow::Result<(InitialAdmin, Option<String>)> {
    let (mut email, mut username, mut org, mut actor) = (None, None, None, None);
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let slot = match a.as_str() {
            "--email" => &mut email,
            "--username" => &mut username,
            "--org" => &mut org,
            "--actor" => &mut actor,
            other => bail!("不明な引数: {other}"),
        };
        *slot = Some(
            it.next()
                .with_context(|| format!("{a} に値が必要です"))?
                .clone(),
        );
    }
    let email = email.context("--email が必要です")?;
    Ok((
        InitialAdmin {
            email,
            username,
            org,
        },
        actor,
    ))
}

/// 最初の管理者を用意する。
pub(crate) async fn run(args: &[String]) -> anyhow::Result<()> {
    let (admin, actor) = parse(args)?;
    let config = AppConfig::load().context("設定のロードに失敗")?;
    let db_options: sqlx::postgres::PgConnectOptions = config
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
        http.clone(),
        &OpenFgaConfig {
            base_url: config.authz.base_url.clone(),
            store_name: config.authz.store_name.clone(),
        },
        &model::default_model(),
    )
    .await
    .context("OpenFGA へ接続できません")?;

    let (claimed, source) = super::audit_viewer::claimed_actor(actor);
    let actor = ClaimedActor { claimed, source };
    let done = ensure(&db, &fga, &http, &config.auth, &admin, &actor).await?;
    println!(
        "管理者: {}（tenant={} org={} user={}）",
        done.username, done.tenant_id, done.org, done.user_id
    );
    if done.granted.is_empty() {
        println!("権限: すでに付いています（member・admin・audit_viewer）");
    } else {
        println!("権限: {} を付けました", done.granted.join("・"));
    }
    match done.temp_password {
        Some(password) => {
            println!("一時パスワード: {password}");
            println!("最初のログインで変更が必要です。この表示は保存されません（自分のパスワードを決める前なら、もう一度実行すると新しく発行します）。");
        }
        None => println!("パスワード: 変えていません（本人も分からないときは、Keycloak の管理画面で設定し直してください）"),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| (*x).to_string()).collect()
    }

    #[test]
    fn parses_arguments() {
        let (admin, actor) = parse(&s(&[
            "--email",
            "a@example.com",
            "--org",
            "acme",
            "--actor",
            "ops",
        ]))
        .unwrap();
        assert_eq!(admin.email, "a@example.com");
        assert_eq!(admin.org.as_deref(), Some("acme"));
        assert_eq!(admin.username, None);
        assert_eq!(actor.as_deref(), Some("ops"));
    }

    #[test]
    fn rejects_missing_or_unknown() {
        assert!(parse(&s(&[])).is_err());
        assert!(parse(&s(&["--email"])).is_err());
        assert!(parse(&s(&["--email", "a@example.com", "--tenant", "x"])).is_err());
    }
}
