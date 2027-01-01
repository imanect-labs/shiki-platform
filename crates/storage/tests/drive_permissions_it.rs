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

use std::{
    sync::{Arc, OnceLock},
    time::Duration,
};

use authz::{AuthContext, AuthzClient, ObjectType, Relation};
use permission_matrix::{
    check, connect, ctx, held_by, join, keys, member, new_tenant, purge_objects, read, rows,
    tuples, unique, with_cleanup, write, write_after, Case, Cleanup, Op, Outcome, Standing,
};
use serde_json::{json, Value};
use sqlx::PgPool;
use storage::{
    content_address::{blob_object_key, sha256_hex},
    object_store::S3Config,
    GeneralAccessLevel, Node, ObjectStore, ObjectStoreError, S3ObjectStore, ShareRole, ShareTarget,
    StorageError, StorageService, UploadTicket,
};
use uuid::Uuid;

mod permission_matrix;

use Outcome::{Forbidden as DENY, Hidden as HIDE, Pass as PASS};

const TEXT: &str = "text/plain";
const NEW: &[u8] = b"new content";
/// 確定の行が、準備で送っておく中身（[`Drive::stage`]）。
const STAGED: &[u8] = b"staged";
/// アップロードで作るファイルの名前。
const UPLOADED: &str = "up.txt";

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
    write_after("このフォルダへのアップロードの確定", [PASS, PASS, DENY, DENY], |d| Box::pin(async { d.stage(Some(d.folder), None).await }), |d| Box::pin(async { d.finalize().await })),
    write("既存のファイルに送るアップロードの開始", [PASS, PASS, DENY, DENY], |d| Box::pin(async { outcome(d.begin(&d.actor, None, Some(d.file), NEW).await) })),
    write_after("既存のファイルに送るアップロードの確定", [PASS, PASS, DENY, DENY], |d| Box::pin(async { d.stage(None, Some(d.file)).await }), |d| Box::pin(async { d.finalize().await })),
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
    write_after("ルートへのアップロードの確定",   [PASS, DENY], |d| Box::pin(async { d.stage(None, None).await }), |d| Box::pin(async { d.finalize().await })),
];

#[tokio::test]
async fn drive_operations_follow_the_role_on_the_node() {
    with_cleanup(|cleanup| async move {
        if let Some(env) = setup(&cleanup).await {
            check(env, ROLES, BY_ROLE).await;
        }
    })
    .await;
}

