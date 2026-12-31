//! ドライブの操作ごとの権限の表（実 Postgres・RustFS・OpenFGA）。
//!
//! 新しい操作は [`BY_ROLE`]（対象への役割で決まるもの）か [`AT_ROOT`]（組織のルートに置くもの）に行を足す。
//! 期待値の根拠は `docs/auth/rebac-authorization-guide.md` §8.1（relation の含意）・§9.1（作成）・§9.2（403 と 404）・
//! §9.3（共有の管理は owner）・§9.4（移動は対象と移動先の editor）。

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::print_stderr
)]

use std::{sync::Arc, time::Duration};

use authz::{AuthContext, AuthzClient, ObjectType, Relation};
use permission_matrix::{
    check, connect, ctx, held_by, join, member, read, rows, run_then_purge, tuples, unique, write,
    Case, Op, Outcome, Standing,
};
use serde_json::{json, Value};
use sqlx::PgPool;
use storage::{
    content_address::sha256_hex, object_store::S3Config, GeneralAccessLevel, ObjectStore,
    S3ObjectStore, ShareRole, ShareTarget, StorageError, StorageService, UploadTicket,
};
use uuid::Uuid;

mod permission_matrix;

use Outcome::{Forbidden as DENY, Hidden as HIDE, Pass as PASS};

const TEXT: &str = "text/plain";
const NEW: &[u8] = b"new content";
/// 確定の行が、開始までを済ませておく中身（[`Drive::finalize`]）。
const STAGED: &[u8] = b"staged";

/// 対象のファイル・フォルダに付ける役割。
const ROLES: [Standing; 4] = [
    member("持ち主", Some(Relation::Owner)),
    member("編集者", Some(Relation::Editor)),
    member("閲覧者", Some(Relation::Viewer)),
    member("無関係な人", None),
];

/// 組織のメンバーかどうか（どちらも、移すファイル・フォルダの持ち主）。
const MEMBERSHIP: [Standing; 2] = [
    member("メンバー", Some(Relation::Owner)),
    Standing {
        name: "メンバーでない人",
        relation: Some(Relation::Owner),
        member: false,
    },
];

