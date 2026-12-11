//! チャットのツール `drive.convert_to_word`（一太郎 → Word・トラックJTD・JTD.7）の結合テスト。
//!
//! 実 Postgres が必要（`STORAGE_TEST_DATABASE_URL`）。原本の置き場は in-memory の ObjectStore で、
//! 確かめたいのは StorageService を通る読み書き・冪等・テナント境界なので S3 は使わない。
//!
//! 検証:
//! - 変換は承認ゲート対象で、同じフォルダに `<元の名前>.docx` を作り、原本は変えない
//! - 同じ実行の再試行は前の結果を返す（二重に作らない）。別の実行は同名を避けて番号を付ける
//! - 別テナントからは見えない。一太郎でないファイル・読めない一太郎は理由を言って断る

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::print_stderr
)]

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use agent_core::Tool;
use async_trait::async_trait;
use authz::{
    AuthContext, AuthzClient, AuthzError, Consistency, FgaObject, ObjectType, Principal,
    ReadTupleKey, Relation, Subject,
};
use chat::drive_convert_tool::DriveConvertTool;
use sqlx::postgres::PgPoolOptions;
use storage::{ObjectStore, ObjectStoreError, StorageService};
use uuid::Uuid;

/// 公開されている判定用サンプル（`crates/jtd/tests/fixtures/README.md`）。
const F1: &[u8] = include_bytes!("../../jtd/tests/fixtures/f1.jtd");

/// 全許可のモック authz（テナント境界は StorageService 自身の `tenant_id` で効く）。
struct AllowAll;

#[async_trait]
impl AuthzClient for AllowAll {
    async fn check(
        &self,
        _: &Subject,
        _: Relation,
        _: &FgaObject,
        _: Consistency,
    ) -> Result<bool, AuthzError> {
        Ok(true)
    }
    async fn write_tuple(
        &self,
        _: &Subject,
        _: Relation,
        _: &FgaObject,
    ) -> Result<bool, AuthzError> {
        Ok(true)
    }
    async fn delete_tuple(
        &self,
        _: &Subject,
        _: Relation,
        _: &FgaObject,
    ) -> Result<bool, AuthzError> {
        Ok(true)
    }
    async fn read_tuples(
        &self,
        _: &FgaObject,
        _: Option<Relation>,
    ) -> Result<Vec<ReadTupleKey>, AuthzError> {
        Ok(vec![])
    }
    async fn list_objects(
        &self,
        _: &Subject,
        _: Relation,
        _: ObjectType,
    ) -> Result<Vec<String>, AuthzError> {
        Ok(vec![])
    }
    async fn delete_object_tuples(&self, _: &FgaObject) -> Result<u32, AuthzError> {
        Ok(0)
    }
    async fn read_subject_objects(
        &self,
        _: &Subject,
        _: ObjectType,
    ) -> Result<Vec<String>, AuthzError> {
        Ok(vec![])
    }
}

/// バイト保持の in-memory ObjectStore。
#[derive(Default)]
struct MemStore {
    objects: Mutex<HashMap<String, Vec<u8>>>,
}

#[async_trait]
impl ObjectStore for MemStore {
    async fn ensure_bucket(&self) -> Result<(), ObjectStoreError> {
        Ok(())
    }
    async fn presign_get_internal(&self, _: &str, _: Duration) -> Result<String, ObjectStoreError> {
        Ok("http://mem".into())
    }
    async fn presign_put(&self, _: &str, _: Duration, _: i64) -> Result<String, ObjectStoreError> {
        Ok("http://mem".into())
    }
    async fn presign_get(
        &self,
        _: &str,
        _: Duration,
        _: Option<&str>,
        _: Option<&str>,
    ) -> Result<String, ObjectStoreError> {
        Ok("http://mem".into())
    }
    async fn read_and_hash(&self, _: &str) -> Result<(String, u64), ObjectStoreError> {
        Err(ObjectStoreError::NotFound("mem".into()))
    }
    async fn put_object(&self, key: &str, bytes: Vec<u8>, _: &str) -> Result<(), ObjectStoreError> {
        self.objects.lock().unwrap().insert(key.into(), bytes);
        Ok(())
    }
    async fn get_object(&self, key: &str) -> Result<Vec<u8>, ObjectStoreError> {
        self.objects
            .lock()
            .unwrap()
            .get(key)
            .cloned()
            .ok_or_else(|| ObjectStoreError::NotFound(key.into()))
    }
    async fn exists(&self, key: &str) -> Result<bool, ObjectStoreError> {
        Ok(self.objects.lock().unwrap().contains_key(key))
    }
    async fn copy(&self, _: &str, _: &str) -> Result<(), ObjectStoreError> {
        Ok(())
    }
    async fn delete(&self, _: &str) -> Result<(), ObjectStoreError> {
        Ok(())
    }
    async fn list_prefix(
        &self,
        _: &str,
        _: Option<&str>,
    ) -> Result<(Vec<String>, Option<String>), ObjectStoreError> {
        Ok((vec![], None))
    }
    async fn delete_batch(&self, _: &[String]) -> Result<(), ObjectStoreError> {
        Ok(())
    }
}

