//! shiki-server エントリポイント。設定 → 計装 → 依存配線 → axum 起動。

use std::{sync::Arc, time::Duration};

use anyhow::Context;
use api::{
    config::AppConfig, middleware::JwksCache, server::build_router, session::RedisSessionStore,
    state::AppState, telemetry,
};
use authz::{
    client::{OpenFgaClient, OpenFgaConfig},
    model, AuthzClient,
};
use sqlx::postgres::PgPoolOptions;
use storage::{DirectoryStore, TenantStore};

mod dev_seed;
mod gateway_ai;
mod gateway_functions;
mod miniapp_triggers;
mod shutdown;
mod wiring;
mod wiring_egress;
mod wiring_gateway;
mod wiring_gui;
mod wiring_hooks;
mod wiring_office;
mod wiring_websearch;
/// ランタイムを組んで `run` を走らせ、停止は有限時間で打ち切る（shutdown.rs・B-OPS-1）。
///
/// 最初に、shiki script のコンパイルを子プロセスへ移す（子は同じ実行ファイルで、ここで処理して終わる。設定を読む前・
/// スレッドを作る前に呼ぶ）。
fn main() -> anyhow::Result<()> {
    script_runtime::isolate_compiles();
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .context("tokio ランタイムの構築に失敗")?;
    let r = rt.block_on(run());
    // 常駐ワーカー・猶予を過ぎて残った接続のタスクを待ち続けない（プロセスを有限時間で終える・
    // shutdown.rs）。
    rt.shutdown_timeout(shutdown::RUNTIME_SHUTDOWN_TIMEOUT);
    r
}