#[rustfmt::skip]
static BY_ROLE: &[Op<Drive, 4>] = &[
    //                                 持ち主 編集者 閲覧者 無関係
    write("ファイルの共有",             [PASS, DENY, DENY, DENY], |d| Box::pin(async { d.share(d.file).await })),
    write("フォルダの共有",             [PASS, DENY, DENY, DENY], |d| Box::pin(async { d.share(d.folder).await })),
    write("ファイルの共有の解除",       [PASS, DENY, DENY, DENY], |d| Box::pin(async { d.unshare(d.file).await })),
    write("フォルダの共有の解除",       [PASS, DENY, DENY, DENY], |d| Box::pin(async { d.unshare(d.folder).await })),
    read ("共有相手の一覧",             [PASS, DENY, DENY, DENY], |d| Box::pin(async { outcome(d.svc().list_shares(&d.actor, d.file, None).await) })),
    write("共有リンクの発行",           [PASS, DENY, DENY, DENY], |d| Box::pin(async { d.create_link().await })),
    read ("共有リンクの一覧",           [PASS, DENY, DENY, DENY], |d| Box::pin(async { outcome(d.svc().list_share_links(&d.actor, d.file, None).await) })),
    write("共有リンクの失効",           [PASS, DENY, DENY, DENY], |d| Box::pin(async { outcome(d.svc().revoke_share_link(&d.actor, d.link, None).await) })),
    write("共有リンクの延長",           [PASS, DENY, DENY, DENY], |d| Box::pin(async { d.extend_link().await })),
    write("ファイルの削除",             [PASS, PASS, DENY, DENY], |d| Box::pin(async { outcome(d.svc().soft_delete_file(&d.actor, d.file, None).await) })),
    write("フォルダの削除",             [PASS, PASS, DENY, DENY], |d| Box::pin(async { outcome(d.svc().soft_delete_folder(&d.actor, d.folder, None).await) })),
    write("ファイルの改名",             [PASS, PASS, DENY, DENY], |d| Box::pin(async { outcome(d.svc().rename_file(&d.actor, d.file, "renamed.txt", None).await) })),
    write("フォルダの改名",             [PASS, PASS, DENY, DENY], |d| Box::pin(async { outcome(d.svc().update_folder(&d.actor, d.folder, Some("renamed"), None, None).await) })),
    write("ファイルの移動",             [PASS, PASS, DENY, DENY], |d| Box::pin(async { outcome(d.svc().move_file(&d.actor, d.file, Some(d.own_folder), None).await) })),
    write("フォルダの移動",             [PASS, PASS, DENY, DENY], |d| Box::pin(async { outcome(d.svc().move_folder(&d.actor, d.folder, Some(d.own_folder), None).await) })),
    write("このフォルダへのファイルの移動", [PASS, PASS, DENY, DENY], |d| Box::pin(async { outcome(d.svc().move_file(&d.actor, d.own_file, Some(d.folder), None).await) })),
    write("このフォルダへのフォルダの移動", [PASS, PASS, DENY, DENY], |d| Box::pin(async { outcome(d.svc().move_folder(&d.actor, d.own_folder, Some(d.folder), None).await) })),
    write("このフォルダでのフォルダの作成", [PASS, PASS, DENY, DENY], |d| Box::pin(async { outcome(d.svc().create_folder(&d.actor, Some(d.folder), "new", None).await) })),
    write("このフォルダへのアップロードの開始", [PASS, PASS, DENY, DENY], |d| Box::pin(async { outcome(d.begin(&d.actor, Some(d.folder), None, NEW).await) })),
    write("このフォルダへのアップロードの確定", [PASS, PASS, DENY, DENY], |d| Box::pin(async { d.finalize(Some(d.folder), None).await })),
    write("既存のファイルに送るアップロードの開始", [PASS, PASS, DENY, DENY], |d| Box::pin(async { outcome(d.begin(&d.actor, None, Some(d.file), NEW).await) })),
    write("既存のファイルに送るアップロードの確定", [PASS, PASS, DENY, DENY], |d| Box::pin(async { d.finalize(None, Some(d.file)).await })),
    write("上書き",                     [PASS, PASS, DENY, DENY], |d| Box::pin(async { outcome(d.svc().update_file_content_internal(&d.actor, d.file, NEW, TEXT, None).await) })),
    write("版を指定した上書き",         [PASS, PASS, DENY, DENY], |d| Box::pin(async { outcome(d.svc().update_file_content_from_base(&d.actor, d.file, d.edited, NEW, TEXT, None).await) })),
    write("ファイルのごみ箱からの復元", [PASS, PASS, DENY, DENY], |d| Box::pin(async { outcome(d.svc().restore_file(&d.actor, d.trashed_file, None).await) })),
    write("フォルダのごみ箱からの復元", [PASS, PASS, DENY, DENY], |d| Box::pin(async { outcome(d.svc().restore_folder(&d.actor, d.trashed_folder, None).await) })),
    write("版の復元",                   [PASS, PASS, DENY, DENY], |d| Box::pin(async { outcome(d.svc().restore_version(&d.actor, d.file, d.first, None).await) })),
    write("編集の取り消し",             [PASS, PASS, DENY, DENY], |d| Box::pin(async { outcome(d.svc().revert_edit(&d.actor, d.file, &[d.edited], false, None).await) })),
    read ("版の一覧",                   [PASS, PASS, PASS, HIDE], |d| Box::pin(async { outcome(d.svc().list_versions(&d.actor, d.file, None, 10, None).await) })),
    read ("版の取り出し",               [PASS, PASS, PASS, HIDE], |d| Box::pin(async { outcome(d.svc().issue_version_download_url(&d.actor, d.file, d.first, None).await) })),
];

