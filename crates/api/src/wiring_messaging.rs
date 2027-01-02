//! 職員間メッセージ（Phase 14）の配線（`wiring.rs` から分割・行数規約）。

use std::sync::Arc;

use api::config::{AppConfig, WebSearchBackend};

/// メッセージのサービスとパーソナルエージェントの実行部を組む。
///
/// - 配信の起床は Redis（チャットと同じ接続先）。つながらなくてもプロセス内＋DB ポーリングで動く。
/// - リンクのプレビューは **外部接続のある構成だけ**（web 検索が実プロバイダで構成されている）。
///   未設定・Stub（テスト・エアギャップ）では取得自体を組まない（NFR-2 の外部接続必須機能）。
/// - 保存期間の削除は毎時回す（既定は無期限なので、期限を設定した org だけが対象）。
#[allow(clippy::too_many_arguments)]
pub(crate) async fn wire_messaging(
    config: &AppConfig,
    db: &sqlx::PgPool,
    authz: &Arc<dyn authz::AuthzClient>,
    storage: &Arc<storage::StorageService>,
    chat: Option<&Arc<chat::ChatStore>>,
    search: Option<&Arc<rag::SearchService>>,
    llm: Option<&Arc<llm_gateway::LlmGateway>>,
    egress_proxy: Option<&sandbox_client::egress_proxy::EgressProxy>,
) -> (
    Arc<messaging::MessagingService>,
    Option<Arc<dyn messaging::AgentRuntime>>,
) {
    let redis_url = config
        .chat
        .redis_url
        .clone()
        .unwrap_or_else(|| config.session.redis_url.clone());
    let hub = messaging::pubsub::Hub::connect(&redis_url).await;
    let mut service = messaging::MessagingService::new(
        db.clone(),
        Arc::clone(authz),
        hub,
        Arc::new(messaging::files::StorageFiles(Arc::clone(storage))),
    );
    let external = link_previews_enabled(config.websearch.backend);
    if external {
        // 運用者が設定した外部通信の中継（egress.proxy_url）を web.fetch・画像の取得と同じく使う。
        service = service.with_link_previews(messaging::preview::LinkPreviewer::new(
            Arc::new(sandbox_client::net_guard::SystemResolver),
            egress_proxy.cloned(),
        ));
    }
    messaging::retention::spawn_retention_timer(db.clone());
    let runtime = llm.map(|llm| {
        Arc::new(api::messaging_runtime::GatewayAgentRuntime {
            llm: Arc::clone(llm),
            authz: Arc::clone(authz),
            search: search.cloned(),
            chat: chat.cloned(),
            yui: config.chat.yui,
        }) as Arc<dyn messaging::AgentRuntime>
    });
    tracing::info!(
        link_previews = external,
        agent = runtime.is_some(),
        "職員間メッセージを有効化しました"
    );
    let service = Arc::new(service);
    if let Some(rt) = &runtime {
        service.spawn_approval_watcher(Arc::clone(rt));
    }
    (service, runtime)
}

/// リンクのプレビューを組むか（外部接続のある構成＝Web 検索が実プロバイダで構成されているときだけ）。
fn link_previews_enabled(backend: Option<WebSearchBackend>) -> bool {
    matches!(backend, Some(b) if b != WebSearchBackend::Stub)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn link_previews_need_an_external_search_backend() {
        // 未設定・Stub（エアギャップ・テスト）ではプレビューの取得自体を組まない。
        assert!(!link_previews_enabled(None));
        assert!(!link_previews_enabled(Some(WebSearchBackend::Stub)));
        assert!(link_previews_enabled(Some(WebSearchBackend::Searxng)));
    }
}
