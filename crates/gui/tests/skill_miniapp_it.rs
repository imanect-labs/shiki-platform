//! skill / ミニアプリの結合テスト（Task 6.7 / 6.10 受け入れ条件）。
//!
//! - 実 Postgres（`STORAGE_TEST_DATABASE_URL`）: 作成・新版追記・過去版不変・body 検証・
//!   kind 不一致拒否・ピン解決・画面のボタンの実行（値の検証・冪等キー・起動の記録・#604）。
//! - 実 OpenFGA（`OPENFGA_TEST_URL` 併設時のみ）: ロール共有 → **部品を個別共有せずに**
//!   共有相手がミニアプリを解決できる（バンドル権限）・部品への直接アクセスは依然 403・
//!   旧版ピンの再現性。

#![allow(
    clippy::pedantic,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::print_stderr
)]

mod common;

use std::sync::Arc;

use artifact::{ArtifactError, ArtifactKind, ArtifactRole, ArtifactStore, NewArtifact};
use async_trait::async_trait;
use authz::{
    AuthContext, AuthzClient, AuthzError, Consistency, FgaObject, ObjectType, Principal,
    ReadTupleKey, Relation, Subject,
};
use gui::{
    ActionDispatcher, ActionError, GuiError, MiniAppActionRequest, MiniAppRunStatus, MiniAppStore,
    SkillStore, WorkflowStarter,
};
use serde_json::json;
use sqlx::postgres::PgPoolOptions;
use sqlx::PgPool;
use uuid::Uuid;

/// 全許可モック（DB 面のテストで OpenFGA を不要にする）。
struct AllowAll;

#[async_trait]
impl AuthzClient for AllowAll {
    async fn check(
        &self,
        _s: &Subject,
        _r: Relation,
        _o: &FgaObject,
        _c: Consistency,
    ) -> Result<bool, AuthzError> {
        Ok(true)
    }
    async fn write_tuple(
        &self,
        _s: &Subject,
        _r: Relation,
        _o: &FgaObject,
    ) -> Result<bool, AuthzError> {
        Ok(true)
    }
    async fn delete_tuple(
        &self,
        _s: &Subject,
        _r: Relation,
        _o: &FgaObject,
    ) -> Result<bool, AuthzError> {
        Ok(true)
    }
    async fn read_tuples(
        &self,
        _o: &FgaObject,
        _r: Option<Relation>,
    ) -> Result<Vec<ReadTupleKey>, AuthzError> {
        Ok(vec![])
    }
    async fn list_objects(
        &self,
        _s: &Subject,
        _r: Relation,
        _t: ObjectType,
    ) -> Result<Vec<String>, AuthzError> {
        Ok(vec![])
    }
    async fn delete_object_tuples(&self, _o: &FgaObject) -> Result<u32, AuthzError> {
        Ok(0)
    }
    async fn read_subject_objects(
        &self,
        _s: &Subject,
        _t: ObjectType,
    ) -> Result<Vec<String>, AuthzError> {
        Ok(vec![])
    }
}

async fn setup() -> Option<PgPool> {
    let Ok(db_url) = shiki_testenv::var("STORAGE_TEST_DATABASE_URL") else {
        eprintln!("STORAGE_TEST_DATABASE_URL 未設定のためスキップ");
        return None;
    };
    let pool = PgPoolOptions::new()
        .max_connections(5)
        .connect(&db_url)
        .await
        .expect("Postgres へ接続できること");
    sqlx::migrate!("../../migrations")
        .run(&pool)
        .await
        .expect("マイグレーション適用");
    Some(pool)
}

fn ctx(tenant: &str, user: &str) -> AuthContext {
    AuthContext::new(
        Principal {
            kind: authz::PrincipalKind::User,
            id: user.into(),
            email: None,
            groups: vec![],
            roles: vec![],
            tenant_id: Some(tenant.into()),
        },
        "acme".into(),
        authz::TenantId::parse(tenant).unwrap(),
    )
}

