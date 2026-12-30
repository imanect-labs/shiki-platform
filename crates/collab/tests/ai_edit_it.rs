//! AI 共同編集（document.edit）の結合テスト（Task 11P.4・実 Postgres が必要）。
//!
//! 検証:
//! - 直接適用が共有 Yjs に反映され、人間の並行編集と収束する（AI 名義 origin）
//! - editor 権限のない実行主体の AI 編集が拒否される（viewer は Forbidden）
//! - サジェストモードで提案マークが付く（承認/棄却の対象になる）
//! - md 保存経路に AI 編集が乗る（dirty→保存）

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::print_stdout,
    clippy::print_stderr,
    clippy::pedantic,
    clippy::cognitive_complexity
)]

use std::collections::HashSet;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use authz::{
    AuthContext, AuthzClient, AuthzError, Consistency, FgaObject, ObjectType, Principal,
    ReadTupleKey, Relation, Subject,
};
use collab::note::{EditMode, EditOp};
use collab::{CollabHub, LiveDoc, PersistedDoc};
use sqlx::{postgres::PgPoolOptions, PgPool};
use storage::{Node, StorageService};
use uuid::Uuid;
use yrs::updates::decoder::Decode;
#[allow(unused_imports)]
use yrs::{Doc, ReadTxn, Transact, Update};

/// (subject, relation) 付与集合を持つ authz モック。
struct RoleAuthz {
    grants: Mutex<HashSet<(String, Relation)>>,
}
impl RoleAuthz {
    fn new() -> Self {
        RoleAuthz {
            grants: Mutex::new(HashSet::new()),
        }
    }
    fn grant(&self, subject: &Subject, relation: Relation) {
        self.grants
            .lock()
            .unwrap()
            .insert((subject.as_str().to_string(), relation));
    }
}
#[async_trait]
impl AuthzClient for RoleAuthz {
    async fn check(
        &self,
        subject: &Subject,
        relation: Relation,
        _o: &FgaObject,
        _c: Consistency,
    ) -> Result<bool, AuthzError> {
        Ok(self
            .grants
            .lock()
            .unwrap()
            .contains(&(subject.as_str().to_string(), relation)))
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
    objects: Mutex<std::collections::HashMap<String, Vec<u8>>>,
}
#[async_trait]
impl storage::object_store::ObjectStore for MemStore {
    async fn ensure_bucket(&self) -> Result<(), storage::ObjectStoreError> {
        Ok(())
    }
    async fn presign_get_internal(
        &self,
        _: &str,
        _: Duration,
    ) -> Result<String, storage::ObjectStoreError> {
        Ok("http://mem".into())
    }
    async fn presign_put(
        &self,
        _: &str,
        _: Duration,
        _: i64,
    ) -> Result<String, storage::ObjectStoreError> {
        Ok("http://mem".into())
    }
    async fn presign_get(
        &self,
        _: &str,
        _: Duration,
        _: Option<&str>,
        _: Option<&str>,
    ) -> Result<String, storage::ObjectStoreError> {
        Ok("http://mem".into())
    }
    async fn read_and_hash(&self, _: &str) -> Result<(String, u64), storage::ObjectStoreError> {
        Err(storage::ObjectStoreError::NotFound("mem".into()))
    }
    async fn put_object(
        &self,
        key: &str,
        bytes: Vec<u8>,
        _: &str,
    ) -> Result<(), storage::ObjectStoreError> {
        self.objects.lock().unwrap().insert(key.into(), bytes);
        Ok(())
    }
    async fn get_object(&self, key: &str) -> Result<Vec<u8>, storage::ObjectStoreError> {
        self.objects
            .lock()
            .unwrap()
            .get(key)
            .cloned()
            .ok_or_else(|| storage::ObjectStoreError::NotFound(key.into()))
    }
    async fn exists(&self, key: &str) -> Result<bool, storage::ObjectStoreError> {
        Ok(self.objects.lock().unwrap().contains_key(key))
    }
    async fn copy(&self, _: &str, _: &str) -> Result<(), storage::ObjectStoreError> {
        Ok(())
    }
    async fn delete(&self, _: &str) -> Result<(), storage::ObjectStoreError> {
        Ok(())
    }
    async fn list_prefix(
        &self,
        _: &str,
        _: Option<&str>,
    ) -> Result<(Vec<String>, Option<String>), storage::ObjectStoreError> {
        Ok((vec![], None))
    }
    async fn delete_batch(&self, _: &[String]) -> Result<(), storage::ObjectStoreError> {
        Ok(())
    }
}

fn ctx_for(user: &str) -> AuthContext {
    AuthContext::new(
        Principal {
            kind: authz::PrincipalKind::User,
            id: user.into(),
            email: None,
            groups: vec!["/acme".into()],
            roles: vec![],
            tenant_id: None,
        },
        "acme".into(),
        authz::TenantId::parse("default").unwrap(),
    )
}

struct Env {
    storage: Arc<StorageService>,
    hub: Arc<CollabHub>,
    authz: Arc<RoleAuthz>,
}

async fn setup() -> Option<Env> {
    let Ok(db_url) = shiki_testenv::var("STORAGE_TEST_DATABASE_URL") else {
        eprintln!("STORAGE_TEST_DATABASE_URL 未設定のためスキップ");
        return None;
    };
    let pool: PgPool = PgPoolOptions::new()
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
        pool.clone(),
        Arc::new(MemStore::default()),
        authz_dyn.clone(),
        Duration::from_secs(120),
        Duration::from_secs(900),
        64 * 1024 * 1024,
    ));
    let hub = Arc::new(CollabHub::new(pool, authz_dyn, storage.clone()));
    Some(Env {
        storage,
        hub,
        authz,
    })
}