#[tokio::test]
async fn placing_at_the_root_requires_org_membership() {
    with_cleanup(|cleanup| async move {
        if let Some(env) = setup(&cleanup).await {
            check(env, MEMBERSHIP, AT_ROOT).await;
        }
    })
    .await;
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

async fn setup(cleanup: &Cleanup) -> Option<Arc<Env>> {
    let (pool, authz) = connect(cleanup).await?;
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
    let tenant = new_tenant(cleanup, &pool);
    purge_objects(cleanup, &store, &tenant);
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
        tenant,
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
    /// 確定の行の準備。
    staged: OnceLock<Staged>,
}

/// 確定だけを残したアップロード。
struct Staged {
    upload_id: Uuid,
    /// 送信したバイトのキー。
    key: String,
    parent: Option<Uuid>,
    target: Option<Uuid>,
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
            staged: OnceLock::new(),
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
            "pending_upload",
            "storage_event_outbox",
        ] {
            state.insert(table.into(), rows(&self.env.pool, table, &self.host).await);
        }
        // blob は参照数だけを比べる（取り出しの期限など、読み取りでも変わる保管の列がある）。
        let references: Value = sqlx::query_scalar(
            "SELECT coalesce(jsonb_object_agg(sha256, refcount), '{}') FROM blob \
             WHERE tenant_id = $1 AND org = $2",
        )
        .bind(self.host.tenant_id())
        .bind(self.host.org())
        .fetch_one(&self.env.pool)
        .await
        .expect("blob の参照数");
        state.insert("blob".into(), references);
        let prefix = format!("{}/{}/", self.host.tenant_id(), self.host.org());
        let objects = keys(self.env.store.as_ref(), &prefix).await;
        state.insert("objects".into(), json!(objects));
        if let Some(staged) = self.staged.get() {
            state.insert("staged".into(), json!(self.object(&staged.key).await));
        }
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
            .begin_upload(by, parent, UPLOADED, TEXT, &sha, size, target, None)
            .await
    }

    /// 開始とバイトの送信までを済ませ、確定だけを残す（開始の後に権限が変わった形）。
    async fn stage(&self, parent: Option<Uuid>, target: Option<Uuid>) {
        let ticket = self
            .begin(&self.host, parent, target, STAGED)
            .await
            .expect("アップロードの開始");
        let key: String = sqlx::query_scalar(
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
            .put_object(&key, STAGED.to_vec(), TEXT)
            .await
            .expect("バイトの送信");
        self.staged
            .set(Staged {
                upload_id: ticket.upload_id,
                key,
                parent,
                target,
            })
            .ok()
            .expect("準備は 1 回だけ");
    }

    /// [`Self::stage`] の続きを `actor` が確定する。通ったら、保存された結果も見る。
    async fn finalize(&self) -> Outcome {
        let staged = self.staged.get().expect("stage が先に走る");
        let node = match self
            .svc()
            .finalize_upload(&self.actor, staged.upload_id, None)
            .await
        {
            Ok(node) => node,
            Err(e) => return outcome::<()>(Err(e)),
        };
        match self.check_finalized(&node, staged).await {
            Ok(()) => PASS,
            Err(why) => Outcome::Failed(format!("{why}: {node:?}")),
        }
    }

    /// 置くと決めた所に新しい版が保存され、開始の行と送信したバイトが消えたか。
    async fn check_finalized(&self, node: &Node, staged: &Staged) -> Result<(), String> {
        let placed = match staged.target {
            Some(file) => node.id == file && node.version > self.edited,
            None => node.parent_id == staged.parent && node.name == UPLOADED,
        };
        if !placed {
            return Err("置く所が違う".into());
        }
        let sha = sha256_hex(STAGED);
        let saved: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM node n JOIN node_version v \
               ON v.node_id = n.id AND v.version = n.version \
              AND v.tenant_id = n.tenant_id AND v.org = n.org \
             WHERE n.tenant_id = $1 AND n.org = $2 AND n.id = $3 AND n.version = $4 \
               AND n.parent_id IS NOT DISTINCT FROM $5 \
               AND n.blob_sha256 = $6 AND v.blob_sha256 = $6 AND n.deleted_at IS NULL)",
        )
        .bind(self.actor.tenant_id())
        .bind(self.actor.org())
        .bind(node.id)
        .bind(node.version)
        .bind(staged.parent)
        .bind(&sha)
        .fetch_one(&self.env.pool)
        .await
        .expect("保存された版");
        if !saved {
            return Err("ノードと版が保存されていない".into());
        }
        let key = blob_object_key(self.actor.tenant_id(), self.actor.org(), &sha);
        if self.object(&key).await.as_deref() != Some(STAGED) {
            return Err("保存された中身が違う".into());
        }
        // 参照数は、この中身を使う版の数（STAGED を使うのはこの確定だけ）。
        let references: i64 = sqlx::query_scalar(
            "SELECT refcount FROM blob WHERE tenant_id = $1 AND org = $2 AND sha256 = $3",
        )
        .bind(self.actor.tenant_id())
        .bind(self.actor.org())
        .bind(&sha)
        .fetch_one(&self.env.pool)
        .await
        .expect("blob の行");
        if references != 1 {
            return Err(format!("blob の参照数が {references}"));
        }
        if rows(&self.env.pool, "pending_upload", &self.actor).await != json!([]) {
            return Err("開始の行が残っている".into());
        }
        if self.object(&staged.key).await.is_some() {
            return Err("送信したバイトが残っている".into());
        }
        Ok(())
    }

    /// 実体の中身（無ければ `None`。読み取りの誤りは、無いこととは分けて落とす）。
    async fn object(&self, key: &str) -> Option<Vec<u8>> {
        match self.env.store.get_object(key).await {
            Ok(bytes) => Some(bytes),
            Err(ObjectStoreError::NotFound(_)) => None,
            Err(e) => panic!("実体を読めない: {e}"),
        }
    }
}

fn user(id: &str) -> ShareTarget {
    ShareTarget::User { id: id.into() }
}
