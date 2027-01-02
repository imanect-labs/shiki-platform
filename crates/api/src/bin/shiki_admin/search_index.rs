//! `shiki-admin search-index (rebuild|verify|status|cancel)`（手順は docs/guides/search-index-rebuild.md）。
//!
//! 検索の索引（Qdrant・Tantivy）を `rag_chunk` から作り直す・Postgres と突き合わせる。索引に書けるのは取り込みの
//! リーダー（動いている shiki-server の 1 プロセス）だけなので、このコマンドは実行を Postgres に記録し、進み具合を
//! 見るだけにする。見るのをやめても（Ctrl-C）実行は続き、サーバーが再起動しても続きから進む。

use std::time::Duration;

use anyhow::{bail, Context};
use api::config::AppConfig;
use authz::TenantId;
use rag::pipeline::index_run::admin::{self, IndexRunMode, IndexRunPlan, IndexRunStatus};
use rag::pipeline::index_run::{FULLTEXT, VECTOR};
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use sqlx::PgPool;

/// 進み具合を見る間隔。
const POLL: Duration = Duration::from_secs(5);
/// この間まったく進まなければ、サーバーが動いているかを確かめるよう知らせる。
const STALL: chrono::TimeDelta = chrono::TimeDelta::minutes(10);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Command {
    Rebuild,
    Verify,
    Status,
    Cancel,
}

#[derive(Debug, PartialEq, Eq)]
struct Options {
    command: Command,
    /// `None` は全テナント。
    tenant: Option<TenantId>,
    execute: bool,
    failed_only: bool,
}

fn parse(args: &[String]) -> anyhow::Result<Options> {
    let command = match args.first().map(String::as_str) {
        Some("rebuild") => Command::Rebuild,
        Some("verify") => Command::Verify,
        Some("status") => Command::Status,
        Some("cancel") => Command::Cancel,
        _ => bail!("rebuild・verify・status・cancel のいずれかが必要です"),
    };
    let (mut all, mut tenant, mut execute, mut failed_only) = (false, None, false, false);
    let mut it = args[1..].iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--all" => all = true,
            "--tenant" => {
                let v = it.next().context("--tenant に値が必要です")?;
                let parsed = TenantId::parse(v.as_str())
                    .map_err(|e| anyhow::anyhow!("--tenant が不正です: {e}"))?;
                tenant = Some(parsed);
            }
            "--execute" if command == Command::Rebuild => execute = true,
            "--failed" if command == Command::Rebuild => failed_only = true,
            other => bail!("不明な引数: {other}"),
        }
    }
    if all == tenant.is_some() {
        bail!("--all か --tenant <tenant> のどちらか 1 つが必要です");
    }
    Ok(Options {
        command,
        tenant,
        execute,
        failed_only,
    })
}

pub(crate) async fn run(args: &[String]) -> anyhow::Result<()> {
    let options = parse(args)?;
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
    let tenant = options.tenant.as_ref();
    let mode = match options.command {
        Command::Status => {
            let runs = admin::latest_status(&db, tenant).await?;
            if runs.is_empty() {
                println!("実行の記録はありません。");
            }
            for run in &runs {
                println!("{}", describe(run));
            }
            return Ok(());
        }
        Command::Cancel => {
            let n = admin::cancel(&db, tenant).await?;
            println!("{n} 件の実行を止めました（作り直した分は残ります）。");
            return Ok(());
        }
        Command::Verify => IndexRunMode::Verify,
        Command::Rebuild => {
            let lines: Vec<String> = if options.failed_only {
                let failed = admin::failed_nodes(&db, tenant).await?;
                failed
                    .iter()
                    .map(|f| format!("{}: やり直す文書 {} 件", f.tenant_id, f.nodes.len()))
                    .collect()
            } else {
                let plans = admin::plan(&db, tenant).await?;
                plans.iter().map(describe_plan).collect()
            };
            if lines.is_empty() {
                bail!("対象の文書がありません（テナントの指定を確かめてください）");
            }
            for line in lines {
                println!("{line}");
            }
            if !options.execute {
                println!("DRY-RUN のため何も書いていません。--execute で作り直します。");
                return Ok(());
            }
            if options.failed_only {
                IndexRunMode::RetryFailed
            } else {
                IndexRunMode::Rebuild
            }
        }
    };
    if !config.rag.enabled {
        bail!("社内文書の検索が無効（rag.enabled = false）なので、進めるサーバーがありません");
    }
    let operator = std::env::var("SUDO_USER")
        .or_else(|_| std::env::var("USER"))
        .unwrap_or_else(|_| "unknown".to_string());
    let (batch, started) =
        admin::start(&db, mode, tenant, &format!("shiki-admin:{operator}")).await?;
    if started.is_empty() {
        bail!(
            "始めたものはありません（すでに動いているか、対象がありません）。\
             search-index status で確かめてください"
        );
    }
    println!(
        "{} テナントの実行を始めました。見るのをやめても（Ctrl-C）続きます。",
        started.len()
    );
    watch(&db, batch).await
}