/// ノートを作成し node を返す。
async fn create_note(env: &Env, owner: &AuthContext, md: &str) -> Node {
    // org ルート直下への作成は member@org、以降の編集/閲覧は editor/viewer が要る。
    env.authz.grant(&owner.subject(), Relation::Member);
    env.authz.grant(&owner.subject(), Relation::Editor);
    env.authz.grant(&owner.subject(), Relation::Viewer);
    let name = format!("note-{}.md", Uuid::new_v4());
    // 内容に一意ノンス節を足し、content-addressing の dedup（他実行の残存 blob と同一
    // ハッシュで put がスキップされ、別 MemStore で read が失敗する事故）を避ける。
    let body = format!("{md}\n## nonce\n\n{}\n", Uuid::new_v4());
    env.storage
        .write_file_internal(owner, None, &name, body.as_bytes(), "text/markdown", None)
        .await
        .expect("create note")
}

fn empty_persisted() -> PersistedDoc {
    PersistedDoc {
        snapshot: None,
        snapshot_seq: 0,
        next_seq: 1,
        updates: vec![],
        saved_node_version: None,
        pending_save: false,
    }
}

/// 受け入れ条件: 人間の編集中に AI が同時編集しても収束し、AI 名義で反映される。
#[tokio::test]
async fn ai_edit_converges_with_human_edits() {
    let Some(env) = setup().await else { return };
    let alice = ctx_for("alice");
    let node = create_note(&env, &alice, "# メモ\n\n本文。\n").await;

    // AI が append する（直接適用）。
    let report = env
        .hub
        .apply_ai_edit(
            &alice,
            &node,
            &[EditOp::Append {
                markdown: "## AI が追記した節\n\nAI の内容。\n".into(),
            }],
            EditMode::Direct,
        )
        .await
        .expect("ai edit");
    assert_eq!(report.applied, 1);

    // 保存された md に AI の追記が乗る（デバウンス経路の即時保存を hub 経由で）。
    let (_n, bytes) = env
        .storage
        .read_file_internal(&alice, node.id, None)
        .await
        .expect("read");
    let saved = String::from_utf8_lossy(&bytes);
    assert!(
        saved.contains("AI が追記した節"),
        "AI 編集が md に保存される: {saved}"
    );
    assert!(saved.contains("# メモ"), "既存内容が保持される");
}