// main はアプリ全体（ストレージ/RAG/チャット/ワークフロー/data/ゲートウェイ等）の配線点で
// あり、各フェーズの依存を順に組み上げる性質上どうしても長くなる（各配線は wire_* ヘルパへ
// 分離済み）。分割で可読性を落とすより配線列挙として素直に保つ。
// 配線の列挙なので分岐の数（cognitive complexity）も行数と同じ理由で許す（`#[tokio::main]` の展開の
// 内側にあった間は検査に掛からなかった）。
#[allow(clippy::too_many_lines, clippy::cognitive_complexity)]
async fn run() -> anyhow::Result<()> {
    let config = AppConfig::load().context("設定のロードに失敗")?;
    let _telemetry = telemetry::init(&config.telemetry).context("計装の初期化に失敗")?;

    tracing::info!(service = %config.telemetry.service_name, "shiki-server 起動中");
    // 外への送信の中継（ワークフローの外部への送信・web.fetch・回答の画像の取得・ミニアプリの関数が共有する・GAP-72）。
    let egress_proxy = wiring_egress::wire_egress_proxy(&config)?;
    // script エンジン（ゲストの wasm のコンパイル・数秒〜十数秒）を先に別スレッドで始め、マイグレーション・
    // 配線と重ねる（ワークフローの実行とミニアプリの関数が共有する・起動の無音区間の短縮）。
    if config.workflow.enabled || config.gateway.enabled {
        std::thread::spawn(|| {
            let _ = script_runtime::ScriptEngine::shared();
        });
    }

    // Postgres は lazy 接続（compose の起動順に耐性を持たせ、/readyz で疎通を表現）。
    //
    // application_name を必ず載せる。これが無いと `pg_stat_activity` の接続が全て空欄で並び、
    // 「今 DB を詰まらせているのは誰か」を障害時に切り分けられない（shiki-admin の retenant や
    // ingestion 系と区別が付かない）。**`application_name` は `shiki-server` に固定**する
    // （sqlx の setter は URL 側の指定を上書きする）。それ以外の接続 URL のオプションは維持される。
    let db_options: sqlx::postgres::PgConnectOptions = config
        .database
        .url
        .parse()
        .context("DATABASE_URL の解析に失敗")?;
    let db = PgPoolOptions::new()
        .max_connections(config.database.max_connections)
        .connect_lazy_with(db_options.application_name("shiki-server"));

    // スキーマ・マイグレーションを適用（起動時 fail-fast）。
    // ここで初めて実接続が張られる。compose は depends_on で postgres healthy を待つ。
    run_migrations(&config.database, &db).await?;
    tracing::info!("DB マイグレーション適用完了");

    // 汎用 HTTP クライアント（LLM gateway・Office editor・その他 AppState 経由の外部呼び出し）。
    // **timeout を付けない**: LLM のストリーミングや Office の編集は正常系で数十秒〜かかるため、
    // 短い上限を被せると正当な処理を殺す（各利用側が用途に応じた上限を持つ・Codex P1）。
    let http = reqwest::Client::new();

    // OpenFGA / JWKS 専用クライアント（**timeout 必須**・#376）。
    //
    // 共有リンクの reconcile / redeem は `pg_advisory_xact_lock` 保持下で OpenFGA を叩くが、
    // advisory lock にはタイムアウトが無い。FGA が hang するとノードロックと PG コネクションが
    // 張り付き、そのノードの共有操作すべてが止まる。上限を明示して fail-fast させる
    // （HTTP ハンドラのタイムアウトに救われるのは偶然の性質であって設計された保証ではない）。
    // authz/JWKS は「短時間で答えるべき問い合わせ」なので、汎用クライアントとは分ける。
    let authz_http = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .build()
        .context("authz/JWKS 用 HTTP クライアントの初期化に失敗")?;

    // Keycloak admin（同意インストール時の client 登録）専用クライアント（CodeRabbit）。
    // 汎用 `http` を渡すと Keycloak の hang でインストール要求が永久に返らない。authz より緩い
    // 上限にするのは、稀に走る provisioning の書き込み（token 取得＋client 登録）であって
    // ホットパスの認可問い合わせではないため。
    let keycloak_http = reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        .build()
        .context("Keycloak admin 用 HTTP クライアントの初期化に失敗")?;

    // OpenFGA（store/model を冪等にロード）。
    let fga_config = OpenFgaConfig {
        base_url: config.authz.base_url.clone(),
        store_name: config.authz.store_name.clone(),
    };
    // OpenFGA 向けは traceparent を付けるため、リダイレクトを追わない内部用クライアントに分ける
    // （JWKS は外部 IdP を指しうるので authz_http のまま）。
    let fga_http = shiki_http_trace::internal_client_builder()
        .timeout(Duration::from_secs(10))
        .build()
        .context("OpenFGA 用 HTTP クライアントの初期化に失敗")?;
    let fga = OpenFgaClient::connect(fga_http, &fga_config, &model::default_model())
        .await
        .context("OpenFGA への接続に失敗")?;
    // ユーザーディレクトリ（共有相手検索。storage と同じ db プールを共有）。dev_seed で使う。
    let directory = Arc::new(DirectoryStore::new(db.clone()));
    // テナントレジストリ（プロビジョニング/削除・SAAS.2）。
    let tenants = Arc::new(TenantStore::new(db.clone()));
    dev_seed::dev_seed(&fga, &directory, &config.auth).await?;
    // authz は AppState と StorageService で同一インスタンスを共有する（単一チョークポイント）。
    let authz: Arc<dyn AuthzClient> = Arc::new(fga);

    // ストレージ: backend に応じて ObjectStore を選び StorageService を構築する（wiring）。
    let (object_store, storage) = wiring::wire_storage(&config, &db, &authz).await?;
    // 写しの表（0181）より前からある直接の共有を 1 回だけ埋め戻す（済んでいれば何もしない・全レプリカで 1 本）。
    storage::spawn_direct_share_backfill(db.clone(), authz.clone());

    let jwks = Arc::new(JwksCache::new(
        authz_http,
        config.auth.effective_jwks_uri(),
        Duration::from_secs(config.auth.jwks_ttl_secs),
    ));

    // BFF セッションストア（Redis）。compose では depends_on で redis healthy を待つ。
    let sessions = Arc::new(
        RedisSessionStore::connect(&config.session.redis_url)
            .await
            .context("Redis セッションストアへの接続に失敗")?,
    );

    // RAG（Phase 2）: enabled のときのみインジェスト・パイプラインと検索を配線する。
    // parser は web_fetch の PDF/Office 経路にも渡す（同一インスタンス共有・#405）。
    let (search, rag_admin, doc_parser) =
        wiring::wire_rag(&config, &http, &db, &object_store, &authz)?;

    // アーティファクト共通枠（Task 6.1）: authz と同一インスタンスを共有（単一チョークポイント）。
    let artifacts = Arc::new(artifact::ArtifactStore::new(db.clone(), authz.clone()));
    // 構造化データサービス（Task 9.2〜9.10）: data ストア＋保存ビュー＋FSM を束ねて配線する。
    let (data_store, data_views, fsms) =
        wire_data(&config, &db, &authz, &directory, &storage, &artifacts)?;
    // ミニアプリ基盤（Task 9.1/9.13a）: マニフェスト store ＋汎用レジストリ。
    let mini_app_code = Arc::new(app_platform::MiniAppCodeStore::new(
        Arc::clone(&artifacts),
        app_platform::Registry::new(db.clone()),
    ));
    // B1 フロントバンドル保管（Task 9.11・content-addressed・owner のみ put）。
    let bundles = Arc::new(app_platform::BundleStore::new(
        Arc::clone(&object_store),
        authz.clone(),
        storage::audit::AuditRecorder::new(db.clone()),
    ));
    // アプリ利用量集計（Task 9.15・capability＋llm）。
    let app_usage = Arc::new(app_platform::AppUsageStore::new(db.clone(), authz.clone()));
    // generative UI / skill / ミニアプリ（Phase 6）: 検証は全経路が同一実装を共有する信頼境界。
    let gui_stores = wiring_gui::wire_gui(&db, &artifacts);

    // ワークフロー IR ストア（Task 10.1a）: artifact の上に保存時検証を載せる。
    // chat（emit_workflow・Task 10.13）が使うため wire_chat より先に組む。
    let workflows = Arc::new(workflow_engine::WorkflowStore::new(Arc::clone(&artifacts)));

    // シークレット管理（Task 10.9）: マスターキーファイルが設定されていれば配線する。
    // 鍵の提供者は Webhook の受け口（URL と署名の鍵の封）とも分け合う（engine.md §5.7.2）。
    let key_provider: Option<Arc<dyn secrets::KeyProvider>> = match &config.secrets.master_key_file
    {
        Some(path) => {
            let provider = secrets::LocalKeyFileProvider::from_file(std::path::Path::new(path))
                .context("secrets マスターキーの読み込みに失敗")?;
            Some(Arc::new(provider))
        }
        None => None,
    };
    let secrets = key_provider.as_ref().map(|provider| {
        tracing::info!("シークレット管理を配線しました（local-key-file）");
        Arc::new(secrets::SecretStore::new(
            db.clone(),
            authz.clone(),
            Arc::clone(provider),
        ))
    });

    // 同意インストール（Task 9.13b）: Keycloak admin（provisioner）があれば client 登録も行う。
    let installs = Arc::new(wiring_gateway::wire_installs(
        &config,
        &keycloak_http,
        &db,
        &authz,
        &mini_app_code,
        &data_store,
        secrets.as_ref(),
    ));
    // 前の版で登録したアプリのクライアントを今の登録の形に揃える（裏で動かす・BUG-172）。
    api::miniapp_install::spawn_client_repair(Arc::clone(&installs));

    // チャット（Phase 3）: enabled のとき llm-gateway＋生成ワーカーを配線し、API 用ストアを返す。
    // ノート共同編集ハブ（Task 11P.1）: authz ゲート＋update log/snapshot 永続化。
    // wire_chat（document.edit・Task 11P.4）より先に組む。
    let collab = Arc::new(collab::CollabHub::new(
        db.clone(),
        authz.clone(),
        storage.clone(),
    ));
    // CSV クエリ/パッチサービス（Task 11P.7）: 隔離 DuckDB ランナーへ委譲するチョークポイント。
    let tabular = Arc::new(tabular::TabularService::new(
        storage.clone(),
        tabular::RunnerConfig::new(
            config.tabular.runner_path.clone(),
            std::time::Duration::from_secs(config.tabular.timeout_secs),
        ),
        tabular::Quotas {
            memory_limit_mb: config.tabular.memory_limit_mb,
            max_rows: config.tabular.max_rows,
            page_size: config.tabular.page_size,
            // 結果の大きさの上限は設定に出さない（ワークフローの結果の大きさを決める・GAP-92）。
            ..tabular::Quotas::default()
        },
    ));

    // storage はツール成果物（code_interpreter）の保存先として渡す（Task 4.11）。
    // workflows/secrets は AI ワークフロー編集（emit_workflow・Task 10.13）のカタログ源。
    // collab は AI ノート共同編集（document.edit・Task 11P.4）。
    // Office 統合（Task 11.5/11.6）: enabled のときのみ Collabora suite ＋ WOPI を配線する。
    // office.live_edit（issue #352）がトークン鍵を共有するため wire_chat より先に組む。
    let office = wiring_office::wire_office(&config, &http, &db, &authz, &storage)?;
    // ブラウザ ↔ Collabora の中継（PIT-68）。ブラウザはここを通してだけ Collabora に触れる。
    // 停止の合図は最初のリスナを開く直前から受け付ける（それより前の SIGTERM は既定どおり即時に終わる・
    // 起動の途中で止まった依存先を待ち続けない）。以降は全リスナが同じ合図で受付を止める。
    let shutdown = shutdown::Shutdown::on_signal();
    wiring_office::spawn_office_relay(&config, &shutdown).await?;
    // skill の publish / 同意インストール（Phase 9 レジストリ流用・ユーザー単位・#344）。
    // chat の skill カタログ（インストール済み ∪ 本人）と V4 skill 照合の材料になる。
    let skill_installs = Arc::new(app_platform::SkillInstallService::new(
        db.clone(),
        app_platform::Registry::new(db.clone()),
        app_platform::TrustedKeyStore::new(db.clone()),
        Arc::clone(&artifacts),
        authz.clone(),
    ));

    let bug_report = wiring::wire_bug_report(&config.bug_report, &db, &authz)?;
    // ワークフロー実行時（Stage A W3）: enabled のとき launcher/runs を組み、worker/scheduler/relay を spawn。
    // 会話の試運転（try_workflow・T04）が同じ launcher/runs を使うので、wire_chat より先に組む。
    // 履歴 GC ワーカーは enabled に依らず起動する（保持は新規実行の可否と独立・#448）。
    let (workflow_launcher, workflow_runs) = wiring::wire_workflow(
        &config,
        &http,
        &db,
        &authz,
        &workflows,
        &storage,
        search.as_ref(),
        secrets.as_ref(),
        &tabular,
        &artifacts,
        (&data_store, &fsms),
        egress_proxy.as_ref(),
    )
    .await?;

    let chat = wiring::wire_chat(
        &config,
        &http,
        &db,
        &authz,
        search.as_ref(),
        doc_parser.as_ref(),
        &storage,
        &gui_stores.workflow_resolver,
        &artifacts,
        &workflows,
        secrets.as_ref(),
        &collab,
        &tabular,
        office.as_ref(),
        &skill_installs,
        (&data_store, &fsms),
        egress_proxy.as_ref(),
        // 会話の AI の試運転（try_workflow・T04）。ワークフローの実行時が無効なら提示しない。
        (workflow_launcher.as_ref(), workflow_runs.as_ref()),
        bug_report.clone(),
    )
    .await?;

    // ワークフロー有効化・同意・トリガ実体化（Task 10.4a）。runtime 無効でも enable/disable は
    // 受け付ける（トリガは runtime 有効時に発火）。
    let workflow_registration = Arc::new(workflow_engine::RegistrationService::new(
        db.clone(),
        // 棚卸しで data_table の委譲タプルを撤去したら data へ知らせる（Task 15.7）。
        workflow_engine::DelegationStore::new(db.clone(), authz.clone())
            .with_data((*data_store).clone()),
    ));
    let audit = Arc::new(storage::audit::AuditRecorder::new(db.clone()));
    let workflow_summaries = Arc::new(workflow_engine::WorkflowSummaryStore::new(db.clone()));
    let workflow_layout = Arc::new(workflow_engine::EditorLayoutStore::new(db.clone()));
    let workflow_approvals = Arc::new(workflow_engine::ApprovalStore::new(db.clone()));

    // 宣言的 UI アクションの実行系（Task 6.5）: chat.submit・安全ツール・workflow 起動を束ねる。
    let ui_actions = wiring_gui::wire_ui_actions(
        &db,
        chat.as_ref(),
        workflow_launcher.as_ref(),
        Some(&data_views),
    );

    // md→docx 合成（POST /documents・#332）: worker のみ必要なので office フラグに載せず常時配線。
    // 共有クライアントは無期限のため、worker 遅延がハンドラを永久ブロックしないよう専用に切る。
    let compose_http = shiki_http_trace::internal_client_builder()
        .timeout(Duration::from_mins(1))
        .default_headers(wiring::worker_headers(&config)?)
        .build()
        .context("docx compose 用 HTTP クライアントの構築に失敗")?;
    let docx_composer = Arc::new(office::DocxComposer::new(
        compose_http,
        &config.rag.worker_base_url,
    ));

    // pptx 取り込み（POST /slides/import・#2038）: docx 合成と同じく worker のみ必要。
    // 画像の多いデッキは変換に時間がかかるので、合成より長めに切る。
    let import_http = shiki_http_trace::internal_client_builder()
        .timeout(Duration::from_mins(3))
        .default_headers(wiring::worker_headers(&config)?)
        .build()
        .context("pptx 取り込み用 HTTP クライアントの構築に失敗")?;
    let pptx_importer = Arc::new(office::PptxImporter::new(
        import_http,
        &config.rag.worker_base_url,
    ));

    let bind = format!("{}:{}", config.server.host, config.server.port);
    // ミニアプリの第2/第3リスナ（ゲートウェイ・B1 配信）と B2 トリガ（event/cron）を
    // 一括で組んで spawn する（Task 9.6/9.8/9.9/9.11/9.12・enabled 時のみ）。
    wiring_gateway::spawn_miniapp_listeners(wiring_gateway::MiniappListenerDeps {
        config: &config,
        http: &http,
        db: &db,
        jwks: &jwks,
        authz: &authz,
        storage: &storage,
        data: &data_store,
        fsms: &fsms,
        search: search.as_ref(),
        object_store: &object_store,
        secrets: secrets.as_ref(),
        shutdown: &shutdown,
        egress_proxy: egress_proxy.as_ref(),
    })
    .await?;
    // Webhook の受け口（hooks リスナ・`gateway.hooks_port` のときだけ・engine.md §5.7.1）。
    let hooks_listener = wiring_hooks::spawn_hooks_listener(wiring_hooks::HooksDeps {
        config: &config,
        db: &db,
        keys: key_provider.as_ref(),
        launcher: workflow_launcher.as_ref(),
        shutdown: &shutdown,
    })
    .await?;
    // 管理コンソール・モデル一覧・チャットのモデル解決が使うゲートウェイ（同一設定から構築）。
    // 未実装 backend 等で組めない構成でも、AI 以外の API は動かす（該当 API だけ 503）。
    let llm = match wiring::build_gateway(&config, &http, &db) {
        Ok(gw) => Some(Arc::new(gw)),
        Err(e) => {
            tracing::warn!(error = %e, "llm-gateway を構築できません（/llm/models・/org-admin/ai は 503）");
            None
        }
    };
    // AI 活用分析（#751）: 利用者×日のロールアップと用途分類を定期実行する。
    api::insights::timer::spawn(db.clone(), llm.clone(), config.insights.clone());
    // 組織の member と部署を Keycloak の所属グループと定期に照合して外す（D-136・provisioner があるときだけ）。
    api::membership_reconcile::spawn(
        api::membership_reconcile::ReconcileDeps {
            db: db.clone(),
            authz: authz.clone(),
            directory: Arc::clone(&directory),
            data: Arc::clone(&data_store),
            http: keycloak_http.clone(),
            auth: config.auth.clone(),
            batch_size: config.membership_reconcile.batch_size,
            interval: std::time::Duration::from_secs(config.membership_reconcile.interval_secs),
        },
        &config.membership_reconcile,
    );
    // Webhook の受け口の行（発行・作り直し・保存と有効化の確かめ・engine.md §5.7.2）。鍵の提供者があるときだけ。
    let webhooks = key_provider.as_ref().map(|keys| {
        Arc::new(workflow_engine::webhook::WebhookStore::new(
            db.clone(),
            Arc::clone(keys),
        ))
    });
    let state = AppState {
        bug_report,
        insights: Arc::new(api::insights::InsightsService::new(db.clone())),
        config: Arc::new(config),
        // 生 PgPool は StorageService 等のチョークポイントにのみ渡し、AppState には
        // readiness 専用の newtype で載せる（#91 M-2・ハンドラの生 SQL を型で防ぐ）。
        db: api::state::ReadinessProbe::new(db),
        authz,
        jwks,
        sessions,
        http,
        storage,
        collab,
        tabular,
        artifacts,
        data: data_store,
        data_views,
        fsms,
        mini_app_code,
        installs,
        skill_installs,
        bundles,
        app_usage,
        ui_actions,
        skills: gui_stores.skills,
        mini_apps: gui_stores.mini_apps,
        secrets,
        workflows,
        workflow_launcher,
        workflow_runs,
        workflow_registration,
        workflow_summaries,
        workflow_layout,
        workflow_approvals,
        webhooks,
        audit,
        directory,
        tenants,
        search,
        chat,
        llm,
        rag_admin,
        office,
        docx_composer,
        pptx_importer,
        egress_proxy,
    };

    let listener = tokio::net::TcpListener::bind(&bind)
        .await
        .context("bind に失敗")?;
    tracing::info!(%bind, "listening");
    let mut directory_worker = tokio::spawn(api::directory_admin::run(
        state.clone(),
        shutdown.clone().wait(),
        shutdown::SHUTDOWN_GRACE,
    ));
    // 合図で全リスナが同時に受付を止め、処理中の要求は猶予まで待つ（SSE が残っても戻る・B-OPS-1）。
    // SSE は合図で本文を終える（猶予を待たない・クライアントは Last-Event-ID から再接続する）。
    let router = shutdown::end_streams_on_shutdown(build_router(state), &shutdown);
    let server = axum::serve(listener, router).with_graceful_shutdown(shutdown.clone().wait());
    let http_outcome = shutdown::serve_until_shutdown(
        std::future::IntoFuture::into_future(server),
        shutdown,
        shutdown::SHUTDOWN_GRACE,
    )
    .await;
    if http_outcome.is_err() {
        directory_worker.abort();
    }
    if tokio::time::timeout(shutdown::SHUTDOWN_GRACE, &mut directory_worker)
        .await
        .is_err()
    {
        directory_worker.abort();
    }
    http_outcome.context("サーバ実行中のエラー")?;
    // hooks リスナの最後の監査まで待つ。
    wiring_hooks::wait_hooks_listener(hooks_listener).await;
    tracing::info!("shiki-server を停止しました");
    Ok(())
}