/// 終わるまで進み具合を出し、食い違いか失敗があればエラーで終わる。
async fn watch(db: &PgPool, batch: uuid::Uuid) -> anyhow::Result<()> {
    let mut shown = Vec::new();
    loop {
        let runs = admin::batch_status(db, batch).await?;
        let lines: Vec<String> = runs.iter().map(describe).collect();
        for line in lines.iter().filter(|l| !shown.contains(*l)) {
            println!("{line}");
        }
        shown = lines;
        if !runs.iter().any(IndexRunStatus::is_active) {
            let bad = runs.iter().filter(|r| !is_good(r)).count();
            if bad > 0 {
                bail!("{bad} テナントに、失敗・食い違い・中止があります");
            }
            if runs.iter().all(has_nothing) {
                println!("終わりましたが、対象のチャンクが 1 件もありません。テナントの指定を確かめてください。");
                return Ok(());
            }
            println!("すべて終わり、食い違いはありません。");
            return Ok(());
        }
        let latest = runs.iter().map(|r| r.updated_at).max();
        if latest.is_some_and(|t| chrono::Utc::now() - t > STALL) {
            println!(
                "しばらく進んでいません。shiki-server が動いているか、ログを確かめてください。"
            );
        }
        tokio::time::sleep(POLL).await;
    }
}

fn is_good(run: &IndexRunStatus) -> bool {
    run.phase == "done" && run.nodes_failed == 0 && run.report.is_clean()
}

/// Postgres にも索引にも、チャンクが 1 件も無かったか。
fn has_nothing(run: &IndexRunStatus) -> bool {
    run.report.expected == 0 && run.report.indexes.values().all(|d| d.found == 0)
}

fn describe_plan(plan: &IndexRunPlan) -> String {
    format!(
        "{}: 作り直す文書 {} 件（チャンク {} 件）・本文の無いファイル {} 件（対応する種類なら通常の取り込みに積みます）",
        plan.tenant_id, plan.nodes, plan.chunks, plan.files_without_body
    )
}