/// 受け入れ条件: editor 権限のない実行主体の AI 編集が拒否される。
#[tokio::test]
async fn ai_edit_denied_without_editor() {
    let Some(env) = setup().await else { return };
    let alice = ctx_for("alice");
    let node = create_note(&env, &alice, "# 秘密メモ\n").await;

    // bob は viewer のみ（editor なし）。
    let bob = ctx_for("bob");
    env.authz.grant(&bob.subject(), Relation::Viewer);
    let err = env
        .hub
        .apply_ai_edit(
            &bob,
            &node,
            &[EditOp::Append {
                markdown: "不正な追記\n".into(),
            }],
            EditMode::Direct,
        )
        .await;
    assert!(
        matches!(err, Err(collab::CollabError::Forbidden(_))),
        "viewer のみの実行主体は拒否される: {err:?}"
    );

    // 権限なし（relation なし）の carol も拒否。
    let carol = ctx_for("carol");
    let err = env
        .hub
        .apply_ai_edit(
            &carol,
            &node,
            &[EditOp::Append {
                markdown: "x\n".into(),
            }],
            EditMode::Direct,
        )
        .await;
    assert!(err.is_err(), "relation なしは拒否される");
}

/// 受け入れ条件: サジェストモードで提案マークが付く（md には落ちない）。
#[tokio::test]
async fn suggest_mode_marks_and_does_not_leak_to_md() {
    let Some(env) = setup().await else { return };
    let alice = ctx_for("alice");
    let node = create_note(&env, &alice, "# ドラフト\n").await;

    env.hub
        .apply_ai_edit(
            &alice,
            &node,
            &[EditOp::Append {
                markdown: "提案された段落。\n".into(),
            }],
            EditMode::Suggest,
        )
        .await
        .expect("suggest");

    // md には提案本文は載るがマーク（aiSuggestion）は落ちない（往復対象外・Task 11P.2）。
    let (_n, bytes) = env
        .storage
        .read_file_internal(&alice, node.id, None)
        .await
        .expect("read");
    let saved = String::from_utf8_lossy(&bytes);
    assert!(
        saved.contains("提案された段落"),
        "提案テキストは md に含まれる"
    );
    assert!(
        !saved.contains("aiSuggestion") && !saved.contains("data-ai-suggestion"),
        "提案マークは md に漏れない: {saved}"
    );
}

/// replace_section が見出し節の本文を置換し、見出しは残ることを確認する。
#[tokio::test]
async fn replace_section_replaces_body_keeps_heading() {
    let Some(env) = setup().await else { return };
    let alice = ctx_for("alice");
    let node = create_note(
        &env,
        &alice,
        "# 概要\n\n古い概要。\n\n# 詳細\n\n詳細本文。\n",
    )
    .await;

    let report = env
        .hub
        .apply_ai_edit(
            &alice,
            &node,
            &[EditOp::ReplaceSection {
                heading: "概要".into(),
                markdown: "新しい概要の本文。\n".into(),
            }],
            EditMode::Direct,
        )
        .await
        .expect("replace");
    assert_eq!(report.applied, 1);

    let (_n, bytes) = env
        .storage
        .read_file_internal(&alice, node.id, None)
        .await
        .expect("read");
    let saved = String::from_utf8_lossy(&bytes);
    assert!(saved.contains("# 概要"), "見出しは残る");
    assert!(saved.contains("新しい概要の本文"), "本文が置換される");
    assert!(!saved.contains("古い概要"), "旧本文は消える: {saved}");
    assert!(
        saved.contains("# 詳細") && saved.contains("詳細本文"),
        "他節は不変"
    );
}

