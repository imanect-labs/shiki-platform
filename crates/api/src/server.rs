//! ルータ構築。**全エンドポイントは [`route_table`] の宣言的マップからのみ登録される**
//! （「エンドポイント→必要スコープ」の一律強制・architecture-invariants / #91 M-1）。
//! 表に載せずにルートを増やすことはできず、非 Public エントリは OpenAPI 仕様との
//! 整合テスト（`route_table_matches_openapi`）で宣言漏れを検出する。
//!
//! 唯一の例外は WOPI（`/wopi/**`・トークン認証の別面・Task 11.6）。cookie セッションを
//! 使わず WOPI 仕様の access_token クエリで認証するため表のポリシー語彙に載らず、
//! `office.enabled` 時のみ `crates/office` のルータを merge する。認証＋毎呼び出し
//! ReBAC はルータ内部の共通前段が一律に強制する（ハンドラ個別チェックではない）。

use axum::{
    http::header,
    response::IntoResponse,
    routing::{delete, get, patch, post, put, MethodRouter},
};

mod build;
mod http_util;
pub(crate) mod rejection;
pub use build::build_router;

use crate::{health, openapi, routes, state::AppState};

/// エンドポイントのアクセスポリシー（必要スコープの宣言）。
///
/// ハンドラ個別の認証チェックを禁じ、ポリシー種別ごとに単一の middleware を
/// 一律適用するための閉じた語彙。データアクセスの認可（OpenFGA check）は
/// この下の `AuthContext` ＋ `StorageService` チョークポイントが担う。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AccessPolicy {
    /// 認証不要（ヘルス・BFF 認証エンドポイント・OpenAPI 配布）。標準 30s タイムアウト。
    Public,
    /// BFF セッション必須（標準 30s タイムアウト）。
    Session,
    /// BFF セッション必須・長時間許容（300s。finalize のサーバ側ハッシュ/コピー等）。
    SessionLongRunning,
    /// BFF セッション必須・**タイムアウト無し**（SSE ストリーミング。生成の逐次配信で
    /// 接続が長時間開いたままになるため 30s/300s のタイムアウトと衝突させない）。
    SessionStreaming,
    /// BFF セッション必須＋**組織管理者**（`organization#admin`・管理コンソールの API・標準 30s）。
    /// パスは `/org-admin/*` に限る（プロビジョナの `/admin/*` と混ぜない）。
    OrgAdmin,
    /// BFF セッション必須＋**監査閲覧者**（`organization#audit_viewer`・監査ログの検索と書き出し・
    /// #634・標準 30s）。admin とは独立（管理者でない監査担当者も通る）。パスは `/org-audit/*` に限る。
    OrgAuditor,
    /// provisioner service account の Bearer JWT 必須（admin プレーン・300s）。
    /// config（provisioner 資格情報＋admin base）が無ければルートごと不在（fail-closed）。
    Provisioner,
}

/// 1 エンドポイントの宣言（パス・メソッド・ポリシー・ハンドラ登録）。
pub struct RouteDecl {
    pub path: &'static str,
    /// 宣言メソッド（OpenAPI 整合テストで実体と突合する）。
    pub methods: &'static [&'static str],
    pub policy: AccessPolicy,
    handler: fn() -> MethodRouter<AppState>,
}

impl RouteDecl {
    /// ルート宣言を組む（route_table と分離宣言ファイルの共通コンストラクタ）。
    pub(crate) fn new(
        path: &'static str,
        methods: &'static [&'static str],
        policy: AccessPolicy,
        handler: fn() -> MethodRouter<AppState>,
    ) -> Self {
        RouteDecl {
            path,
            methods,
            policy,
            handler,
        }
    }
}

