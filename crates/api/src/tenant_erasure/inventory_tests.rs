//! 設定の全項目を「テナントのデータの置き場所か」で分類する。
//!
//! 外部のサービスやディレクトリを足すときは、必ず設定の項目が増える。ここは `..` を使わずに分解しているので、
//! 項目を足すと**このファイルがコンパイルできなくなる**。次のどちらかを選んで直す。
//!
//! - テナントのデータを置く: [`Place`] に足し、消す処理と数える処理を書いて、`held` に入れる
//! - 置かない: `none` に理由を書く

use std::collections::HashSet;

use super::Place;
use crate::config::{
    AppConfig, ChatConfig, LlmConfig, SessionConfig, StorageConfig, TelemetryConfig, VectorConfig,
};

/// 項目がテナントのデータを置く場所。
fn held<T>(seen: &mut HashSet<Place>, _field: &T, places: &[Place]) {
    seen.extend(places.iter().copied());
}

/// 項目がテナントのデータを置かない理由。
fn none<T>(_field: &T, reason: &str) {
    assert!(!reason.is_empty());
}

fn classify_app(c: &AppConfig, seen: &mut HashSet<Place>) {
    let AppConfig {
        server,
        database,
        auth,
        authz,
        session,
        telemetry,
        storage,
        vector,
        llm,
        rag,
        help,
        bug_report,
        chat,
        websearch,
        tabular,
        secrets,
        data,
        workflow,
        gateway,
        office,
        insights,
        membership_reconcile,
        egress,
        map,
    } = c;
    none(server, "待ち受けの設定");
    held(seen, database, &[Place::Database]);
    held(seen, auth, &[Place::IdentityProvider]);
    held(seen, authz, &[Place::Permissions]);
    classify_session(session, seen);
    classify_telemetry(telemetry);
    classify_storage(storage, seen);
    classify_vector(vector, seen);
    classify_llm(llm, seen);
    classify_rag(rag, seen);
    none(help, "同梱のヘルプの索引。全テナント共通の文書だけ");
    none(
        bug_report,
        "報告は DB の表。外の送り先は受け取った側が管理する",
    );
    classify_chat(chat);
    none(websearch, "外の検索サービス。結果は保存しない");
    none(tabular, "隔離した実行だけ。終わると消える");
    none(
        secrets,
        "暗号文は DB の表。ここにあるのは全テナント共通の鍵",
    );
    none(data, "行は DB の表。ここにあるのは鍵と間隔");
    none(workflow, "履歴は DB の表");
    none(gateway, "アプリの実体は DB とオブジェクトストア");
    none(
        office,
        "Collabora は開いている間だけ写しを持つ。保存先はオブジェクトストア",
    );
    none(insights, "集計は DB の表");
    none(membership_reconcile, "照合の間隔");
    none(egress, "中継の接続先");
    none(map, "背景の地図。全テナント共通");
}

fn classify_session(c: &SessionConfig, seen: &mut HashSet<Place>) {
    let SessionConfig {
        redis_url,
        ttl_secs,
        secure,
        refresh_leeway_secs,
    } = c;
    held(seen, redis_url, &[Place::Sessions]);
    none(
        &(ttl_secs, secure, refresh_leeway_secs),
        "期限と Cookie の設定",
    );
}

fn classify_telemetry(c: &TelemetryConfig) {
    let TelemetryConfig {
        otlp_endpoint,
        service_name,
        log_format,
        trust_incoming_trace_context,
    } = c;
    none(
        otlp_endpoint,
        "RETAINED_OUTSIDE_DB に載せた（送り先の期限で消える）",
    );
    none(
        &(service_name, log_format, trust_incoming_trace_context),
        "出力の形",
    );
}

fn classify_storage(c: &StorageConfig, seen: &mut HashSet<Place>) {
    let StorageConfig {
        backend,
        s3,
        max_upload_size_bytes,
        upload_gc,
        audit_retention,
        version_storage,
    } = c;
    held(seen, &(backend, s3), &[Place::Objects]);
    none(
        &(
            max_upload_size_bytes,
            upload_gc,
            audit_retention,
            version_storage,
        ),
        "上限と保守の間隔",
    );
}

fn classify_vector(c: &VectorConfig, seen: &mut HashSet<Place>) {
    let VectorConfig { backend } = c;
    held(seen, backend, &[Place::SearchIndex]);
}