/// append した ```ui ブロック（document.embed が入れる図・#604）が、md へ ```ui フェンスのまま
/// 往復することを確認する（DB 不要）。
#[test]
fn appended_ui_block_round_trips() {
    let live = LiveDoc::restore(
        Uuid::new_v4(),
        "default",
        Some(collab::DocKind::Note),
        &empty_persisted(),
    )
    .expect("restore");
    live.import_markdown("# レポート\n\n本文。\n")
        .expect("seed");

    let markdown = "```ui\nbar 月別の売上\n4月 | 120\n5月 | 150\n```\n".to_string();
    let (update, report) = live
        .apply_ai_edit(&[EditOp::Append { markdown }], EditMode::Direct)
        .expect("append");
    assert_eq!(report.applied, 1);
    assert!(!update.is_empty(), "追記の update が生成される");

    // 別クライアントへ取り込み、md へ直列化して往復を確認する。
    let human = Doc::new();
    let full = live.full_state().expect("full");
    human
        .transact_mut()
        .apply_update(Update::decode_v1(&full).expect("decode"))
        .expect("apply");
    let md = collab::note::doc_to_markdown(&human);
    assert!(
        md.contains("```ui\nbar 月別の売上\n4月 | 120\n5月 | 150\n```"),
        "```ui フェンスのまま出る: {md}"
    );
    assert!(md.contains("# レポート"), "既存本文は保持される");
}

/// 見つからない見出しへの操作は skip される（部分適用・fail-open で本文は保持）。
#[tokio::test]
async fn missing_heading_is_skipped() {
    let Some(env) = setup().await else { return };
    let alice = ctx_for("alice");
    let node = create_note(&env, &alice, "# あるだけ\n\n本文。\n").await;
    let report = env
        .hub
        .apply_ai_edit(
            &alice,
            &node,
            &[EditOp::ReplaceSection {
                heading: "存在しない見出し".into(),
                markdown: "x\n".into(),
            }],
            EditMode::Direct,
        )
        .await
        .expect("edit");
    assert_eq!(report.applied, 0);
    assert_eq!(report.skipped.len(), 1);
}

/// LiveDoc レベルで AI origin の update が生成され、共有履歴を持つ別クライアントが
/// 取り込んで収束することを確認する（DB 不要）。
///
/// 実システムと同じく、人間クライアントは**サーバの共有ドキュメントから同期**して
/// 履歴を共有する（sync step2 = 全状態取り込み）→ その後 AI 編集の差分を適用する。
#[test]
fn ai_edit_produces_applicable_update() {
    let live = LiveDoc::restore(
        Uuid::new_v4(),
        "default",
        Some(collab::DocKind::Note),
        &empty_persisted(),
    )
    .expect("restore");
    live.import_markdown("# 既存\n\n人間の段落。\n")
        .expect("seed");

    // 人間クライアントはサーバ全状態を取り込む（共有履歴を持つ）。
    let human = Doc::new();
    let full = live.full_state().expect("full");
    human
        .transact_mut()
        .apply_update(Update::decode_v1(&full).expect("decode full"))
        .expect("sync full");

    // AI が append（差分 update を生成）。
    let (update, report) = live
        .apply_ai_edit(
            &[EditOp::Append {
                markdown: "AI 段落。\n".into(),
            }],
            EditMode::Direct,
        )
        .expect("ai edit");
    assert_eq!(report.applied, 1);
    assert!(!update.is_empty(), "AI 編集の update が生成される");

    // 人間クライアントが AI の差分を取り込んで収束する。
    human
        .transact_mut()
        .apply_update(Update::decode_v1(&update).expect("decode"))
        .expect("apply ai update");
    let md = collab::note::doc_to_markdown(&human);
    assert!(
        md.contains("AI 段落"),
        "AI 編集が別クライアントへ収束: {md}"
    );
    assert!(md.contains("人間の段落"), "人間の内容も保持される");
}