fn unique_tenant() -> String {
    format!("t-{}", Uuid::new_v4())
}

struct Stores {
    artifacts: Arc<ArtifactStore>,
    skills: SkillStore,
    mini_apps: MiniAppStore,
}

fn stores(pool: PgPool, authz: Arc<dyn AuthzClient>) -> Stores {
    let artifacts = Arc::new(ArtifactStore::new(pool.clone(), authz));
    Stores {
        skills: SkillStore::new(Arc::clone(&artifacts)),
        mini_apps: MiniAppStore::new(Arc::clone(&artifacts), pool),
        artifacts,
    }
}

fn skill_body(label: &str) -> serde_json::Value {
    json!({
        "description": format!("経費精算のアシスタント（{label}）"),
        "instructions": "あなたは経費規程に詳しいアシスタントです。規程に基づいて回答してください。",
        "knowledge_scope": { "folders": [Uuid::new_v4()], "files": [] },
        "allowed_tools": ["doc_search", "web_search"],
        "model": { "model": "skill-model", "temperature": 0.2, "max_tokens": 1024 },
        "few_shot": [ { "user": "交通費は？", "assistant": "領収書が必要です。" } ],
        "scripts": [
            { "path": "scripts/summarize.shiki", "kind": "shiki", "source": "function main(){}" },
            { "path": "scripts/export.sh", "kind": "shell", "source": "#!/bin/sh\necho ok" }
        ],
        "references": []
    })
}

/// 経費の申請の画面（`expense` ワークフローを起動するボタン）。
fn expense_screen(title: &str) -> String {
    format!(
        "# {title}\n\n```ui\napp 経費の申請\n金額 = number 必須 円 as amount\n\
         区分 = choice 交通費 | 交際費 as category\nbutton 申請する -> workflow expense\n```\n"
    )
}

#[tokio::test]
async fn skill_create_update_and_immutable_versions() {
    let Some(pool) = setup().await else { return };
    let s = stores(pool.clone(), Arc::new(AllowAll));
    let tenant = unique_tenant();
    let c = ctx(&tenant, "alice");

    // 作成（version 1）→ 新版追記 → 過去版が不変で取得できる（6.7 受け入れ条件）。
    let (id, body) = s
        .skills
        .create(&c, "expense-skill", &skill_body("v1"), None)
        .await
        .expect("create");
    assert_eq!(body.few_shot.len(), 1);
    assert_eq!(
        body.scripts.len(),
        2,
        "shiki と shell の両 script を保持できる"
    );

    let (v2, _) = s
        .skills
        .update(&c, id, &skill_body("v2"), Some(1), None)
        .await
        .expect("update");
    assert_eq!(v2, 2);
    let (v, body_v1, _raw) = s.skills.get_version(&c, id, 1, None).await.expect("v1");
    assert_eq!(v, 1);
    assert!(body_v1.description.contains("v1"), "過去版は不変");

    // 不正 body は 拒否される（未知ツール名・パストラバーサル・空 instructions）。
    for (bad, code) in [
        (
            json!({ "description": "x", "instructions": "y", "allowed_tools": ["rm_rf"] }),
            "skill.schema_violation",
        ),
        (
            json!({ "description": "x", "instructions": "y",
                    "scripts": [ { "path": "../evil.sh", "kind": "shell", "source": "x" } ] }),
            "skill.invalid_script_path",
        ),
        (
            json!({ "description": "x", "instructions": "  " }),
            "skill.empty_instructions",
        ),
        (
            json!({ "description": "x", "instructions": "y",
                    "scripts": [ { "path": "scripts/a.sh", "kind": "shiki", "source": "x" } ] }),
            "skill.script_kind_mismatch",
        ),
        (
            json!({ "description": "x", "instructions": "y",
                    "knowledge_scope": { "folders": [], "files": [] } }),
            "skill.empty_scope",
        ),
    ] {
        let err = s
            .skills
            .create(&c, &format!("bad-{}", Uuid::new_v4()), &bad, None)
            .await
            .expect_err("reject");
        let GuiError::Validation(errors) = err else {
            panic!("validation error expected");
        };
        assert!(
            errors.iter().any(|e| e.code == code),
            "expected {code}, got {errors:?}"
        );
    }

    // 別 kind を skill エンドポイントで上書きできない。
    let script = s
        .artifacts
        .create(
            &c,
            NewArtifact {
                kind: ArtifactKind::Script,
                name: "s1".into(),
                body: json!({}),
            },
            None,
        )
        .await
        .expect("script");
    assert!(s
        .skills
        .update(&c, script.id, &skill_body("x"), None, None)
        .await
        .is_err());
}