fn classify_llm(c: &LlmConfig, seen: &mut HashSet<Place>) {
    let LlmConfig {
        backend,
        base_url,
        api_key,
        default_model,
        models,
        context_window_tokens,
        langfuse,
        user_agent,
        session_header,
        display_name,
        providers,
        user_provider_rules,
        auto,
        first_response_timeout_secs,
        idle_timeout_secs,
        total_timeout_secs,
        limits,
        chatgpt,
        health,
    } = c;
    held(seen, langfuse, &[Place::LlmTraces]);
    held(seen, chatgpt, &[Place::PersonalCredential]);
    none(
        &(backend, base_url, api_key, providers, session_header),
        "LLM の提供元。送った文の扱いは提供元との契約による",
    );
    none(
        &(
            (default_model, models, context_window_tokens, user_agent),
            (display_name, user_provider_rules, auto, limits, health),
            (
                first_response_timeout_secs,
                idle_timeout_secs,
                total_timeout_secs,
            ),
        ),
        "モデルの一覧と上限",
    );
}

fn classify_chat(c: &ChatConfig) {
    let ChatConfig {
        enabled,
        redis_url,
        worker_concurrency,
        system_prompt,
        yui,
        lease_secs,
        max_steps,
        budget_max_tokens,
        budget_max_cost_usd_micros,
        max_tokens,
        parallel_read_tools,
        tool_search,
        timezone,
        classic_rag,
        sandbox_endpoint,
        sandbox_backend,
        app_builder,
    } = c;
    none(redis_url, "pub/sub だけ。Redis に値を残さない");
    none(
        &(sandbox_endpoint, sandbox_backend),
        "会話の間だけの作業領域。残す分はオブジェクトストアに置く",
    );
    none(
        &(
            (enabled, worker_concurrency, system_prompt, yui, lease_secs),
            (max_steps, budget_max_tokens, budget_max_cost_usd_micros),
            (max_tokens, parallel_read_tools, tool_search, timezone),
            (classic_rag, app_builder),
        ),
        "生成の設定。会話は DB の表",
    );
}

fn classify_rag(c: &rag::RagConfig, seen: &mut HashSet<Place>) {
    let rag::RagConfig {
        enabled,
        worker_base_url,
        worker_auth_token,
        qdrant_url,
        qdrant_api_key,
        embedding_model_version,
        index_data_dir,
        fulltext_max_open_indexes,
        fulltext_max_open_writers,
        fulltext_idle_secs,
        max_parse_bytes,
        readable_tags_max,
        over_fetch_tags,
        over_fetch_tenant_only,
        default_top_k,
        max_top_k,
        rerank_pool,
        relevance_high,
        relevance_low,
        min_rerank_score,
        relevance_model,
        consumer_concurrency,
        relay_poll_ms,
        job_vt_secs,
        job_max_attempts,
        query_hash_key,
    } = c;
    held(
        seen,
        &(qdrant_url, qdrant_api_key, index_data_dir),
        &[Place::SearchIndex],
    );
    none(
        &(worker_base_url, worker_auth_token),
        "取り込みの変換だけ。結果は DB と索引に置く",
    );
    none(
        &(
            (enabled, embedding_model_version, query_hash_key),
            (
                fulltext_max_open_indexes,
                fulltext_max_open_writers,
                fulltext_idle_secs,
            ),
            (max_parse_bytes, readable_tags_max, over_fetch_tags),
            (over_fetch_tenant_only, default_top_k, max_top_k),
            (rerank_pool, relevance_high, relevance_low, min_rerank_score),
            (relevance_model, consumer_concurrency, relay_poll_ms),
            (job_vt_secs, job_max_attempts),
        ),
        "検索と取り込みの調整値",
    );
}

/// 全項目に分類があり、どの [`Place`] にも対応する設定がある。
#[test]
fn every_config_field_is_classified_and_every_place_is_configured() {
    let config: AppConfig = serde_json::from_value(serde_json::json!({
        "server": { "host": "0.0.0.0", "port": 8080, "cors_allowed_origins": [] },
        "database": { "url": "postgres://localhost/x", "max_connections": 1 },
        "auth": {
            "issuer": "http://localhost/realms/shiki", "audience": "shiki-api", "jwks_ttl_secs": 300,
            "client_id": "shiki-web", "redirect_uri": "http://localhost/cb",
            "post_logout_redirect_uri": "http://localhost/", "scopes": "openid",
            "tenancy": "multi",
        },
        "authz": { "base_url": "http://localhost:1", "store_name": "shiki" },
        "session": {
            "redis_url": "redis://localhost", "ttl_secs": 1, "secure": true, "refresh_leeway_secs": 1,
        },
        "telemetry": { "service_name": "t", "log_format": "json" },
        "storage": { "backend": "s3" },
        "vector": { "backend": "qdrant" },
        "llm": { "backend": "stub" },
    }))
    .expect("最小の設定");
    let mut seen = HashSet::new();
    classify_app(&config, &mut seen);
    for place in Place::ALL {
        assert!(seen.contains(place), "{place:?} に対応する設定が無い");
    }
}