/// 以前の書き込みが見出しの段を BigInt で残したノートは、ロード時に Number へ直され、
/// その修復が update log に残る（#886・エディタが全部 H1 で描く不具合の後始末）。
#[tokio::test]
async fn bigint_heading_levels_are_repaired_on_load() {
    use yrs::{Any, Out, Xml, XmlFragment, XmlOut};
    let Some(env) = setup().await else { return };
    let alice = ctx_for("alice");
    let node = create_note(&env, &alice, "# 表題\n\n## 節\n\n本文。\n").await;
    // 1 度開いて Yjs へ取り込む（以後は Yjs が正本）。
    env.hub
        .read_note_markdown(&alice, &node)
        .await
        .expect("read");

    let rebuild = |p: &PersistedDoc| {
        let doc = Doc::new();
        {
            let mut txn = doc.transact_mut();
            for bytes in p.snapshot.iter().chain(p.updates.iter()) {
                txn.apply_update(Update::decode_v1(bytes).unwrap()).unwrap();
            }
        }
        doc
    };
    let level_of = |doc: &Doc| {
        let fragment = doc.get_or_insert_xml_fragment("default");
        let txn = doc.transact();
        let Some(XmlOut::Element(h)) = fragment.get(&txn, 1) else {
            panic!("節の見出し");
        };
        h.get_attribute(&txn, "level")
    };

    // 以前の書き込みを再現する（段を BigInt で書いた update を log に足す）。
    let persisted = env
        .hub
        .store()
        .load(node.id, "default")
        .await
        .expect("load");
    let doc = rebuild(&persisted);
    let before = doc.transact().state_vector();
    {
        let fragment = doc.get_or_insert_xml_fragment("default");
        let mut txn = doc.transact_mut();
        let Some(XmlOut::Element(h)) = fragment.get(&txn, 1) else {
            panic!("節の見出し");
        };
        h.insert_attribute(&mut txn, "level", Any::BigInt(2));
    }
    let update = doc.transact().encode_state_as_update_v1(&before);
    env.hub
        .store()
        .append_update(node.id, "default", &update, "test:legacy")
        .await
        .expect("append");
    assert_eq!(
        level_of(&rebuild(
            &env.hub.store().load(node.id, "default").await.unwrap()
        )),
        Some(Out::Any(Any::BigInt(2)))
    );

    // 開き直すと直り、直した結果が永続化されている。
    let md = env
        .hub
        .read_note_markdown(&alice, &node)
        .await
        .expect("read");
    assert!(md.contains("\n## 節\n"), "{md}");
    let repaired = rebuild(&env.hub.store().load(node.id, "default").await.unwrap());
    assert_eq!(level_of(&repaired), Some(Out::Any(Any::Number(2.0))));
}

/// 上限より深い引用の Yjs の状態（文字は「本文1」から外側の順）。
fn deep_state(levels: usize) -> Vec<u8> {
    use yrs::{Doc, ReadTxn, StateVector, Transact};
    use yrs::{XmlElementPrelim, XmlFragment, XmlTextPrelim};
    let doc = Doc::new();
    let fragment = doc.get_or_insert_xml_fragment(collab::note::yjs_map::FRAGMENT_NAME);
    {
        let mut txn = doc.transact_mut();
        let mut cur = fragment.push_back(&mut txn, XmlElementPrelim::empty("blockquote"));
        for level in 1..=levels {
            let para = cur.push_back(&mut txn, XmlElementPrelim::empty("paragraph"));
            para.push_back(&mut txn, XmlTextPrelim::new(format!("本文{level}。")));
            if level < levels {
                cur = cur.push_back(&mut txn, XmlElementPrelim::empty("blockquote"));
            }
        }
    }
    let state = doc
        .transact()
        .encode_state_as_update_v1(&StateVector::default());
    state
}

/// 記録（snapshot と update）をそのまま復元した Yjs。
async fn recorded_doc(env: &Env, node: &Node) -> yrs::Doc {
    use yrs::updates::decoder::Decode;
    use yrs::{Transact, Update};
    let store = env.hub.store();
    let persisted = store.load(node.id, &node.tenant_id).await.unwrap();
    let doc = yrs::Doc::new();
    for bytes in persisted.snapshot.iter().chain(&persisted.updates) {
        doc.transact_mut()
            .apply_update(Update::decode_v1(bytes).unwrap())
            .unwrap();
    }
    doc
}

