//! ヘルプ検索の結果分類が `rag.search.results{source=help}` に計上されることを確かめる。
//!
//! 外部依存なし。カウンタはプロセス全体の global provider で読むため、ほかのヘルプ検索の
//! テストと混ざらないよう独立したテストバイナリにしている（このファイルのテストは 1 本だけ）。

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::pedantic
)]

#[path = "common/telemetry.rs"]
mod telemetry;

use std::sync::Arc;

use async_trait::async_trait;
use authz::{AuthContext, Principal};
use rag::help::{HelpConfig, HelpSearchService};
use rag::{EmbedInput, EmbedResponse, EmbeddingProvider, RagError};
use serde_json::json;
use sha2::{Digest, Sha256};

struct Embed {
    fail: bool,
}

#[async_trait]
impl EmbeddingProvider for Embed {
    fn model_version(&self) -> &str {
        "model-v1"
    }
    async fn embed(
        &self,
        _: &AuthContext,
        _: EmbedInput,
        _: &[String],
    ) -> Result<EmbedResponse, RagError> {
        if self.fail {
            return Err(RagError::Worker("offline".into()));
        }
        Ok(EmbedResponse {
            vectors: vec![vec![1.0, 0.0]],
            dimension: 2,
            model_version: "model-v1".into(),
        })
    }
}

fn ctx() -> AuthContext {
    AuthContext::new(
        Principal {
            kind: authz::PrincipalKind::User,
            id: "alice".into(),
            email: None,
            groups: vec![],
            roles: vec![],
            tenant_id: Some("a".into()),
        },
        "org".into(),
        authz::TenantId::parse("a").unwrap(),
    )
}

fn hash(b: &[u8]) -> String {
    format!("{:x}", Sha256::digest(b))
}

/// チャンク 1 件だけの最小コーパス（rag の help のユニットテストと同じ形）。
fn load(fail: bool) -> (tempfile::TempDir, HelpSearchService) {
    let dir = tempfile::tempdir().unwrap();
    let version = "a".repeat(40);
    let text = "設定からパスキーを登録します。";
    let chunk = json!({"schema_version":1,"corpus_version":version,
        "page_id":"security/passkey","chunk_id":"b".repeat(64),"title":"パスキーの登録",
        "heading_path":["手順"],"relative_url":"/help/security/passkey/#手順", "text":text,
        "status":"reviewed","content_sha256":hash(text.as_bytes())});
    let chunks = format!("{chunk}\n");
    let manifest = json!({"schema_version":1,"corpus_id":"shiki-help", "corpus_version":version,
        "source_commit":version,"visibility":"public","inclusion":"reviewed/final",
        "chunk_count":1,"asset_count":0,"chunks_bytes":chunks.len(),"chunks_sha256":hash(chunks.as_bytes())});
    let vectors = format!(
        "{}\n",
        json!({"chunk_id":"b".repeat(64),"vector":[1.0,0.0]})
    );
    let vm = json!({"schema_version":1,"corpus_version":version,"chunks_sha256":hash(chunks.as_bytes()),
        "model_version":"model-v1","dimension":2,"normalized":true,"query_prefix":"検索クエリ: ",
        "document_prefix":"検索文書: ","vectors_sha256":hash(vectors.as_bytes())});
    for (name, bytes) in [
        ("manifest.json", manifest.to_string()),
        ("chunks.jsonl", chunks),
        ("vectors.manifest.json", vm.to_string()),
        ("vectors.jsonl", vectors),
    ] {
        std::fs::write(dir.path().join(name), bytes).unwrap();
    }
    let config = HelpConfig {
        data_path: dir.path().to_str().unwrap().into(),
        ..HelpConfig::default()
    };
    let s = HelpSearchService::load(config, Arc::new(Embed { fail }))
        .unwrap()
        .unwrap();
    (dir, s)
}

/// ヘルプ検索も同じ outcome / reason の語彙で計上し、既存の縮退カウンタも残す。属性に検索語は出ない。
#[tokio::test]
async fn help_search_counts_results_by_outcome_without_query_text() {
    telemetry::install_meter();
    let count = |o, r| telemetry::search_results(o, r, "help");

    // 埋め込みが落ちて keyword だけ・一致なし → zero / degraded。
    let (_d1, s) = load(true);
    assert!(s
        .search(&ctx(), "HMARKjj42 給与台帳", 1)
        .await
        .unwrap()
        .is_empty());
    assert_eq!(count("zero", "degraded"), 1);
    assert_eq!(s.keyword_fallbacks(), 1, "既存の縮退カウンタも進む");
    assert!(telemetry::counter_points("shiki.help.keyword_fallbacks")
        .iter()
        .any(|(a, v)| a.get("reason").map(String::as_str) == Some("embedding_failed") && *v == 1));

    // 埋め込みは使えるが、コーパス（1 件）が要求件数に届かない → low / no_candidates。
    let (_d2, s) = load(false);
    assert_eq!(s.search(&ctx(), "パスキー", 2).await.unwrap().len(), 1);
    assert_eq!(count("low", "no_candidates"), 1);
    // 足りていれば hit（reason=none）。
    assert_eq!(s.search(&ctx(), "パスキー", 1).await.unwrap().len(), 1);
    assert_eq!(count("hit", "none"), 1);

    for v in telemetry::counter_attr_values("rag.search.results") {
        assert!(!v.contains("HMARKjj42") && !v.contains("パスキー"), "{v}");
    }
}