fn describe(run: &IndexRunStatus) -> String {
    use std::fmt::Write;
    let phase = match run.phase.as_str() {
        "rebuild" => "作り直し中",
        "verify" => "突き合わせ中",
        "done" => "完了",
        "failed" => "突き合わせに失敗",
        "cancelled" => "中止",
        other => other,
    };
    let mut out = format!("{}: {phase}", run.tenant_id);
    // 書き込み先は String なので失敗しない。
    if run.rebuilds {
        let _ = write!(
            out,
            "・済み {} / 残り {} / 対象外 {} / 失敗 {}",
            run.nodes_done,
            run.nodes_left(),
            run.nodes_skipped,
            run.nodes_failed
        );
    }
    let failing = run.attempts > 0 || run.nodes_failed > 0 || run.phase == "failed";
    if let (true, Some(error)) = (failing, &run.last_error) {
        let _ = write!(out, "（直近の失敗: {error}）");
    }
    if run.nodes_failed > admin::MAX_FAILED_NODES {
        out.push_str("・失敗が多く --failed では一部しかやり直せません。全部を作り直してください");
    }
    if run.phase == "done" {
        let report = &run.report;
        let _ = write!(out, "・あるはず {}", report.expected);
        for (key, diff) in &report.indexes {
            let name = match key.as_str() {
                VECTOR => "ベクタ",
                FULLTEXT => "全文",
                other => other,
            };
            let _ = write!(
                out,
                "・{name}: 足りない {} / 余り {}",
                diff.missing, diff.surplus
            );
        }
        let _ = write!(out, "・取り込み中で判定せず {}", report.unsettled);
        for e in &report.examples {
            let kind = if e.missing { "足りない" } else { "余り" };
            let _ = write!(out, "\n    {kind}（{}）: 文書 {}", e.index, e.node_id);
        }
    }
    out
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use rag::pipeline::index_run::{DiffExample, IndexDiff, VerifyReport};

    use super::*;

    fn args(s: &str) -> Vec<String> {
        s.split_whitespace().map(str::to_string).collect()
    }

    #[test]
    fn requires_exactly_one_scope_and_defaults_to_dry_run() {
        let o = parse(&args("rebuild --tenant acme")).unwrap();
        assert_eq!(o.tenant.as_ref().map(TenantId::as_str), Some("acme"));
        assert!(!o.execute && !o.failed_only);
        let o = parse(&args("rebuild --all --execute --failed")).unwrap();
        assert!(o.tenant.is_none() && o.execute && o.failed_only);
        for bad in [
            "",
            "rebuild",
            "rebuild --all --tenant acme",
            "rebuild --tenant",
            "rebuild --tenant a|b",
            "verify --all --execute",
            "purge --all",
        ] {
            assert!(parse(&args(bad)).is_err(), "{bad}");
        }
    }

    fn status(phase: &str) -> IndexRunStatus {
        IndexRunStatus {
            id: 1,
            tenant_id: "acme".into(),
            batch_id: uuid::Uuid::nil(),
            rebuilds: true,
            phase: phase.into(),
            nodes_total: 10,
            nodes_done: 6,
            nodes_skipped: 1,
            nodes_failed: 0,
            attempts: 0,
            last_error: None,
            report: VerifyReport::default(),
            started_at: chrono::Utc::now(),
            updated_at: chrono::Utc::now(),
            finished_at: None,
        }
    }

    #[test]
    fn describes_progress_failures_and_differences() {
        let line = describe(&status("rebuild"));
        assert!(
            line.contains("済み 6 / 残り 3 / 対象外 1 / 失敗 0"),
            "{line}"
        );
        let mut run = status("done");
        assert!(is_good(&run));
        run.nodes_failed = 1;
        run.last_error = Some("worker".into());
        assert!(!is_good(&run));
        assert!(describe(&run).contains("直近の失敗: worker"));
        run.nodes_failed = 0;
        run.report.indexes.insert(
            VECTOR.into(),
            IndexDiff {
                found: 4,
                missing: 2,
                surplus: 1,
            },
        );
        run.report.examples.push(DiffExample {
            index: VECTOR.into(),
            missing: true,
            node_id: uuid::Uuid::nil(),
        });
        assert!(!is_good(&run));
        let line = describe(&run);
        assert!(line.contains("ベクタ: 足りない 2 / 余り 1"), "{line}");
        assert!(line.contains("足りない（vector）: 文書 0000"), "{line}");
        for phase in ["cancelled", "failed"] {
            assert!(!is_good(&status(phase)));
        }
        assert!(!has_nothing(&run));
        assert!(has_nothing(&status("done")));
        run.nodes_failed = admin::MAX_FAILED_NODES + 1;
        assert!(describe(&run).contains("全部を作り直して"));
    }
}