/// data ストア・保存ビュー・FSM の組。
type DataStores = (
    std::sync::Arc<data::DataStore>,
    std::sync::Arc<data::DataViewStore>,
    std::sync::Arc<data::FsmStore>,
);

/// migration を流す。`database.migrate_url` があれば所有者の接続（短命・1 本）で、無ければ実行時の
/// 接続で流す（#1030）。実行時ロールは DDL の権限を持たないので、分けた構成で `url` に流すと落ちる。
async fn run_migrations(
    database: &api::config::DatabaseConfig,
    runtime: &sqlx::PgPool,
) -> anyhow::Result<()> {
    let Some(url) = database
        .migrate_url
        .as_deref()
        .filter(|u| !u.trim().is_empty())
    else {
        return sqlx::migrate!("../../migrations")
            .run(runtime)
            .await
            .context("DB マイグレーションの適用に失敗");
    };
    let options: sqlx::postgres::PgConnectOptions =
        url.parse().context("database.migrate_url の解析に失敗")?;
    let owner = PgPoolOptions::new()
        .max_connections(1)
        .connect_with(options.application_name("shiki-server-migrate"))
        .await
        .context("migration 用の DB 接続に失敗")?;
    let result = sqlx::migrate!("../../migrations")
        .run(&owner)
        .await
        .context("DB マイグレーションの適用に失敗");
    owner.close().await;
    result
}