#[rustfmt::skip]
static AT_ROOT: &[Op<Drive, 2>] = &[
    //                                 メンバー でない人
    write("ルートでのフォルダの作成",       [PASS, DENY], |d| Box::pin(async { outcome(d.svc().create_folder(&d.actor, None, "new", None).await) })),
    write("ルートへのファイルの移動",       [PASS, DENY], |d| Box::pin(async { outcome(d.svc().move_file(&d.actor, d.nested_file, None, None).await) })),
    write("ルートへのフォルダの移動",       [PASS, DENY], |d| Box::pin(async { outcome(d.svc().move_folder(&d.actor, d.nested_folder, None, None).await) })),
    write("ルートへのアップロードの開始",   [PASS, DENY], |d| Box::pin(async { outcome(d.begin(&d.actor, None, None, NEW).await) })),
    write("ルートへのアップロードの確定",   [PASS, DENY], |d| Box::pin(async { d.finalize(None, None).await })),
];

#[tokio::test]
async fn drive_operations_follow_the_role_on_the_node() {
    let Some(env) = setup().await else { return };
    let (pool, tenant) = (env.pool.clone(), env.tenant.clone());
    run_then_purge(&pool, &tenant, check(env, ROLES, BY_ROLE)).await;
}

#[tokio::test]
async fn placing_at_the_root_requires_org_membership() {
    let Some(env) = setup().await else { return };
    let (pool, tenant) = (env.pool.clone(), env.tenant.clone());
    run_then_purge(&pool, &tenant, check(env, MEMBERSHIP, AT_ROOT)).await;
}

fn outcome<T>(result: Result<T, StorageError>) -> Outcome {
    match result {
        Ok(_) => PASS,
        Err(StorageError::Forbidden) => DENY,
        Err(StorageError::NotFound) => HIDE,
        Err(e) => Outcome::Failed(format!("{e:?}")),
    }
}

struct Env {
    pool: PgPool,
    authz: Arc<dyn AuthzClient>,
    store: Arc<dyn ObjectStore>,
    service: StorageService,
    tenant: String,
}

async fn setup() -> Option<Arc<Env>> {
    let (pool, authz) = connect().await?;
    let env_or = |name: &str, default: &str| std::env::var(name).unwrap_or_else(|_| default.into());
    let endpoint = env_or("STORAGE_TEST_S3_ENDPOINT", "http://localhost:9000");
    let store: Arc<dyn ObjectStore> = Arc::new(S3ObjectStore::new(&S3Config {
        internal_endpoint: endpoint.clone(),
        public_endpoint: endpoint,
        bucket: "shiki-it-blobs".into(),
        access_key: env_or("STORAGE_TEST_S3_ACCESS_KEY", "minioadmin"),
        secret_key: env_or("STORAGE_TEST_S3_SECRET_KEY", "minioadmin"),
        region: "us-east-1".into(),
        presign_get_ttl_secs: 300,
        presign_put_ttl_secs: 900,
        cors_allowed_origins: vec![],
    }));
    store.ensure_bucket().await.expect("バケット準備");
    let service = StorageService::new(
        pool.clone(),
        Arc::clone(&store),
        Arc::clone(&authz),
        Duration::from_mins(5),
        Duration::from_mins(15),
        1024 * 1024,
    );
    Some(Arc::new(Env {
        pool,
        authz,
        store,
        service,
        tenant: unique("t"),
    }))
}

/// 組織 1 つ分のドライブ。`host` が全部を作り、`actor` が操作を呼ぶ。
struct Drive {
    env: Arc<Env>,
    host: AuthContext,
    actor: AuthContext,
    /// 役割を付ける対象。`file` は 2 版（`first`・`edited`）を持ち、`file` と `folder` は `guest` に共有済み。
    file: Uuid,
    first: i64,
    edited: i64,
    link: Uuid,
    folder: Uuid,
    trashed_file: Uuid,
    trashed_folder: Uuid,
    /// 移動の相手にする、いつも `actor` が持ち主のもの。`nested_*` はフォルダの中にある。
    own_file: Uuid,
    own_folder: Uuid,
    nested_file: Uuid,
    nested_folder: Uuid,
}