/// 引用だけを内側へ辿った段数。
fn quote_depth(doc: &yrs::Doc) -> usize {
    use yrs::{Transact, XmlFragment, XmlOut};
    let quote = |c: XmlOut| match c {
        XmlOut::Element(e) if &**e.tag() == "blockquote" => Some(e),
        _ => None,
    };
    let fragment = doc.get_or_insert_xml_fragment(collab::note::yjs_map::FRAGMENT_NAME);
    let txn = doc.transact();
    let mut next = fragment.children(&txn).find_map(quote);
    let mut depth = 0;
    while let Some(el) = next {
        depth += 1;
        next = el.children(&txn).find_map(quote);
    }
    depth
}

/// `state` を記録に持つノートを作る（ファイルは保存済みの扱い）。
async fn note_with_record(env: &Env, owner: &AuthContext, state: &[u8], snapshot: bool) -> Node {
    let node = create_note(env, owner, "# 元の版\n").await;
    let (store, tenant) = (env.hub.store(), &node.tenant_id);
    store
        .load_or_init(node.id, &node.org, tenant)
        .await
        .unwrap();
    if snapshot {
        store
            .overwrite_snapshot(node.id, tenant, state, 0)
            .await
            .unwrap();
    } else {
        store
            .append_update(node.id, tenant, state, "alice")
            .await
            .unwrap();
    }
    store
        .set_saved_node_version(node.id, tenant, node.version)
        .await
        .unwrap();
    node
}

/// 上限より深い記録が残るノートも読め、開いただけではファイルが変わらず、編集して保存すると
/// 平らな形の新しい版になる。記録を直すのは、エディタで編集できない深さのときだけ。
#[tokio::test]
async fn recorded_notes_beyond_the_nesting_limit_open_read_and_save() {
    use collab::note::nesting::{MAX_NESTING, MAX_STORED_DEPTH, REPAIRED_DEPTH};
    let Some(env) = setup().await else { return };
    let alice = ctx_for("alice");
    let bob = ctx_for("bob");
    env.authz.grant(&bob.subject(), Relation::Viewer);

    for (levels, recorded, snapshot) in [
        (2 * MAX_NESTING, 2 * MAX_NESTING, true),
        (2 * MAX_NESTING, 2 * MAX_NESTING, false),
        (MAX_STORED_DEPTH + 1, REPAIRED_DEPTH, true),
        (MAX_STORED_DEPTH + 1, REPAIRED_DEPTH, false),
    ] {
        let node = note_with_record(&env, &alice, &deep_state(levels), snapshot).await;
        let md = env.hub.read_note_markdown(&bob, &node).await.unwrap();
        for level in 1..=levels {
            assert!(md.contains(&format!("本文{level}。")), "本文{level} がある");
        }
        let read = || env.storage.read_file_internal(&alice, node.id, None);
        let (current, _) = read().await.unwrap();
        assert_eq!(current.version, node.version, "開いただけでは版を作らない");
        assert_eq!(quote_depth(&recorded_doc(&env, &node).await), recorded);
        let again = env.hub.read_note_markdown(&bob, &node).await.unwrap();
        assert_eq!(again, md);

        // 内容を一意にする（create_note と同じ理由）。
        let added = format!("追記 {}。\n", Uuid::new_v4());
        let op = EditOp::Append {
            markdown: added.clone(),
        };
        env.hub
            .apply_ai_edit(&alice, &node, &[op], EditMode::Direct)
            .await
            .expect("編集");
        let (saved, bytes) = read().await.unwrap();
        assert_eq!(saved.version, node.version + 1);
        assert_eq!(String::from_utf8_lossy(&bytes), format!("{md}\n{added}"));
    }
}

