//! 一太郎（.jtd）→ Word 変換の結合テスト（トラックJTD・JTD.7・実 Postgres が必要）。
//!
//! 検証（受け入れ条件）:
//! - 原本を見られる人は変換でき、結果は Word として開ける docx（本文が残る）
//! - 原本を見られない人には、変換の可否で存在を漏らさない（`NotFound` と同じ扱い）
//! - 変換しても原本の .jtd は書き換わらない（版も中身も変わらない）
//! - `.jtd` でない・一太郎として読めないファイルは変換しない

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::print_stderr,
    clippy::pedantic
)]

use std::io::Read as _;
use std::sync::Arc;
use std::time::Duration;

use authz::{AuthContext, AuthzClient, Relation};
use office::{convert_jtd_file, OfficeError};
use sqlx::postgres::PgPoolOptions;
use storage::{Node, StorageError, StorageService};
use uuid::Uuid;

mod common;
use common::{ctx_for, MemStore, RoleAuthz};

/// 公開されている判定用サンプル（`crates/jtd/tests/fixtures/README.md`）。
const F1: &[u8] = include_bytes!("../../jtd/tests/fixtures/f1.jtd");

struct Env {
    storage: Arc<StorageService>,
    authz: Arc<RoleAuthz>,
}

async fn setup() -> Option<Env> {
    let Ok(db_url) = shiki_testenv::var("STORAGE_TEST_DATABASE_URL") else {
        eprintln!("STORAGE_TEST_DATABASE_URL 未設定のためスキップ");
        return None;
    };
    let pool = PgPoolOptions::new()
        .max_connections(5)
        .connect(&db_url)
        .await
        .expect("connect");
    sqlx::migrate!("../../migrations")
        .run(&pool)
        .await
        .expect("migrate");
    let authz = Arc::new(RoleAuthz::new());
    let authz_dyn: Arc<dyn AuthzClient> = authz.clone();
    let storage = Arc::new(StorageService::new(
        pool,
        Arc::new(MemStore::default()),
        authz_dyn,
        Duration::from_secs(120),
        Duration::from_secs(900),
        64 * 1024 * 1024,
    ));
    Some(Env { storage, authz })
}

/// テストごとのテナント。blob は内容で重複排除されるので、DB に前の実行の同じ内容が残っていても
/// このテストの in-memory ストアから読めるよう、テナントを分ける。
fn tenant() -> String {
    format!("jtd-{}", Uuid::new_v4())
}

async fn upload(env: &Env, owner: &AuthContext, name: &str, bytes: &[u8]) -> Node {
    env.authz.grant(&owner.subject(), Relation::Member);
    env.authz.grant(&owner.subject(), Relation::Editor);
    env.authz.grant(&owner.subject(), Relation::Viewer);
    env.storage
        .write_file_internal(owner, None, name, bytes, "application/octet-stream", None)
        .await
        .expect("upload")
}

fn document_xml(docx: &[u8]) -> String {
    let mut zip = zip::ZipArchive::new(std::io::Cursor::new(docx)).expect("docx は zip");
    let mut xml = String::new();
    zip.by_name("word/document.xml")
        .expect("word/document.xml")
        .read_to_string(&mut xml)
        .expect("utf-8");
    xml
}

/// 原本を見られる人は変換でき、原本は変わらない。
#[tokio::test]
async fn owner_converts_and_the_original_stays_unchanged() {
    let Some(env) = setup().await else { return };
    let alice = ctx_for(&format!("alice-{}", Uuid::new_v4()), &tenant());
    let name = format!("計画書-{}.jtd", Uuid::new_v4());
    let original = upload(&env, &alice, &name, F1).await;

    let converted = convert_jtd_file(&env.storage, &alice, original.id, None)
        .await
        .expect("convert");
    assert_eq!(converted.source.id, original.id);
    assert_eq!(converted.name, name.replace(".jtd", ".docx"));
    assert!(converted.content_type().contains("wordprocessingml"));
    let xml = document_xml(&converted.bytes);
    assert!(xml.contains("<w:tbl>"), "罫線の表が Word の表になる");
    assert!(xml.contains("研究計画書"), "本文が残る");

    let saved = env
        .storage
        .write_file_unique_internal(
            &alice,
            converted.source.parent_id,
            &converted.name,
            &converted.bytes,
            converted.content_type(),
            None,
        )
        .await
        .expect("save docx");
    assert_ne!(saved.id, original.id);

    let (meta, bytes) = env
        .storage
        .read_file_internal(&alice, original.id, None)
        .await
        .expect("read original");
    assert_eq!(meta.version, original.version, "原本の版は変わらない");
    assert_eq!(bytes, F1, "原本の中身は変わらない");
}

/// 原本を見られない人は変換できず、無いファイルと同じ答えになる（存在を漏らさない）。
#[tokio::test]
async fn stranger_cannot_tell_the_file_exists() {
    let Some(env) = setup().await else { return };
    let tenant = tenant();
    let alice = ctx_for(&format!("alice-{}", Uuid::new_v4()), &tenant);
    let original = upload(&env, &alice, &format!("{}.jtd", Uuid::new_v4()), F1).await;
    let mallory = ctx_for(&format!("mallory-{}", Uuid::new_v4()), &tenant);

    let denied = convert_jtd_file(&env.storage, &mallory, original.id, None).await;
    let missing = convert_jtd_file(&env.storage, &mallory, Uuid::new_v4(), None).await;
    let kind = |r: &Result<_, OfficeError>| match r {
        Err(OfficeError::NotFound | OfficeError::Storage(StorageError::NotFound)) => "not_found",
        Err(OfficeError::Storage(StorageError::Forbidden)) => "forbidden",
        Err(_) => "other",
        Ok(_) => "converted",
    };
    assert_ne!(kind(&denied), "converted");
    assert_ne!(kind(&denied), "other");
    assert_eq!(kind(&missing), "not_found");
}

/// `.jtd` でないファイル・一太郎として読めないファイルは変換しない。
#[tokio::test]
async fn refuses_files_that_are_not_ichitaro() {
    let Some(env) = setup().await else { return };
    let alice = ctx_for(&format!("alice-{}", Uuid::new_v4()), &tenant());
    let docx = upload(&env, &alice, &format!("{}.docx", Uuid::new_v4()), F1).await;
    let fake = upload(
        &env,
        &alice,
        &format!("{}.jtd", Uuid::new_v4()),
        b"not an ichitaro document",
    )
    .await;

    for id in [docx.id, fake.id] {
        let refused = convert_jtd_file(&env.storage, &alice, id, None).await;
        assert!(
            matches!(refused, Err(OfficeError::Invalid(_))),
            "{refused:?}"
        );
    }
}