impl Case for Drive {
    type Env = Env;

    async fn build(env: Arc<Env>, standing: Standing) -> Self {
        let org = unique("o");
        let host = ctx(&env.tenant, &org, "host");
        // タプルはテナントで共通なので、並んで走るほかの組と ID を分ける。
        let actor = ctx(&env.tenant, &org, &unique("actor"));
        let authz = env.authz.as_ref();
        join(authz, &host).await;

        let svc = &env.service;
        let folder = async |parent, name| {
            let node = svc.create_folder(&host, parent, name, None).await;
            node.expect("フォルダ").id
        };
        let file = async |parent, name| {
            let node = svc
                .write_file_internal(&host, parent, name, b"v1", TEXT, None)
                .await;
            node.expect("ファイル")
        };
        let target = file(None, "target.txt").await;
        let edited = svc
            .update_file_content_internal(&host, target.id, b"v2", TEXT, None)
            .await
            .expect("2 版目");
        let link = svc
            .create_share_link(
                &host,
                target.id,
                GeneralAccessLevel::Restricted,
                ShareRole::Viewer,
                None,
                None,
                None,
                None,
            )
            .await
            .expect("共有リンク");
        let target_folder = folder(None, "target").await;
        file(Some(target_folder), "inside.txt").await;
        for node in [target.id, target_folder] {
            svc.share_node(&host, node, &user("guest"), ShareRole::Viewer, None)
                .await
                .expect("共有");
        }
        let trashed_file = file(None, "trashed.txt").await.id;
        svc.soft_delete_file(&host, trashed_file, None)
            .await
            .expect("ファイルの削除");
        let trashed_folder = folder(None, "trashed").await;
        svc.soft_delete_folder(&host, trashed_folder, None)
            .await
            .expect("フォルダの削除");
        let own_file = file(None, "own.txt").await.id;
        let own_folder = folder(None, "own").await;
        let shelf = folder(None, "shelf").await;
        let nested_file = file(Some(shelf), "nested.txt").await.id;
        let nested_folder = folder(Some(shelf), "nested").await;

        let ns = actor.ns();
        let file_obj = |id: Uuid| ns.file(&id.to_string());
        let folder_obj = |id: Uuid| ns.folder(&id.to_string());
        let own = [
            file_obj(own_file),
            file_obj(nested_file),
            folder_obj(own_folder),
            folder_obj(nested_folder),
        ];
        let owner = Standing {
            relation: Some(Relation::Owner),
            ..standing
        };
        owner.give(authz, &actor, &own).await;
        let targets = [
            file_obj(target.id),
            file_obj(trashed_file),
            folder_obj(target_folder),
            folder_obj(trashed_folder),
        ];
        standing.give(authz, &actor, &targets).await;

        Drive {
            file: target.id,
            first: target.version,
            edited: edited.version,
            link: link.link_id,
            folder: target_folder,
            trashed_file,
            trashed_folder,
            own_file,
            own_folder,
            nested_file,
            nested_folder,
            host,
            actor,
            env,
        }
    }

    async fn snapshot(&self) -> Value {
        let mut state = serde_json::Map::new();
        for table in [
            "node",
            "node_closure",
            "node_version",
            "node_direct_share",
            "node_share_link",
            "storage_event_outbox",
        ] {
            state.insert(table.into(), rows(&self.env.pool, table, &self.host).await);
        }
        // 確定の行が準備で足した開始（STAGED）は数えない。
        let begun: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM pending_upload \
             WHERE tenant_id = $1 AND org = $2 AND created_by = $3 AND declared_sha256 <> $4",
        )
        .bind(self.host.tenant_id())
        .bind(self.host.org())
        .bind(&self.actor.principal().id)
        .bind(sha256_hex(STAGED))
        .fetch_one(&self.env.pool)
        .await
        .expect("pending_upload");
        state.insert("pending_upload".into(), json!(begun));
        let ns = self.host.ns();
        for (name, object) in [
            ("file", ns.file(&self.file.to_string())),
            ("folder", ns.folder(&self.folder.to_string())),
            ("trashed_file", ns.file(&self.trashed_file.to_string())),
            (
                "trashed_folder",
                ns.folder(&self.trashed_folder.to_string()),
            ),
            ("own_file", ns.file(&self.own_file.to_string())),
            ("own_folder", ns.folder(&self.own_folder.to_string())),
            ("nested_file", ns.file(&self.nested_file.to_string())),
            ("nested_folder", ns.folder(&self.nested_folder.to_string())),
        ] {
            state.insert(
                format!("tuples:{name}"),
                tuples(self.env.authz.as_ref(), &object).await,
            );
        }
        for kind in [ObjectType::File, ObjectType::Folder] {
            state.insert(
                format!("held:{}", kind.as_str()),
                held_by(self.env.authz.as_ref(), &self.actor, kind).await,
            );
        }
        Value::Object(state)
    }
}