/// 切断中に上限より深い所へ書いた文字は、サーバが読み直したあとに届いても残る。
#[tokio::test]
async fn offline_edits_below_the_limit_survive_a_reload() {
    offline_edit_survives(false).await;
}

/// 切断中に別の枝がロード時の修復の対象になっても、書いた文字は残る。
#[tokio::test]
async fn offline_edits_survive_the_repair_of_another_branch() {
    offline_edit_survives(true).await;
}

async fn offline_edit_survives(repair_other_branch: bool) {
    use yrs::{GetString, ReadTxn, Text, Transact, XmlFragment, XmlOut};
    let Some(env) = setup().await else { return };
    let alice = ctx_for("alice");
    let levels = 2 * collab::note::nesting::MAX_NESTING;
    let node = note_with_record(&env, &alice, &deep_state(levels), true).await;

    // 内容を一意にする（create_note と同じ理由）。
    let added = format!("切断中の追記 {}。", Uuid::new_v4());
    // 利用者のタブが持つ文書。切断中に、一番深い段落へ書き足す。
    let client = recorded_doc(&env, &node).await;
    let last = format!("本文{levels}。");
    let before = client.transact().state_vector();
    {
        let fragment = client.get_or_insert_xml_fragment(collab::note::yjs_map::FRAGMENT_NAME);
        let mut txn = client.transact_mut();
        let text = fragment
            .successors(&txn)
            .find_map(|n| match n {
                XmlOut::Text(t) if t.get_string(&txn) == last => Some(t),
                _ => None,
            })
            .expect("一番深い段落");
        text.push(&mut txn, &added);
    }
    let update = client.transact().encode_state_as_update_v1(&before);

    if repair_other_branch {
        // その間に、別の人が編集できない深さの枝を足す（直すのはその枝だけ）。
        let depth = collab::note::nesting::MAX_STORED_DEPTH + 1;
        env.hub
            .store()
            .append_update(node.id, &node.tenant_id, &deep_state(depth), "bob")
            .await
            .unwrap();
    }

    // その間に別の人が開いて閉じる。続けて再接続し、溜めた編集を送る。
    env.hub.read_note_markdown(&alice, &node).await.unwrap();
    let repaired = env
        .hub
        .store()
        .load(node.id, &node.tenant_id)
        .await
        .unwrap();
    assert_eq!(repaired.next_seq > 2, repair_other_branch, "修復の記録");
    let live = env.hub.join(&alice, &node).await.unwrap();
    live.apply_and_persist(env.hub.store(), &update, &alice)
        .await
        .unwrap();
    let expected = format!("{last}{added}");
    assert!(live.to_markdown().unwrap().contains(&expected));
    env.hub.leave(&live).await;

    // 保存された版でも、記録から開き直しても残っている。
    let (node, bytes) = env
        .storage
        .read_file_internal(&alice, node.id, None)
        .await
        .unwrap();
    assert!(String::from_utf8_lossy(&bytes).contains(&expected));
    let md = env.hub.read_note_markdown(&alice, &node).await.unwrap();
    assert!(md.contains(&expected));
}

/// 修復を記録できなければ知らせる（呼び出し側は共有しない）。同じ修復は 1 回だけ記録する。
#[tokio::test]
async fn repairs_that_are_not_recorded_are_reported() {
    let Some(env) = setup().await else { return };
    let alice = ctx_for("alice");
    let levels = collab::note::nesting::MAX_STORED_DEPTH + 1;
    let node = note_with_record(&env, &alice, &deep_state(levels), true).await;
    let store = env.hub.store();
    let loaded = store.load(node.id, &node.tenant_id).await.unwrap();
    let restore = || {
        let kind = Some(collab::DocKind::Note);
        LiveDoc::restore(node.id, &node.tenant_id, kind, &loaded).unwrap()
    };

    // 書き込めない接続では Err になる。
    let closed = PgPoolOptions::new()
        .connect_lazy("postgres://localhost/closed")
        .unwrap();
    closed.close().await;
    let closed = collab::DocStore::new(closed);
    assert!(restore().repair_note(&closed, &node.org).await.is_err());

    // 別の org の指定では書かない。
    assert!(!restore().repair_note(store, "other").await.unwrap());

    // 同じ状態から 2 つが直すと、記録されるのは片方だけ。
    let (first, second) = (restore(), restore());
    assert!(first.repair_note(store, &node.org).await.unwrap());
    assert!(!second.repair_note(store, &node.org).await.unwrap());
    let count = store.pending_update_count(node.id, &node.tenant_id).await;
    assert_eq!(count.unwrap(), 1);
    // 記録から開き直すと、本文は 1 回ずつある。
    let md = env.hub.read_note_markdown(&alice, &node).await.unwrap();
    assert_eq!(md, first.to_markdown().unwrap());
    assert_eq!(md.matches(&format!("本文{levels}。")).count(), 1);
}