async fn workflow(s: &Stores, c: &AuthContext, name: &str) -> Uuid {
    s.artifacts
        .create(
            c,
            NewArtifact {
                kind: ArtifactKind::Workflow,
                name: name.into(),
                body: json!({ "rev": 1 }),
            },
            None,
        )
        .await
        .expect("wf")
        .id
}

#[tokio::test]
async fn miniapp_pins_validated_and_resolve_rechecks() {
    let Some(pool) = setup().await else { return };
    let s = stores(pool.clone(), Arc::new(AllowAll));
    let tenant = unique_tenant();
    let c = ctx(&tenant, "alice");

    let (skill_id, _) = s
        .skills
        .create(&c, "app-skill", &skill_body("app"), None)
        .await
        .expect("skill");
    let wf = workflow(&s, &c, "app-wf").await;

    // 作成（ピン解決・kind 検査）→ resolve が検証済み一式を返す（6.10 受け入れ条件①）。
    let body = json!({
        "description": "経費精算アプリ",
        "screen": expense_screen("経費"),
        "skill": { "artifact_id": skill_id, "version": 1 },
        "workflows": [ { "alias": "expense", "artifact_id": wf, "version": 1 } ]
    });
    let app_id = s
        .mini_apps
        .create(&c, "expense-app", &body, gui::SaveMode::Draft, None)
        .await
        .expect("create")
        .id;
    let resolved = s
        .mini_apps
        .resolve(&c, app_id, None, None)
        .await
        .expect("resolve");
    assert_eq!(resolved.version, 1);
    assert!(resolved.body.screen.contains("申請する"));
    assert!(resolved.skill.ready().is_some());
    assert!(resolved.unavailable().is_empty());

    // 存在しないピン・kind 不一致ピンは保存時に拒否される。
    let bad = json!({
        "description": "x",
        "screen": expense_screen("x"),
        "workflows": [ { "alias": "expense", "artifact_id": Uuid::new_v4(), "version": 1 } ]
    });
    let err = s
        .mini_apps
        .create(&c, "bad-app", &bad, gui::SaveMode::Draft, None)
        .await
        .expect_err("unresolved pin");
    let GuiError::Validation(errors) = err else {
        panic!("validation error expected");
    };
    assert!(errors.iter().any(|e| e.code == "miniapp.pin_unresolved"));
    // 誤りの文言は部品を別名と版で指し、部品の id を出さない（利用者の画面にそのまま出る・BUG-80）。
    let missing = bad["workflows"][0]["artifact_id"]
        .as_str()
        .unwrap()
        .to_string();
    let unresolved = errors
        .iter()
        .find(|e| e.code == "miniapp.pin_unresolved")
        .unwrap();
    assert_eq!(
        unresolved.message,
        "ワークフロー「expense」（v1）が見つからないか、あなたには読めません"
    );
    assert_eq!(unresolved.path.as_deref(), Some("workflows[0]"));
    assert!(!unresolved.message.contains(&missing));
    let wrong_kind = json!({
        "description": "x",
        "screen": expense_screen("x"),
        "workflows": [ { "alias": "expense", "artifact_id": skill_id, "version": 1 } ]
    });
    let err = s
        .mini_apps
        .create(&c, "kind-app", &wrong_kind, gui::SaveMode::Draft, None)
        .await
        .expect_err("kind 不一致のピン");
    let GuiError::Validation(errors) = err else {
        panic!("validation error expected");
    };
    // kind が違う部品も、無い部品と同じ文言（存在を区別させない）で、id も kind も出さない。
    assert_eq!(
        errors
            .iter()
            .map(|e| (e.code.as_str(), e.message.as_str()))
            .collect::<Vec<_>>(),
        vec![(
            "miniapp.pin_unresolved",
            "ワークフロー「expense」（v1）が見つからないか、あなたには読めません"
        )]
    );
    // 束ねたスキルも同じ（スキルには別名が無いので版で指す）。
    let missing_skill = Uuid::new_v4();
    let bad_skill = json!({
        "description": "x",
        "screen": expense_screen("x"),
        "skill": { "artifact_id": missing_skill, "version": 3 },
        "workflows": [ { "alias": "expense", "artifact_id": wf, "version": 1 } ]
    });
    let err = s
        .mini_apps
        .create(
            &c,
            "skill-missing-app",
            &bad_skill,
            gui::SaveMode::Draft,
            None,
        )
        .await
        .expect_err("無いスキルのピン");
    let GuiError::Validation(errors) = err else {
        panic!("validation error expected");
    };
    assert_eq!(
        errors
            .iter()
            .map(|e| (e.code.as_str(), e.message.as_str(), e.path.as_deref()))
            .collect::<Vec<_>>(),
        vec![(
            "miniapp.pin_unresolved",
            "スキル（v3）が見つからないか、あなたには読めません",
            Some("skill")
        )]
    );
    assert!(!errors[0].message.contains(&missing_skill.to_string()));

    // 画面のボタンの実行先が束ねたワークフローに無ければ拒否される（実行先 ⊆ ピン集合）。
    let unbundled = json!({
        "description": "x",
        "screen": expense_screen("x"),
        "workflows": []
    });
    let err = s
        .mini_apps
        .create(&c, "unbundled-app", &unbundled, gui::SaveMode::Draft, None)
        .await
        .expect_err("binding not bundled");
    let GuiError::Validation(errors) = err else {
        panic!("validation error expected");
    };
    assert!(errors
        .iter()
        .any(|e| e.code == "miniapp.workflow_not_bundled"));
}