/// keyset カーソルの鍵を決める（設定ファイル → マスターキーからの導出 → 開発用の乱数 → 起動エラー）。
fn cursor_key(config: &AppConfig) -> anyhow::Result<data::CursorKey> {
    let read = |path: &str, what: &str| -> anyhow::Result<[u8; 32]> {
        let raw = std::fs::read(path).with_context(|| format!("{what}を読めません: {path}"))?;
        secrets::decode_key_material(&raw)
            .map_err(|e| anyhow::anyhow!("{what}の形式が不正です: {e}"))
    };
    if let Some(path) = &config.data.cursor_key_file {
        tracing::info!("data カーソル鍵を設定ファイルから読み込みました");
        return Ok(data::CursorKey::from_bytes(read(
            path,
            "data カーソル鍵ファイル",
        )?));
    }
    if let Some(path) = &config.secrets.master_key_file {
        tracing::info!("data カーソル鍵をマスターキーから導出しました");
        return Ok(data::CursorKey::derive_from_master(&read(
            path,
            "secrets マスターキーファイル",
        )?));
    }
    if config.data.ephemeral_cursor_key {
        tracing::warn!(
            "data.ephemeral_cursor_key=true: カーソル鍵は起動時乱数（開発専用・再起動・レプリカ間でカーソルは無効）"
        );
        return Ok(data::CursorKey::ephemeral());
    }
    anyhow::bail!(
        "data のカーソル鍵が未設定です。data.cursor_key_file か secrets.master_key_file を設定してください\
         （開発環境だけは data.ephemeral_cursor_key=true で起動時乱数を許可できます）"
    )
}