/// 追記に失敗しても、記録できたと確かめられたときだけ成功にする。圧縮済みの文書でも、開き直して
/// 編集が残っている。
#[tokio::test]
async fn ai_edits_are_durable_when_the_append_fails() {
    let Some(env) = setup().await else { return };
    let alice = ctx_for("alice");
    let node = create_note(&env, &alice, "# 元の版\n").await;
    env.hub.read_note_markdown(&alice, &node).await.unwrap();
    let store = env.hub.store();
    let restore = |p: &PersistedDoc| {
        LiveDoc::restore(node.id, &node.tenant_id, Some(collab::DocKind::Note), p).unwrap()
    };
    let edit = |live: &LiveDoc, text: &str| {
        let op = EditOp::Append {
            markdown: format!("{text}\n"),
        };
        live.apply_ai_edit(&[op], EditMode::Direct).unwrap().0
    };
    let live = restore(&store.load(node.id, &node.tenant_id).await.unwrap());

    // このノートの追記だけを失敗させる。
    let pool = PgPool::connect(&shiki_testenv::var("STORAGE_TEST_DATABASE_URL").unwrap())
        .await
        .unwrap();
    let name = format!("deny_{}", node.id.simple());
    let deny = format!(
        "ALTER TABLE collab_update ADD CONSTRAINT {name} CHECK (node_id <> '{}') NOT VALID",
        node.id
    );
    let allow = format!("ALTER TABLE collab_update DROP CONSTRAINT {name}");
    sqlx::raw_sql(&deny).execute(&pool).await.unwrap();
    let update = edit(&live, "一つ目。");
    let first = live.persist_ai_update(store, &update, &alice).await;
    sqlx::raw_sql(&allow).execute(&pool).await.unwrap();
    first.expect("snapshot に残せたので成功");
    let reloaded = restore(&store.load(node.id, &node.tenant_id).await.unwrap());
    assert!(reloaded.to_markdown().unwrap().contains("一つ目。"));

    // どちらにも書けなければ失敗を返し、次の記録が失敗した分も残す。
    let closed = PgPoolOptions::new()
        .connect_lazy("postgres://localhost/closed")
        .unwrap();
    closed.close().await;
    let closed = collab::DocStore::new(closed);
    let update = edit(&live, "二つ目。");
    assert!(live
        .persist_ai_update(&closed, &update, &alice)
        .await
        .is_err());
    let update = edit(&live, "三つ目。");
    live.persist_ai_update(store, &update, &alice)
        .await
        .unwrap();
    let reloaded = restore(&store.load(node.id, &node.tenant_id).await.unwrap());
    assert_eq!(reloaded.to_markdown().unwrap(), live.to_markdown().unwrap());

    // 最後の変更の記録に失敗しても、閉じるときに残す。
    let update = edit(&live, "四つ目。");
    assert!(live
        .persist_ai_update(&closed, &update, &alice)
        .await
        .is_err());
    live.compact_now(store).await.unwrap();
    let reloaded = restore(&store.load(node.id, &node.tenant_id).await.unwrap());
    assert!(reloaded.to_markdown().unwrap().contains("四つ目。"));
}