/// 起動口の偽物（呼ばれた回数を数え、毎回新しい run id を返す）。
#[derive(Default)]
struct CountingStarter(std::sync::atomic::AtomicUsize);

#[async_trait]
impl WorkflowStarter for CountingStarter {
    async fn start_pinned(
        &self,
        _ctx: &AuthContext,
        _workflow_id: Uuid,
        _version: i64,
        _input: &serde_json::Value,
    ) -> Result<Option<Uuid>, ActionError> {
        unreachable!("ミニアプリはバンドル権限で起動する")
    }

    async fn start_pinned_via_bundle(
        &self,
        _ctx: &AuthContext,
        _bundle_id: Uuid,
        _workflow_id: Uuid,
        _version: i64,
        input: &serde_json::Value,
    ) -> Result<Option<Uuid>, ActionError> {
        // 起動口に届くのは検証後の値だけ（部品に無い key は捨てられる）。
        assert!(input.get("injected").is_none(), "検証後の値だけが届く");
        self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Ok(Some(Uuid::new_v4()))
    }
}

/// 画面のボタン: 画面から読み直し・値の検証・同じ冪等キーは 1 回だけ・起動の記録は本人だけ（#604）。
#[tokio::test]
async fn miniapp_buttons_run_once_and_record() {
    let Some(pool) = setup().await else { return };
    let s = stores(pool.clone(), Arc::new(AllowAll));
    let tenant = unique_tenant();
    let alice = ctx(&tenant, "alice");
    let bob = ctx(&tenant, "bob");
    let wf = workflow(&s, &alice, "expense-wf").await;
    let body = json!({
        "description": "経費",
        "screen": expense_screen("経費"),
        "workflows": [ { "alias": "expense", "artifact_id": wf, "version": 1 } ]
    });
    let app_id = s
        .mini_apps
        .create(&alice, "buttons-app", &body, gui::SaveMode::Draft, None)
        .await
        .expect("create")
        .id;
    let screen = expense_screen("経費");
    let block = yui::extract_action_blocks(&screen).remove(0).hash;
    let starter = Arc::new(CountingStarter::default());
    let mut dispatcher = ActionDispatcher::new(storage::audit::AuditRecorder::new(pool.clone()));
    dispatcher.set_workflow_starter(starter.clone());
    let req = |values: serde_json::Value, key: Option<&str>| MiniAppActionRequest {
        version: 1,
        action_id: format!("{block}:a1"),
        params: values.as_object().cloned().unwrap_or_default(),
        idempotency_key: key.map(str::to_string),
    };

    // 値の検証（必須の金額が無い）と冪等キーの欠落は起動しない。
    let err = s
        .mini_apps
        .invoke_yui_action(
            &alice,
            &dispatcher,
            app_id,
            req(json!({}), Some("key-0001")),
            None,
        )
        .await
        .expect_err("必須の値が無い");
    assert!(
        matches!(err, ActionError::Invalid(ref m) if m.contains("金額")),
        "{err:?}"
    );
    let ok_values = json!({ "amount": 1200, "category": "交通費", "injected": true });
    let err = s
        .mini_apps
        .invoke_yui_action(
            &alice,
            &dispatcher,
            app_id,
            req(ok_values.clone(), None),
            None,
        )
        .await
        .expect_err("冪等キーが無い");
    assert!(matches!(err, ActionError::Invalid(_)));
    // 画面に無いボタンは見つからない。
    let mut missing = req(ok_values.clone(), Some("key-0002"));
    missing.action_id = "0000000000000000:a1".into();
    assert!(matches!(
        s.mini_apps
            .invoke_yui_action(&alice, &dispatcher, app_id, missing, None)
            .await,
        Err(ActionError::NotFound)
    ));
    assert_eq!(starter.0.load(std::sync::atomic::Ordering::SeqCst), 0);

    // 起動し、同じ冪等キーの再送は前の結果を返す（run を増やさない）。
    let first = s
        .mini_apps
        .invoke_yui_action(
            &alice,
            &dispatcher,
            app_id,
            req(ok_values.clone(), Some("key-0003")),
            None,
        )
        .await
        .expect("起動");
    let again = s
        .mini_apps
        .invoke_yui_action(
            &alice,
            &dispatcher,
            app_id,
            req(ok_values.clone(), Some("key-0003")),
            None,
        )
        .await
        .expect("再送");
    assert_eq!(again["duplicate"], true);
    assert_eq!(again["run_id"], first["run_id"]);
    assert_eq!(starter.0.load(std::sync::atomic::Ordering::SeqCst), 1);

    // 記録は押した本人だけ（値の表示つき）。run は workflow_run に無いので「待ち」。
    let runs = s
        .mini_apps
        .my_runs(&alice, app_id, None)
        .await
        .expect("runs");
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].workflow_name, "expense");
    assert_eq!(runs[0].status, MiniAppRunStatus::Queued);
    assert!(runs[0]
        .values
        .iter()
        .any(|v| v.label == "金額" && v.value.contains("1,200")));
    assert!(s
        .mini_apps
        .my_runs(&bob, app_id, None)
        .await
        .expect("bob")
        .is_empty());
}

