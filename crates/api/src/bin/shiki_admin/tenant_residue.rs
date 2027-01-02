//! `shiki-admin tenant-residue --tenant <t>` — 撤去したテナントのデータが残っていないかを調べる（読み取り専用）。
//!
//! テナントのデータを置く全ての場所（[`api::tenant_erasure::Place`]）を読み、種類と件数を出す。残りが 1 件でも
//! あるか、**調べられない置き場所があれば 0 以外で終わる**。監査ログや台帳など保持するものは、
//! 分けて出す。調べ方は `DELETE /admin/tenants/{id}` が完了の判定に使うものと同じ
//! （[`api::tenant_erasure`]）。
//!
//! 全文索引はサーバのディスクにあるので、サーバと同じコンテナの中で実行する。

use std::sync::Arc;

use anyhow::{bail, Context};
use api::{config::AppConfig, tenant_erasure::Stores};
use authz::TenantId;

/// 引数をパースする。
pub(crate) fn parse(args: &[String]) -> anyhow::Result<TenantId> {
    let tenant = match args {
        [flag, tenant] if flag == "--tenant" => tenant,
        _ => bail!("使い方: shiki-admin tenant-residue --tenant <t>"),
    };
    TenantId::parse(tenant.as_str())
        .map_err(|e| anyhow::anyhow!("--tenant が tenant_id として不正です: {e}"))
}

pub(crate) async fn run(args: &[String]) -> anyhow::Result<()> {
    let tenant = parse(args)?;
    let config = AppConfig::load().context("設定のロードに失敗")?;
    let report = Stores::from_config(Arc::new(config))?
        .inspect(&tenant)
        .await;
    println!("テナント {tenant} の残り\n\n{}", report.render());
    if report.is_clean() {
        println!("残り 0 件です。");
        return Ok(());
    }
    let places: Vec<&str> = report.unfinished().iter().map(|p| p.label()).collect();
    bail!(
        "残り {} 件。残りがあるか調べられない置き場所: {}",
        report.total(),
        places.join("、")
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| (*s).to_string()).collect()
    }

    #[test]
    fn parses_only_a_valid_tenant() {
        assert_eq!(parse(&args(&["--tenant", "acme"])).unwrap(), "acme");
        for bad in [
            &[][..],
            &["--tenant"],
            &["--tenant", "a/b"],
            &["--tenant", "a", "x"],
            &["acme", "--tenant"],
        ] {
            assert!(parse(&args(bad)).is_err(), "{bad:?}");
        }
    }
}