impl Drive {
    fn svc(&self) -> &StorageService {
        &self.env.service
    }

    async fn share(&self, node: Uuid) -> Outcome {
        let target = user("newcomer");
        outcome(
            self.svc()
                .share_node(&self.actor, node, &target, ShareRole::Viewer, None)
                .await,
        )
    }

    async fn unshare(&self, node: Uuid) -> Outcome {
        let target = user("guest");
        outcome(
            self.svc()
                .unshare_node(&self.actor, node, &target, ShareRole::Viewer, None)
                .await,
        )
    }

    async fn create_link(&self) -> Outcome {
        outcome(
            self.svc()
                .create_share_link(
                    &self.actor,
                    self.file,
                    GeneralAccessLevel::Restricted,
                    ShareRole::Editor,
                    None,
                    None,
                    None,
                    None,
                )
                .await,
        )
    }

    async fn extend_link(&self) -> Outcome {
        let until = chrono::Utc::now() + chrono::Duration::days(30);
        outcome(
            self.svc()
                .extend_share_link(&self.actor, self.link, Some(until), None)
                .await,
        )
    }

    async fn begin(
        &self,
        by: &AuthContext,
        parent: Option<Uuid>,
        target: Option<Uuid>,
        content: &[u8],
    ) -> Result<UploadTicket, StorageError> {
        let (sha, size) = (sha256_hex(content), content.len() as i64);
        self.svc()
            .begin_upload(by, parent, "up.txt", TEXT, &sha, size, target, None)
            .await
    }

    /// 開始とバイトの送信までは済んでいて、確定だけを `actor` が呼ぶ（開始の後に権限が変わった形）。
    async fn finalize(&self, parent: Option<Uuid>, target: Option<Uuid>) -> Outcome {
        let ticket = self
            .begin(&self.host, parent, target, STAGED)
            .await
            .expect("アップロードの開始");
        let staging_key: String = sqlx::query_scalar(
            "UPDATE pending_upload SET created_by = $3 \
             WHERE tenant_id = $1 AND upload_id = $2 RETURNING staging_key",
        )
        .bind(self.actor.tenant_id())
        .bind(ticket.upload_id)
        .bind(&self.actor.principal().id)
        .fetch_one(&self.env.pool)
        .await
        .expect("開始した人の付け替え");
        self.env
            .store
            .put_object(&staging_key, STAGED.to_vec(), TEXT)
            .await
            .expect("バイトの送信");
        let got = outcome(
            self.svc()
                .finalize_upload(&self.actor, ticket.upload_id, None)
                .await,
        );
        let waiting: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM pending_upload WHERE tenant_id = $1 AND upload_id = $2)",
        )
        .bind(self.actor.tenant_id())
        .bind(ticket.upload_id)
        .fetch_one(&self.env.pool)
        .await
        .expect("pending_upload");
        if got != PASS && !waiting {
            return Outcome::Failed(format!("{got:?} なのに、開始の行が消えている"));
        }
        got
    }
}

fn user(id: &str) -> ShareTarget {
    ShareTarget::User { id: id.into() }
}