/// 実 OpenFGA: ロール共有 → 部品を個別共有せずに共有相手が resolve できる・
/// 部品への直接アクセスは依然 403・旧版ピンの再現性。
#[tokio::test]
async fn live_fga_bundle_authority_and_version_pinning() {
    let Some(pool) = setup().await else { return };
    let Ok(base_url) = shiki_testenv::var("OPENFGA_TEST_URL") else {
        eprintln!("OPENFGA_TEST_URL 未設定のためスキップ");
        return;
    };
    use authz::client::{OpenFgaClient, OpenFgaConfig};
    let fga = Arc::new(
        OpenFgaClient::connect(
            reqwest::Client::new(),
            &OpenFgaConfig {
                base_url,
                store_name: format!("shiki-miniapp-test-{}", Uuid::new_v4()),
            },
            &authz::model::default_model(),
        )
        .await
        .expect("OpenFGA 接続"),
    ) as Arc<dyn AuthzClient>;
    let s = stores(pool.clone(), Arc::clone(&fga));

    let tenant = unique_tenant();
    let alice = ctx(&tenant, "alice");
    let bob = ctx(&tenant, "bob");

    // alice が部品＋ミニアプリを作成し、v2 へ改訂する。
    let (skill_id, _) = s
        .skills
        .create(&alice, "share-skill", &skill_body("v1"), None)
        .await
        .expect("skill");
    let body_v1 = json!({
        "description": "v1 アプリ",
        "screen": "# 項目\n",
        "skill": { "artifact_id": skill_id, "version": 1 },
        "workflows": []
    });
    let app_id = s
        .mini_apps
        .create(&alice, "share-app", &body_v1, gui::SaveMode::Draft, None)
        .await
        .expect("create")
        .id;
    let body_v2 = json!({
        "description": "v2 アプリ",
        "screen": "# 感想\n",
        "skill": { "artifact_id": skill_id, "version": 1 },
        "workflows": []
    });
    s.mini_apps
        .update(
            &alice,
            app_id,
            &body_v2,
            Some(1),
            gui::SaveMode::Draft,
            None,
        )
        .await
        .expect("app v2");

    // 共有前: bob は resolve できない。
    assert!(matches!(
        s.mini_apps.resolve(&bob, app_id, None, None).await,
        Err(GuiError::Artifact(ArtifactError::Forbidden))
    ));

    // ミニアプリ**本体だけ**を bob に共有（部品は共有しない）。
    shiki_testenv::directory::add_user(&pool, alice.tenant_id(), alice.org(), "bob").await;
    s.artifacts
        .share(
            &alice,
            app_id,
            &storage::ShareTarget::User {
                id: "bob".to_string(),
            },
            ArtifactRole::Viewer,
            None,
        )
        .await
        .expect("share");

    // 共有された分が一覧（実効 viewer 集合）に出る＝UI から見つけて実行できる（6.11）。
    let shared = s
        .artifacts
        .list_shared_page(&bob, Some(ArtifactKind::MiniApp), None, 50)
        .await
        .expect("shared list")
        .items;
    assert!(
        shared.iter().any(|a| a.id == app_id),
        "共有されたミニアプリが bob の一覧に出る"
    );
    assert!(
        s.artifacts
            .list_shared_page(&alice, Some(ArtifactKind::MiniApp), None, 50)
            .await
            .expect("owner shared list")
            .items
            .iter()
            .all(|a| a.id != app_id),
        "owner 自身の共有一覧には出ない（所有一覧と重複しない）"
    );

    // 共有相手が resolve できる（6.10 受け入れ条件②・部品はバンドル権限で読む）。使う人に出すのは公開した版
    // （D-16）なので、alice が v2 を公開してから。
    s.mini_apps
        .publish(&alice, app_id, 2, None)
        .await
        .expect("publish v2");
    let resolved = s
        .mini_apps
        .resolve(&bob, app_id, None, None)
        .await
        .expect("bob resolve");
    assert_eq!(resolved.version, 2);
    assert_eq!(resolved.body.screen, "# 感想\n", "公開した v2 の画面");
    assert!(
        resolved.skill.ready().is_some(),
        "skill もバンドル権限で読める"
    );

    // 旧版ピンの resolve は旧画面を返す（再現性・6.10 受け入れ条件①）。旧版を開けるのは editor だけで、使う人は
    // 公開した版のほかを開けない（D-16）。
    let resolved_v1 = s
        .mini_apps
        .resolve(&alice, app_id, Some(1), None)
        .await
        .expect("alice resolve v1");
    assert_eq!(
        resolved_v1.body.screen, "# 項目\n",
        "旧版ピンは旧画面のまま"
    );
    assert!(matches!(
        s.mini_apps.resolve(&bob, app_id, Some(1), None).await,
        Err(GuiError::Artifact(ArtifactError::NotPublished {
            published: Some(2)
        }))
    ));

    // 部品への**直接**アクセスは依然 403（バンドル越しのみ・アンビエント権限なし）。
    assert!(matches!(
        s.skills.get_latest(&bob, skill_id, None).await,
        Err(GuiError::Artifact(ArtifactError::Forbidden))
    ));

    // バンドル読みの監査が残る（6.12）。
    let via_bundle: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM audit_log \
         WHERE tenant_id = $1 AND action = 'artifact.read_via_bundle' AND actor = 'bob'",
    )
    .bind(&tenant)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(via_bundle >= 1, "skill のバンドル読みが監査に残る");
    let resolves: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM audit_log \
         WHERE tenant_id = $1 AND action = 'miniapp.resolve' AND actor = 'bob'",
    )
    .bind(&tenant)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(resolves >= 1, "miniapp.resolve が監査に残る");
}