/// 全エンドポイントの単一定義（宣言的スコープマップ）。
///
/// ルータは本表からのみ構築されるため、「表に無いエンドポイント」は存在できない。
/// 追加時はポリシーの宣言が必須になり、認可レイヤの適用漏れが構造的に起きない。
#[allow(clippy::too_many_lines)] // 全エンドポイントの宣言的マップ（分割すると一覧性を損なう）。
pub fn route_table() -> Vec<RouteDecl> {
    use AccessPolicy::{Provisioner, Public, Session, SessionLongRunning, SessionStreaming};
    fn r(
        path: &'static str,
        methods: &'static [&'static str],
        policy: AccessPolicy,
        handler: fn() -> MethodRouter<AppState>,
    ) -> RouteDecl {
        RouteDecl {
            path,
            methods,
            policy,
            handler,
        }
    }
    let mut table = vec![
        // --- Public（認証不要。/auth/* はセッション確立前に叩く。logout は内部で CSRF 自己検証） ---
        r("/healthz", &["GET"], Public, || get(health::healthz)),
        r("/readyz", &["GET"], Public, || get(health::readyz)),
        // 動いているイメージのコミットとビルド日時（外部から版を確かめる用。Public なので OpenAPI には載せない）。
        r("/version", &["GET"], Public, || get(health::version)),
        r("/auth/login", &["GET"], Public, || get(routes::auth::login)),
        r("/auth/callback", &["GET"], Public, || {
            get(routes::auth::callback)
        }),
        r("/auth/logout", &["POST"], Public, || {
            post(routes::auth::logout)
        }),
        r("/auth/session", &["GET"], Public, || {
            get(routes::auth::session)
        }),
        // OIDC Back-Channel Logout の受け口（Keycloak → RP・#91）。ブラウザ由来ではないため
        // Public だが、ハンドラ内で logout_token（署名/iss/aud/events/nonce）を検証する。
        r("/auth/backchannel-logout", &["POST"], Public, || {
            post(routes::auth::backchannel_logout)
        }),
        r("/api-docs/openapi.json", &["GET"], Public, || {
            get(openapi_handler)
        }),
        // --- Session（メタ操作・標準 30s） ---
        r("/me", &["GET"], Session, || get(routes::get_me)),
        // ログイン方法・端末（本人の token で Keycloak Account API を読む／セッションを切る）。
        r("/me/security", &["GET"], Session, || {
            get(routes::me_security::get_security)
        }),
        r("/me/sessions", &["GET", "DELETE"], Session, || {
            get(routes::me_security::list_sessions)
                .delete(routes::me_security::sign_out_other_sessions)
        }),
        r("/me/sessions/{id}", &["DELETE"], Session, || {
            delete(routes::me_security::sign_out_session)
        }),
        // カスタム指示（設定 → パーソナライズ・本人の分だけ・#900。chat 無効では 503）。
        r("/me/custom-instructions", &["GET", "PUT"], Session, || {
            get(routes::me_custom_instructions::get_custom_instructions)
                .put(routes::me_custom_instructions::put_custom_instructions)
        }),
        // ユーザー設定（設定 → チャット／表示・本人の分だけ・#952。chat 無効では 503）。
        r("/me/preferences", &["GET", "PUT"], Session, || {
            get(routes::me_preferences::get_preferences)
                .put(routes::me_preferences::put_preferences)
        }),
        // ホームの「今日のこと」（本人の承認待ち・ワークフロー実行の集計・今月の利用量・#965）。
        r("/me/approvals", &["GET"], Session, || {
            get(routes::me_today::list_pending_approvals)
        }),
        r("/me/workflow-runs", &["GET"], Session, || {
            get(routes::me_today::workflow_run_digest)
        }),
        r("/me/usage", &["GET"], Session, || {
            get(routes::me_today::my_usage)
        }),
        // ChatGPT プランの接続（プレビュー環境の個人利用・#854。無効な環境では 404）。
        r("/me/chatgpt", &["GET", "DELETE"], Session, || {
            get(routes::me_chatgpt::get_chatgpt).delete(routes::me_chatgpt::disconnect_chatgpt)
        }),
        r("/me/chatgpt/login", &["POST"], Session, || {
            post(routes::me_chatgpt::start_chatgpt_login)
        }),
        r("/me/chatgpt/callback", &["POST"], Session, || {
            post(routes::me_chatgpt::complete_chatgpt_login)
        }),
        // パスキー登録・OTP 設定・パスワード変更・資格情報削除を Keycloak の画面で始める（302）。
        r("/auth/action", &["GET"], Session, || {
            get(routes::auth::start_account_action)
        }),
        r("/folders", &["POST"], Session, || {
            post(routes::folders::create_folder)
        }),
        r("/folders/{id}", &["PATCH", "DELETE"], Session, || {
            patch(routes::folders::update_folder).delete(routes::folders::delete_folder)
        }),
        r("/folders/{id}/restore", &["POST"], Session, || {
            post(routes::folders::restore_folder)
        }),
        r("/nodes", &["GET"], Session, || {
            get(routes::folders::list_children)
        }),
        r("/nodes/by-name", &["GET"], Session, || {
            get(routes::folders::find_child_by_name)
        }),
        r("/nodes/{id}/breadcrumb", &["GET"], Session, || {
            get(routes::folders::breadcrumb)
        }),
        r("/trash", &["GET"], Session, || {
            get(routes::folders::list_trash)
        }),
        r(
            "/nodes/{id}/shares",
            &["PUT", "DELETE", "GET"],
            Session,
            || {
                put(routes::shares::share_node)
                    .delete(routes::shares::unshare_node)
                    .get(routes::shares::list_shares)
            },
        ),
        // 資料のチャンネル共有（design §4.14・閲覧だけ・owner かつチャンネルの参加者）。
        r("/nodes/{id}/channel-shares", &["GET"], Session, || {
            get(routes::channel_shares::list_channel_shares)
        }),
        r(
            "/nodes/{id}/channel-shares/{channel_id}",
            &["PUT", "DELETE"],
            Session,
            || {
                put(routes::channel_shares::share_with_channel)
                    .delete(routes::channel_shares::unshare_from_channel)
            },
        ),
        // チャンネルに共有されている資料（参加者だけ・自分が読めるものだけ）。
        r("/messaging/channels/{id}/files", &["GET"], Session, || {
            get(routes::channel_shares::list_channel_files)
        }),
        r("/shares/shared-with-me", &["GET"], Session, || {
            get(routes::shares::shared_with_me)
        }),
        // 共有リンク（#342）。発行/一覧/失効/延長は owner ゲート、redeem は認証のみ（失敗は一律 403）。
        r("/nodes/{id}/share-links", &["GET", "POST"], Session, || {
            get(routes::share_links::list_share_links).post(routes::share_links::create_share_link)
        }),
        r(
            "/share-links/{link_id}",
            &["DELETE", "PATCH"],
            Session,
            || {
                delete(routes::share_links::revoke_share_link)
                    .patch(routes::share_links::extend_share_link)
            },
        ),
        r("/share-links/redeem", &["POST"], Session, || {
            post(routes::share_links::redeem_share_link)
        }),
        // redeem 済み user の可視化と per-user 個別取消（owner ゲート・#369 C-3 / #375）。
        r("/share-links/{link_id}/grants", &["GET"], Session, || {
            get(routes::share_links::list_share_link_grants)
        }),
        r(
            "/share-links/{link_id}/grants/{user_id}",
            &["DELETE"],
            Session,
            || delete(routes::share_links::revoke_share_link_grant),
        ),
        r("/directory/users", &["GET"], Session, || {
            get(routes::directory::search_users)
        }),
        r("/directory/roles", &["GET"], Session, || {
            get(routes::directory::search_roles)
        }),
        r("/directory/users/names", &["POST"], Session, || {
            post(routes::directory::resolve_user_names)
        }),
        // permission-aware 検索（Phase 2・二段 authz は rag::SearchService 内で一律強制）。
        r("/search", &["POST"], Session, || {
            post(routes::search::search)
        }),
        // 取りこぼし診断（本人のセッションで呼ぶ内部 API・読めない文書は区別しない 404）。
        r("/search/diagnose", &["POST"], Session, || {
            post(routes::search::diagnose)
        }),
        // --- アーティファクト共通枠（Task 6.1・バージョン付き共有本文） ---
        r("/artifacts", &["GET", "POST"], Session, || {
            get(routes::artifacts::list_artifacts).post(routes::artifacts::create_artifact)
        }),
        r("/artifacts/{id}", &["GET", "DELETE"], Session, || {
            get(routes::artifacts::get_artifact).delete(routes::artifacts::delete_artifact)
        }),
        r(
            "/artifacts/{id}/versions",
            &["GET", "POST"],
            Session,
            || get(routes::artifacts::list_versions).post(routes::artifacts::append_version),
        ),
        r(
            "/artifacts/{id}/versions/{version}",
            &["GET"],
            Session,
            || get(routes::artifacts::get_version),
        ),
        r(
            "/artifacts/{id}/shares",
            &["PUT", "DELETE", "GET"],
            Session,
            || {
                put(routes::artifacts::share_artifact)
                    .delete(routes::artifacts::unshare_artifact)
                    .get(routes::artifacts::list_artifact_shares)
            },
        ),
        // --- 構造化データ（Task 9.2/9.3/9.5）: 宣言は data_route_decls に分離 ---
        // --- 会話の図（Yui の ```ui）のボタン（#604） ---
        r(
            "/threads/{thread_id}/messages/{message_id}/ui-actions",
            &["POST"],
            Session,
            || post(routes::ui_actions::invoke_chat_ui_action),
        ),
        r(
            "/threads/{thread_id}/messages/{message_id}/ui-bindings",
            &["POST"],
            Session,
            || post(routes::ui_actions::bind_chat_ui_workflow),
        ),
        r(
            "/threads/{thread_id}/ui-runs/{run_id}",
            &["GET"],
            Session,
            || get(routes::ui_actions::get_chat_ui_run),
        ),
        // --- skill（Task 6.7・保存時検証つき。共有は /artifacts/{id}/shares を流用） ---
        r("/skills/catalog", &["GET"], Session, || {
            get(routes::skills_catalog::list_skill_catalog)
        }),
        r("/skills/registry", &["GET"], Session, || {
            get(routes::skills_registry::list_skill_registry)
        }),
        r("/skills/registry/import", &["POST"], Session, || {
            post(routes::skills_registry::import_skill)
        }),
        r("/skills/installations", &["GET", "POST"], Session, || {
            get(routes::skills_registry::list_skill_installations)
                .post(routes::skills_registry::install_skill)
        }),
        r("/skills/installations/{name}", &["DELETE"], Session, || {
            axum::routing::delete(routes::skills_registry::uninstall_skill)
        }),
        r("/skills/{id}/publish", &["POST"], Session, || {
            post(routes::skills_registry::publish_skill)
        }),
        r("/skills", &["POST"], Session, || {
            post(routes::skills::create_skill)
        }),
        r("/skills/{id}", &["GET", "PUT"], Session, || {
            get(routes::skills::get_skill).put(routes::skills::update_skill)
        }),
        r("/skills/{id}/versions/{version}", &["GET"], Session, || {
            get(routes::skills::get_skill_version)
        }),
        // --- ミニアプリ（Task 6.10・部品はバンドル権限で解決） ---
        r("/mini-apps", &["POST"], Session, || {
            post(routes::mini_apps::create_mini_app)
        }),
        r("/mini-apps/{id}", &["PUT"], Session, || {
            put(routes::mini_apps::update_mini_app)
        }),
        // 束ねるワークフローの入力の手がかり（画面のエディタの部品の候補と突き合わせ・GAP-12）。
        r("/mini-apps/workflow-inputs", &["POST"], Session, || {
            post(routes::mini_apps::mini_app_workflow_inputs)
        }),
        // 保存の前の、画面の入力と入力項目の突き合わせ（「書く」タブ・保存と同じ関数・BUG-221）。
        r("/mini-apps/input-check", &["POST"], Session, || {
            post(routes::mini_apps::mini_app_input_check)
        }),
        // 束ねる部品の新しいバージョンと、上げると変わるところ（画面のエディタの版を上げる操作・GAP-11）。
        r("/mini-apps/pin-updates", &["POST"], Session, || {
            post(routes::mini_apps::mini_app_pin_updates)
        }),
        r("/mini-apps/{id}/resolved", &["GET"], Session, || {
            get(routes::mini_apps::resolve_mini_app)
        }),
        r("/mini-apps/{id}/publish", &["POST"], Session, || {
            post(routes::mini_apps::publish_mini_app)
        }),
        r("/mini-apps/{id}/publish-preview", &["GET"], Session, || {
            get(routes::mini_apps::preview_mini_app_publish)
        }),
        r("/mini-apps/{id}/ui-actions", &["POST"], Session, || {
            post(routes::mini_apps::invoke_mini_app_action)
        }),
        r("/mini-apps/{id}/runs", &["GET"], Session, || {
            get(routes::mini_apps::list_mini_app_runs)
        }),
        r("/mini-apps/{id}/runs/{run_id}", &["GET"], Session, || {
            get(routes::mini_apps::get_mini_app_run)
        }),
        // 使う人の権限の確かめ（GAP-37・作る人は相手ごと、使う人は自分）。
        r("/mini-apps/{id}/access-check", &["POST"], Session, || {
            post(routes::access_check::check_mini_app_access)
        }),
        r("/mini-apps/{id}/access", &["GET"], Session, || {
            get(routes::access_check::my_mini_app_access)
        }),
        r(
            "/threads/{thread_id}/messages/{message_id}/save-as-app",
            &["POST"],
            Session,
            || post(routes::mini_apps::save_yui_app),
        ),
        // --- ワークフロー IR（Task 10.1a・保存時検証 V1〜V7・artifact の上） ---
        r("/workflows", &["GET", "POST"], Session, || {
            get(routes::workflows::list_workflows).post(routes::workflows::create_workflow)
        }),
        r("/workflows/validate", &["POST"], Session, || {
            post(routes::workflows::validate_workflow)
        }),
        // スケジュールの次の実行の見通し（発火と同じ読み方・BUG-95）。
        r("/workflows/schedule-preview", &["POST"], Session, || {
            post(routes::workflows::preview_schedule)
        }),
        // AI エージェントの設定の天井（読んでよいサイト・手順の上限・BUG-6）。
        r("/workflows/agent-settings", &["GET"], Session, || {
            get(routes::workflows::get_agent_settings)
        }),
        // 試運転の下見（会話の AI の試運転の承認カード・id だけを受ける・D-197）。
        r("/workflows/try-preview", &["GET"], Session, || {
            get(routes::workflows::try_preview)
        }),
        r("/workflows/{id}", &["GET", "PUT"], Session, || {
            get(routes::workflows::get_workflow).put(routes::workflows::update_workflow)
        }),
        r(
            "/workflows/{id}/versions/{version}",
            &["GET"],
            Session,
            || get(routes::workflows::get_workflow_version),
        ),
        // 使う人の権限の確かめ（GAP-37・手動の実行で要る権限を共有の相手ごとに）。
        r("/workflows/{id}/access-check", &["POST"], Session, || {
            post(routes::access_check::check_workflow_access)
        }),
        r("/workflows/{id}/access", &["GET"], Session, || {
            get(routes::access_check::my_workflow_access)
        }),
        // 対話トリガの run 起動＋実行履歴（Stage A W3）。
        r("/workflows/{id}/registration", &["GET"], Session, || {
            get(routes::workflows::get_registration)
        }),
        r(
            "/workflows/{id}/versions/{version}/consent-plan",
            &["GET"],
            Session,
            || get(routes::workflows::consent_plan),
        ),
        r("/workflows/{id}/enable", &["POST"], Session, || {
            post(routes::workflows::enable_workflow)
        }),
        r("/workflows/{id}/disable", &["POST"], Session, || {
            post(routes::workflows::disable_workflow)
        }),
        // Webhook の受け口（editor 以上・engine.md §5.7.2）。受信そのものは hooks リスナ（別ポート）が受ける。
        r(
            "/workflows/{id}/webhooks",
            &["GET", "POST"],
            Session,
            || get(routes::workflows::list_webhooks).post(routes::workflows::issue_webhook),
        ),
        r(
            "/workflows/{id}/webhooks/{webhook_id}/rotate-secret",
            &["POST"],
            Session,
            || post(routes::workflows::rotate_webhook_secret),
        ),
        r(
            "/workflows/{id}/webhooks/{webhook_id}/rotate-url",
            &["POST"],
            Session,
            || post(routes::workflows::rotate_webhook_url),
        ),
        r(
            "/workflows/{id}/webhooks/{webhook_id}/deliveries",
            &["GET"],
            Session,
            || get(routes::workflows::list_webhook_deliveries),
        ),
        r("/workflows/{id}/layout", &["GET", "PUT"], Session, || {
            get(routes::workflows::get_workflow_layout).put(routes::workflows::put_workflow_layout)
        }),
        r("/workflows/{id}/runs", &["GET", "POST"], Session, || {
            get(routes::workflows::list_workflow_runs).post(routes::workflows::start_workflow_run)
        }),
        r("/workflows/{id}/runs/{run_id}", &["GET"], Session, || {
            get(routes::workflows::get_workflow_run)
        }),
        r(
            "/workflows/{id}/runs/{run_id}/steps",
            &["GET"],
            Session,
            || get(routes::workflows::get_workflow_step),
        ),
        r(
            "/workflows/{id}/runs/{run_id}/events",
            &["GET"],
            Session,
            || get(routes::workflows::list_workflow_run_events),
        ),
        r(
            "/workflows/{id}/runs/{run_id}/events/stream",
            &["GET"],
            SessionStreaming,
            || get(routes::workflows::stream_workflow_run_events),
        ),
        r(
            "/workflows/{id}/runs/{run_id}/cancel",
            &["POST"],
            Session,
            || post(routes::workflows::cancel_workflow_run),
        ),
        r(
            "/workflows/{id}/runs/{run_id}/retry",
            &["POST"],
            Session,
            || post(routes::workflows::retry_workflow_run),
        ),
        // --- シークレット（Task 10.9・write-only / use-only・平文の読み返しルートは無い） ---
        r("/secrets", &["GET", "POST"], Session, || {
            get(routes::secrets::list_secrets).post(routes::secrets::create_secret)
        }),
        r("/secrets/{id}", &["GET", "PUT", "DELETE"], Session, || {
            get(routes::secrets::get_secret)
                .put(routes::secrets::rotate_secret)
                .delete(routes::secrets::delete_secret)
        }),
        r("/secrets/{id}/binding", &["PATCH"], Session, || {
            patch(routes::secrets::update_binding)
        }),
        // --- チャット（Phase 3）。生成は接続非依存ジョブ（Task 3.11）で SSE は別ポリシ。 ---
        r("/threads", &["GET", "POST"], Session, || {
            get(routes::chat::list_threads).post(routes::chat::create_thread)
        }),
        r(
            "/threads/{id}",
            &["GET", "PATCH", "DELETE"],
            Session,
            || {
                get(routes::chat::get_thread)
                    .patch(routes::chat_manage::update_thread)
                    .delete(routes::chat_manage::delete_thread)
            },
        ),
        r("/threads/{id}/skills", &["PUT"], Session, || {
            put(routes::chat_skills::set_thread_skills)
        }),
        // 回答への評価（👍 / 👎・#751）。
        r("/threads/{id}/feedback", &["GET"], Session, || {
            get(routes::chat_feedback::get_thread_feedback)
        }),
        r(
            "/threads/{id}/messages/{message_id}/feedback",
            &["PUT", "DELETE"],
            Session,
            || {
                put(routes::chat_feedback::set_message_feedback)
                    .delete(routes::chat_feedback::clear_message_feedback)
            },
        ),
        // 👎「見つからなかった」の期待した文書と取りこぼしの診断。
        r(
            "/threads/{id}/messages/{message_id}/feedback/expected",
            &["POST"],
            Session,
            || post(routes::chat_feedback_expected::diagnose_expected_docs),
        ),
        // 同じ文脈で生成をやり直す（本人の会話だけ・#52 の 3/3）。
        r(
            "/threads/{id}/messages/{message_id}/regenerate-with-context",
            &["POST"],
            Session,
            || post(routes::chat_regenerate::regenerate_with_context),
        ),
        // 回答の Web 画像の代理取得（出所に現れた URL だけ・#1044）。
        r(
            "/threads/{id}/messages/{message_id}/image",
            &["GET"],
            Session,
            || get(routes::chat_images::get_answer_image),
        ),
        // 会話の分岐（表示する枝の切り替え・新しいチャットに分岐・#1166）。
        r("/threads/{id}/branch", &["PUT"], Session, || {
            put(routes::chat_branches::select_branch)
        }),
        r("/threads/{id}/fork", &["POST"], Session, || {
            post(routes::chat_branches::fork_thread)
        }),
        r("/threads/{id}/messages", &["GET", "POST"], Session, || {
            get(routes::chat::get_messages).post(routes::chat::post_message)
        }),
        // SSE ストリーム（replay-then-subscribe）。長時間開くためタイムアウト無しの専用ポリシ。
        r("/threads/{id}/stream", &["GET"], SessionStreaming, || {
            get(routes::chat::stream_thread)
        }),
        r(
            "/threads/{id}/runs/{run_id}/cancel",
            &["POST"],
            Session,
            || post(routes::chat::cancel_run),
        ),
        r(
            "/threads/{id}/runs/{run_id}/approvals",
            &["POST"],
            Session,
            || post(routes::chat_approval::submit_approval),
        ),
        // 自律 run の承認 3 モード（承認必須/オート/全自動・実行中トグル可・#350）。
        r(
            "/threads/{id}/autonomous-mode",
            &["GET", "PUT"],
            Session,
            || {
                get(routes::chat_autonomous::get_autonomous_mode)
                    .put(routes::chat_autonomous::set_autonomous_mode)
            },
        ),
        // 会話の手動の圧縮（要約の生成を待つので長めのポリシ）。
        r(
            "/threads/{id}/compact",
            &["POST"],
            SessionLongRunning,
            || post(routes::chat_compact::compact_thread),
        ),
        r(
            "/threads/{id}/shares",
            &["POST", "DELETE", "GET"],
            Session,
            || {
                post(routes::chat_sharing::share_thread)
                    .delete(routes::chat_sharing::unshare_thread)
                    .get(routes::chat_sharing::list_thread_shares)
            },
        ),
        // --- SessionLongRunning（300s。finalize は staging のサーバ側ハッシュ＋コピーが
        //     大容量で 30s を超え、バイトはオブジェクトストアにあるのに file が作れない事故を防ぐ） ---
        r("/files", &["POST"], SessionLongRunning, || {
            post(routes::files::begin_upload)
        }),
        r(
            "/files/{id}",
            &["GET", "PATCH", "DELETE"],
            SessionLongRunning,
            || {
                get(routes::files::get_file)
                    .patch(routes::files::update_file)
                    .delete(routes::files::delete_file)
            },
        ),
        r(
            "/files/{upload_id}/finalize",
            &["POST"],
            SessionLongRunning,
            || post(routes::files::finalize_upload),
        ),
        r(
            "/files/{id}/download-url",
            &["GET"],
            SessionLongRunning,
            || get(routes::files::download_url),
        ),
        r("/files/{id}/restore", &["POST"], SessionLongRunning, || {
            post(routes::files::restore_file)
        }),
        // ゴミ箱の完全削除（GAP-108b）。大きなフォルダは行・本体・タプルの片付けに数秒以上かかる。
        r("/trash/empty", &["POST"], SessionLongRunning, || {
            post(routes::folders::empty_trash)
        }),
        r("/trash/{id}", &["DELETE"], SessionLongRunning, || {
            delete(routes::folders::purge_trash_item)
        }),
        r("/files/{id}/versions", &["GET"], SessionLongRunning, || {
            get(routes::file_versions::list_versions)
        }),
        r(
            "/files/{id}/versions/{version}/download-url",
            &["GET"],
            SessionLongRunning,
            || get(routes::file_versions::version_download_url),
        ),
        r(
            "/files/{id}/versions/{version}/blocks",
            &["GET"],
            SessionLongRunning,
            || get(routes::doc_blocks::list_blocks),
        ),
        r(
            "/files/{id}/versions/{version}/chunks",
            &["GET"],
            SessionLongRunning,
            || get(routes::doc_chunks::list_chunks),
        ),
        r(
            "/files/{id}/versions/{version}/restore",
            &["POST"],
            SessionLongRunning,
            || post(routes::file_versions::restore_version),
        ),
        r(
            "/files/{id}/versions/{version}/revert",
            &["POST"],
            SessionLongRunning,
            || post(routes::file_versions::revert_edit),
        ),
        r(
            "/files/{id}/versions/{version}/adopt",
            &["POST"],
            SessionLongRunning,
            || post(routes::file_versions::adopt_version),
        ),
        // --- Provisioner（admin プレーン・SAAS.2。削除は Keycloak/FGA/オブジェクト走査で 300s） ---
        r("/admin/tenants", &["POST"], Provisioner, || {
            post(routes::admin::create_tenant)
        }),
        r(
            "/admin/tenants/{tenant_id}",
            &["DELETE"],
            Provisioner,
            || delete(routes::admin::delete_tenant),
        ),
        // org 管理者キャップ: 全自動（bypass）承認モードの許可/禁止（#350）。
        r(
            "/admin/tenants/{tenant_id}/autonomous-policy",
            &["PUT"],
            Provisioner,
            || put(routes::admin::set_tenant_autonomous_policy),
        ),
        // ワークフロー実行履歴の保持期間（日次 GC の起算・#448）。
        r(
            "/admin/tenants/{tenant_id}/workflow-retention",
            &["PUT"],
            Provisioner,
            || put(routes::admin::set_tenant_workflow_retention),
        ),
        // 監査ログの保持期間（日次で期限を過ぎた行を消す・#831）。
        r(
            "/admin/tenants/{tenant_id}/audit-retention",
            &["PUT"],
            Provisioner,
            || put(routes::admin::set_tenant_audit_retention),
        ),
        // ゴミ箱の保持期間（既定は無効・日数を過ぎたものを自動で完全に削除する・GAP-108c・D-202）。
        r(
            "/admin/tenants/{tenant_id}/trash-retention",
            &["PUT"],
            Provisioner,
            || put(routes::admin::set_tenant_trash_retention),
        ),
    ];
    table.extend(routes::collab::collab_route_decls());
    table.extend(routes::map::map_route_decls());
    table.extend(routes::documents::documents_route_decls());
    table.extend(routes::tabular::tabular_route_decls());
    table.extend(routes::file_text::file_text_route_decls());
    table.extend(routes::search_ingest::search_ingest_route_decls());
    table.extend(routes::data::data_route_decls());
    table.extend(routes::data_views::data_view_route_decls());
    table.extend(routes::data_indexes::data_index_route_decls());
    table.extend(routes::data_imports::data_import_route_decls());
    table.extend(routes::data_fsm::data_fsm_route_decls());
    table.extend(routes::approvals::approval_route_decls());
    table.extend(routes::app_platform::app_platform_route_decls());
    table.extend(routes::app_install::app_install_route_decls());
    table.extend(routes::app_install::trusted_key_route_decls());
    table.extend(routes::store::store_route_decls());
    table.extend(routes::store_org_templates::org_template_route_decls());
    table.extend(routes::office::office_route_decls());
    table.extend(routes::llm_models::llm_model_route_decls());
    table.extend(routes::bug_reports::route_decls());
    table.extend(routes::messaging::route_decls());
    table.extend(routes::messaging_messages::route_decls());
    table.extend(routes::messaging_agent::route_decls());
    table.extend(routes::messaging_admin::route_decls());
    table.extend(routes::chat_help_cases::route_decls());
    table.extend(routes::org_admin_bug_reports::route_decls());
    table.extend(routes::org_admin_directory::route_decls());
    table.extend(routes::org_admin_ai::org_admin_ai_route_decls());
    table.extend(routes::org_admin_data::org_admin_data_route_decls());
    table.extend(routes::org_admin_webhook::org_admin_webhook_route_decls());
    table.extend(routes::org_admin_insights::org_admin_insights_route_decls());
    table.extend(routes::org_audit::org_audit_route_decls());
    table
}

async fn openapi_handler() -> impl IntoResponse {
    (
        [(header::CONTENT_TYPE, "application/json")],
        openapi::openapi_json(),
    )
}

#[cfg(test)]
#[path = "server_tests.rs"]
mod tests;