/// 構造化データ（Task 9.2〜9.10）の 3 ストアを配線する。
///
/// data ストア（テーブル/レコード/行述語）・保存ビュー（9.4）・FSM 宣言的ガード（9.10）は
/// いずれも同じ data チョークポイントと artifact 共通枠の上に載る。
fn wire_data(
    config: &AppConfig,
    db: &sqlx::PgPool,
    authz: &std::sync::Arc<dyn AuthzClient>,
    directory: &std::sync::Arc<DirectoryStore>,
    storage: &std::sync::Arc<storage::StorageService>,
    artifacts: &std::sync::Arc<artifact::ArtifactStore>,
) -> anyhow::Result<DataStores> {
    // 参照整合（user/role/file）は directory / StorageService のチョークポイントへ委譲する。
    // 接続プールは PoolRouter 経由（tenant → pool の継ぎ目・Task 15.1。現状は単一プール）。
    let mut store = data::DataStore::new(
        storage::PoolRouter::single(db.clone()),
        authz.clone(),
        Arc::new(api::data_refs::ApiRefResolver {
            directory: Arc::clone(directory),
            storage: Arc::clone(storage),
        }),
    );
    // keyset カーソルの鍵（全レプリカで同じ鍵・Task 15.3）。決め方は DataConfig::cursor_key_file の doc。
    store = store.with_cursor_key(&cursor_key(config)?);
    // SSE 差分配信の認可材料の TTL・保持期間（`data.stream.*`・範囲は validate で検査済み）。
    store = store.with_stream_config(config.data.stream.to_stream_config()?);
    let data_store = Arc::new(store);
    // v1 形式テーブルのフィールド識別子移行（jobq・テーブル単位・冪等・完了で停止）。
    data::FieldKeyMigrationWorker::new((*data_store).clone()).spawn();
    // pivot 索引の台帳初期化＋オンラインバックフィル＋parity 検証（jobq・チャンク・冪等・常駐）。
    data::IndexBackfillWorker::new((*data_store).clone()).spawn();
    // 一括取込（ステージング → 検証 → チャンク適用 → 索引の仕上げ・jobq・冪等・中断再開）。
    data::BulkImportWorker::new((*data_store).clone()).spawn();
    // レコード変更の outbox → テーブルのストリームへの採番（SSE 差分配信・スナップショット読取の
    // 基準位置・Task 15.6）。購読が無くても回し、outbox の GC を止めない。
    data::RecordStreamRelayWorker::new((*data_store).clone()).spawn();
    // 自前オプティマイザの統計（outbox 消費側の行数・値頻度表＋統計収集ジョブ・Task 15.12）。
    data::StatsWorker::new((*data_store).clone()).spawn();
    // 消したテーブルの OpenFGA のタプルの掃除（削除の後の撤去に失敗したもの・撤去を始める前に消したもの・BUG-149）。
    data::DeletedTableTupleSweeper::new((*data_store).clone()).spawn();
    // 起動時の較正ベンチ（較正用の固定表で単価を測り直す・顧客データに触れない・DDL を打たない）。
    // 失敗しても初期値で動く。
    {
        let store = (*data_store).clone();
        tokio::spawn(async move {
            match store.calibrate_costs().await {
                Ok(r) => {
                    // 較正の前後の単価と、検証用の操作で見た予測と実測の一致（相関・平均対数誤差）の前後を
                    // 記録に残す（管理 API `/org-admin/data/optimizer` でも引ける・query-optimizer §5.2）。
                    tracing::info!(
                        before = ?r.before,
                        after = ?r.after,
                        correlation_before = ?r.correlation_before,
                        correlation_after = ?r.correlation_after,
                        log_error_before = r.log_error_before,
                        log_error_after = r.log_error_after,
                        samples = r.validation_samples,
                        "data のコスト単価を較正"
                    );
                }
                Err(e) => {
                    tracing::warn!(error = %e, "data のコスト単価の較正に失敗（初期値のまま）");
                }
            }
        });
    }
    let data_views = Arc::new(data::DataViewStore::new(
        Arc::clone(artifacts),
        (*data_store).clone(),
    ));
    let fsms = Arc::new(data::FsmStore::new(
        Arc::clone(artifacts),
        (*data_store).clone(),
    ));
    Ok((data_store, data_views, fsms))
}