/// 任意の skill のピンが壊れても（skill が削除された・本文が壊れている）アプリは開け、skill だけが使えないと
/// 理由つきで返る。画面のボタンもそのまま使える（BUG-17）。ピンの無いアプリは「無い」のまま。
#[tokio::test]
async fn broken_optional_skill_pin_keeps_the_app_open() {
    let Some(pool) = setup().await else { return };
    let s = stores(pool.clone(), Arc::new(AllowAll));
    let tenant = unique_tenant();
    let alice = ctx(&tenant, "alice");

    let (skill_id, _) = s
        .skills
        .create(&alice, "deleted-skill", &skill_body("v1"), None)
        .await
        .expect("skill");
    let wf = workflow(&s, &alice, "expense-wf").await;
    let screen = expense_screen("経費");
    let body = |skill: Uuid| {
        json!({
            "description": "経費",
            "screen": screen,
            "skill": { "artifact_id": skill, "version": 1 },
            "workflows": [ { "alias": "expense", "artifact_id": wf, "version": 1 } ]
        })
    };
    let app_id = s
        .mini_apps
        .create(
            &alice,
            "skill-app",
            &body(skill_id),
            gui::SaveMode::Draft,
            None,
        )
        .await
        .expect("create")
        .id;
    assert!(s
        .mini_apps
        .resolve(&alice, app_id, None, None)
        .await
        .expect("削除前")
        .skill
        .ready()
        .is_some());

    // skill を消しても、アプリは開けて skill だけが使えない（理由は部品の位置つき）。
    s.artifacts
        .delete(&alice, skill_id, None)
        .await
        .expect("skill を消す");
    let resolved = s
        .mini_apps
        .resolve(&alice, app_id, None, None)
        .await
        .expect("skill が消えてもアプリは開ける");
    assert!(resolved.body.screen.contains("申請する"));
    assert_eq!(
        resolved.body.skill.map(|p| p.artifact_id),
        Some(skill_id),
        "ピンは本文に残る（消えたことを隠さない）"
    );
    assert!(resolved.skill.ready().is_none());
    let reasons = resolved.unavailable();
    assert_eq!(reasons.len(), 1, "{reasons:?}");
    assert_eq!(reasons[0].code, "miniapp.pin_unresolved");
    assert_eq!(reasons[0].path.as_deref(), Some("skill"));
    assert!(reasons[0].message.contains("見つかりません"), "{reasons:?}");

    // 使えなかった部品は miniapp.resolve の監査にも残る。
    let audited: serde_json::Value = sqlx::query_scalar(
        "SELECT metadata FROM audit_log \
         WHERE tenant_id = $1 AND action = 'miniapp.resolve' ORDER BY id DESC LIMIT 1",
    )
    .bind(&tenant)
    .fetch_one(&pool)
    .await
    .expect("audit");
    assert_eq!(
        audited["unavailable"],
        json!([{ "path": "skill", "code": "miniapp.pin_unresolved" }])
    );

    // 画面のボタンは skill に依らずそのまま使える。
    let starter = Arc::new(CountingStarter::default());
    let mut dispatcher = ActionDispatcher::new(storage::audit::AuditRecorder::new(pool.clone()));
    dispatcher.set_workflow_starter(starter.clone());
    let block = yui::extract_action_blocks(&screen).remove(0).hash;
    s.mini_apps
        .invoke_yui_action(
            &alice,
            &dispatcher,
            app_id,
            MiniAppActionRequest {
                version: 1,
                action_id: format!("{block}:a1"),
                params: json!({ "amount": 500, "category": "交通費" })
                    .as_object()
                    .cloned()
                    .unwrap(),
                idempotency_key: Some("broken-skill-0001".into()),
            },
            None,
        )
        .await
        .expect("skill が消えてもボタンは使える");
    assert_eq!(starter.0.load(std::sync::atomic::Ordering::SeqCst), 1);

    // 本文が今の検証を通らない skill（古い形式）も、skill だけを使えないとする。
    let broken = s
        .artifacts
        .create(
            &alice,
            NewArtifact {
                kind: ArtifactKind::Skill,
                name: "old-format-skill".into(),
                body: json!({ "description": "古い形式" }),
            },
            None,
        )
        .await
        .expect("壊れた skill");
    // 保存のときは本文も確かめるので、今は束ねられない（BUG-79）。
    let err = s
        .mini_apps
        .create(
            &alice,
            "broken-skill-app",
            &body(broken.id),
            gui::SaveMode::Draft,
            None,
        )
        .await
        .expect_err("本文が壊れたスキルは束ねられない");
    let GuiError::Validation(errors) = err else {
        panic!("validation error expected");
    };
    assert_eq!(
        errors
            .iter()
            .map(|e| (e.code.as_str(), e.path.as_deref()))
            .collect::<Vec<_>>(),
        vec![("miniapp.skill_broken", Some("skill"))]
    );
    // それより前に保存したアプリ（保存のときに本文を見ていなかった）は、保存の口を通さずに作って確かめる。
    let broken_app = s
        .artifacts
        .create(
            &alice,
            NewArtifact {
                kind: ArtifactKind::MiniApp,
                name: "broken-skill-app".into(),
                body: body(broken.id),
            },
            None,
        )
        .await
        .expect("前からの保存済みのアプリ")
        .id;
    let resolved = s
        .mini_apps
        .resolve(&alice, broken_app, None, None)
        .await
        .expect("本文が壊れた skill でもアプリは開ける");
    let reasons = resolved.unavailable();
    assert_eq!(reasons.len(), 1, "{reasons:?}");
    assert_eq!(reasons[0].code, "miniapp.skill_broken");
    assert_eq!(reasons[0].path.as_deref(), Some("skill"));

    // ピンの無いアプリは「無い」で、使えない部品も無い。
    let plain = s
        .mini_apps
        .create(
            &alice,
            "plain-app",
            &json!({ "description": "x", "screen": "# 説明だけ\n", "workflows": [] }),
            gui::SaveMode::Draft,
            None,
        )
        .await
        .expect("plain")
        .id;
    let resolved = s
        .mini_apps
        .resolve(&alice, plain, None, None)
        .await
        .expect("plain");
    assert!(matches!(resolved.skill, gui::ResolvedSkill::None));
    assert!(resolved.unavailable().is_empty());

    common::purge_tenant_rows(&pool, &tenant).await;
}