async fn storage() -> Option<Arc<StorageService>> {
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
    Some(Arc::new(StorageService::new(
        pool,
        Arc::new(MemStore::default()),
        Arc::new(AllowAll),
        Duration::from_mins(5),
        Duration::from_mins(15),
        64 * 1024 * 1024,
    )))
}

fn ctx(tenant: &str) -> AuthContext {
    AuthContext::new(
        Principal {
            kind: authz::PrincipalKind::User,
            id: "alice".into(),
            email: None,
            groups: vec![],
            roles: vec![],
            tenant_id: Some(tenant.into()),
        },
        "acme".into(),
        authz::TenantId::parse(tenant).unwrap(),
    )
}

fn created_id(outcome: &agent_core::ToolOutcome) -> Uuid {
    assert!(!outcome.is_error, "{}", outcome.content);
    assert_eq!(outcome.artifacts.len(), 1);
    Uuid::parse_str(&outcome.artifacts[0].node_id).unwrap()
}

#[tokio::test]
async fn converts_next_to_the_original_and_replays() {
    let Some(storage) = storage().await else {
        return;
    };
    let tenant = format!("jtd-{}", Uuid::new_v4());
    let ctx = ctx(&tenant);
    let folder = storage
        .create_folder(&ctx, None, "申請", None)
        .await
        .unwrap();
    let source = storage
        .write_file_internal(
            &ctx,
            Some(folder.id),
            "計画書.jtd",
            F1,
            "application/octet-stream",
            None,
        )
        .await
        .unwrap();
    let run_id = Uuid::new_v4();
    let tool = DriveConvertTool::new(storage.clone(), run_id);
    assert!(tool.requires_confirmation());
    assert_eq!(tool.name(), "drive.convert_to_word");
    let input = serde_json::json!({ "node_id": source.id });

    let first = tool.call(&ctx, input.clone(), None).await.unwrap();
    let id = created_id(&first);
    assert!(first.content.contains("計画書.docx"), "{}", first.content);
    let (node, bytes) = storage.read_file_internal(&ctx, id, None).await.unwrap();
    assert_eq!(node.name, "計画書.docx");
    assert_eq!(node.parent_id, Some(folder.id));
    assert!(bytes.starts_with(b"PK"), "docx は zip");

    let (unchanged, original) = storage
        .read_file_internal(&ctx, source.id, None)
        .await
        .unwrap();
    assert_eq!(unchanged.version, source.version);
    assert_eq!(original, F1);

    // 同じ実行の再試行は前の結果を返す（二重に作らない）。
    let replay = DriveConvertTool::new(storage.clone(), run_id)
        .call(&ctx, input.clone(), None)
        .await
        .unwrap();
    assert_eq!(created_id(&replay), id);
    assert!(replay.content.contains("復元"), "{}", replay.content);

    // 別の実行は同じ名前を避けて番号を付ける。
    let again = DriveConvertTool::new(storage.clone(), Uuid::new_v4())
        .call(&ctx, input.clone(), None)
        .await
        .unwrap();
    let second = created_id(&again);
    assert_ne!(second, id);
    let (numbered, _) = storage
        .read_file_internal(&ctx, second, None)
        .await
        .unwrap();
    assert_ne!(numbered.name, "計画書.docx");
    assert!(
        std::path::Path::new(&numbered.name)
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("docx")),
        "{}",
        numbered.name
    );

    // 別テナントからは見えない。
    let foreign = tool
        .call(&self::ctx(&format!("other-{tenant}")), input, None)
        .await
        .unwrap();
    assert!(foreign.is_error);
    assert!(
        foreign.content.contains("アクセスできません"),
        "{}",
        foreign.content
    );
}

#[tokio::test]
async fn refuses_what_it_cannot_convert() {
    let Some(storage) = storage().await else {
        return;
    };
    let ctx = ctx(&format!("jtd-{}", Uuid::new_v4()));
    let text = storage
        .write_file_internal(&ctx, None, "メモ.txt", b"memo", "text/plain", None)
        .await
        .unwrap();
    let broken = storage
        .write_file_internal(
            &ctx,
            None,
            "壊れた.jtd",
            b"not an ichitaro document",
            "application/octet-stream",
            None,
        )
        .await
        .unwrap();
    let tool = DriveConvertTool::new(storage, Uuid::new_v4());

    let not_jtd = tool
        .call(&ctx, serde_json::json!({ "node_id": text.id }), None)
        .await
        .unwrap();
    assert!(not_jtd.is_error);
    assert!(not_jtd.content.contains(".jtd"), "{}", not_jtd.content);

    let unreadable = tool
        .call(&ctx, serde_json::json!({ "node_id": broken.id }), None)
        .await
        .unwrap();
    assert!(unreadable.is_error);
    assert!(
        unreadable.content.contains("読み取れませんでした"),
        "{}",
        unreadable.content
    );

    assert!(tool
        .call(&ctx, serde_json::json!({ "node_id": "bad" }), None)
        .await
        .is_err());
}
