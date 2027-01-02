//! StorageService: テナント admin プレーン（プロビジョニング/撤去）と認可ヘルパ。
//!
//! `service.rs`（親）が持つ struct/フィールド/自由関数を `use super::*` で参照する。

// 分割した impl ブロック。親 `service.rs` の struct/フィールド/自由関数/型 import を総取りする。
#[allow(clippy::wildcard_imports)]
use super::*;
use crate::audit::AuditAction;

impl StorageService {
    /// テナント初期 admin へ org の member・admin・audit_viewer タプルを付与する（冪等・監査つき）。
    ///
    /// タプルの書き込みは「既にある」を成功として扱うので、`organization#admin` 導入前に
    /// プロビジョニングした既存テナントも、`POST /admin/tenants` を同じ内容で再実行すれば
    /// admin が付く（#553 のアップグレード手順）。
    ///
    /// admin プレーン操作のため呼び出しユーザーの `AuthContext` は無い。実行時と同じ
    /// `AuthContext::ns()` 名前空間経路を通すために合成コンテキストで識別子を組む
    /// （dev_seed と同型）。`actor` には呼び出し主体（provisioner の `azp` 等）を渡し、
    /// 監査ログからどのクライアントの操作か追えるようにする（#91 M-7）。
    pub async fn provision_tenant_admin(
        &self,
        tenant_id: &str,
        org: &str,
        admin_user_id: &str,
        actor: &str,
    ) -> Result<(), StorageError> {
        let ctx = system_ctx(tenant_id, org, actor)?;
        let subject = ctx.ns().user(admin_user_id);
        let org_obj = ctx.ns().organization(org);
        self.authz
            .write_tuple(&subject, Relation::Member, &org_obj)
            .await?;
        // 初期管理者は組織管理者（管理コンソール・#553）。admin は閲覧権に連鎖しない（PIT-65）。
        self.authz
            .write_tuple(&subject, Relation::Admin, &org_obj)
            .await?;
        // 監査閲覧者も初期管理者に付ける（#634）。audit_viewer は admin と独立なので、付けないと
        // テナントに監査ログを読める人が誰もいなくなる。追加の監査担当者は shiki-admin で付与する。
        self.authz
            .write_tuple(&subject, Relation::AuditViewer, &org_obj)
            .await?;
        self.audit
            .record(
                &ctx,
                AuditEntry {
                    action: AuditAction::TenantProvision,
                    object_type: "organization",
                    object_id: org,
                    decision: Decision::Allow,
                    trace_id: None,
                    metadata: json!({ "admin_user_id": admin_user_id }),
                },
            )
            .await?;
        Ok(())
    }

    /// バックアップ保護を確認し、呼出側の全サブシステム撤去が終わるまで保持する。
    pub async fn begin_tenant_purge(
        &self,
        tenant: &TenantId,
    ) -> Result<crate::blob_storage::TenantPurgeGuard, StorageError> {
        self.content.begin_tenant_purge(tenant).await
    }

    /// テナントの全データを撤去する（SAAS.2 テナント削除・admin プレーン）。
    ///
    /// 撤去順（fail-safe・全段冪等＝途中失敗は再実行で収束）:
    /// 1. **FGA タプル**: DB からオブジェクトを列挙（node / role / org / artifact / secret /
    ///    thread / channel。org は `org` 引数に限らずテナント配下の全 org）し、各オブジェクトの直接タプルを
    ///    一括剥奪する。**行を消す前に回収する**
    ///    （行が列挙元なので、先に消すと到達不能な孤児タプルになる）。識別子は tenant
    ///    名前空間経由なので他テナントに触れない。
    /// 2. **オブジェクトストア**: テナントに属する全 prefix（`{tenant_id}/` と
    ///    `miniapp-bundle/{tenant_id}/`）をページ列挙しバッチ削除する。
    /// 3. **DB 行**: `tenant_id` を持つ全テーブルを `information_schema` ではなく pg_catalog から
    ///    導出し、1 txn で FK 依存の子→親順に物理削除する（[`crate::tenant_scope`]）。
    ///    **audit_log は削除証跡、tenant は tombstone として保持**する。
    ///
    /// 返り値は `(剥奪タプル数, 削除オブジェクト数)`（ログ/レスポンス用の概数）。
    // テナント配下の全リソース種（node/role/org/artifact/secret＋各テーブル）を順に撤去する
    // admin 削除の単一手続きのため行数が多い。段ごとにコメントで区切っている。
    pub async fn purge_tenant(
        &self,
        tenant_id: &str,
        org: &str,
        actor: &str,
    ) -> Result<(u64, u64), StorageError> {
        let ctx = system_ctx(tenant_id, org, actor)?;
        let guard = self.begin_tenant_purge(ctx.tenant()).await?;
        self.purge_tenant_with_guard(&guard, org, actor).await
    }

    /// begin_tenant_purgeで取得したguardを保持したままstorageの撤去を行う。
    #[allow(clippy::too_many_lines)]
    #[tracing::instrument(name = "storage.purge_tenant", skip_all)]
    pub async fn purge_tenant_with_guard(
        &self,
        guard: &crate::blob_storage::TenantPurgeGuard,
        org: &str,
        actor: &str,
    ) -> Result<(u64, u64), StorageError> {
        crate::span_err::storage(
            async {
                let tenant_id = guard.tenant().as_str();
                let ctx = system_ctx(tenant_id, org, actor)?;
                let ns = ctx.ns();
                let mut tuples_deleted: u64 = 0;

                // 1a. node（file/folder）のタプル。keyset ページングで全行（ゴミ箱含む）を走査。
                let mut last_id: Option<Uuid> = None;
                loop {
                    let rows: Vec<(Uuid, String)> = sqlx::query_as(
                "SELECT id, kind FROM node WHERE tenant_id = $1 AND ($2::uuid IS NULL OR id > $2) \
                 ORDER BY id LIMIT 500",
            )
            .bind(tenant_id)
            .bind(last_id)
            .fetch_all(&self.db)
            .await?;
                    if rows.is_empty() {
                        break;
                    }
                    last_id = rows.last().map(|(id, _)| *id);
                    for (id, kind) in &rows {
                        let obj = match kind.as_str() {
                            "folder" => ns.folder(&id.to_string()),
                            _ => ns.file(&id.to_string()),
                        };
                        tuples_deleted += u64::from(self.authz.delete_object_tuples(&obj).await?);
                    }
                }
                // 1b. role のタプル（directory_role が当該テナントの role 台帳）。
                let role_ids: Vec<String> =
                    sqlx::query_scalar("SELECT role_id FROM directory_role WHERE tenant_id = $1")
                        .bind(tenant_id)
                        .fetch_all(&self.db)
                        .await?;
                for role_id in &role_ids {
                    tuples_deleted +=
                        u64::from(self.authz.delete_object_tuples(&ns.role(role_id)).await?);
                }
                // 1c. org のタプル（member / admin）。**テナント配下の全 org** を剥がす（#816）。
                //     1 テナント＝1 org とは限らない（部署ごとの org 等）。登録簿の org だけを剥がすと、
                //     残りの org のタプルが列挙元の行を失った孤児になる。org 一覧は DB の行から導出し、
                //     登録簿の org（引数）を必ず含める（行が 1 つも無くても初期 admin のタプルはある）。
                let mut orgs = crate::tenant_scope::tenant_orgs(&self.db, tenant_id).await?;
                if !orgs.iter().any(|o| o == org) {
                    orgs.push(org.to_string());
                }
                for o in &orgs {
                    tuples_deleted +=
                        u64::from(self.authz.delete_object_tuples(&ns.organization(o)).await?);
                }
                // 1d. artifact のタプル（owner/editor/viewer・workflow プリンシパル委譲含む）。
                //     artifact:<tenant>|<id> を台帳（artifact テーブル）から列挙して撤去する（SAAS.2 完全削除）。
                {
                    let mut last: Option<Uuid> = None;
                    loop {
                        let ids: Vec<Uuid> = sqlx::query_scalar(
                            "SELECT id FROM artifact WHERE tenant_id = $1 \
                     AND ($2::uuid IS NULL OR id > $2) ORDER BY id LIMIT 500",
                        )
                        .bind(tenant_id)
                        .bind(last)
                        .fetch_all(&self.db)
                        .await?;
                        if ids.is_empty() {
                            break;
                        }
                        last = ids.last().copied();
                        for id in &ids {
                            tuples_deleted += u64::from(
                                self.authz
                                    .delete_object_tuples(&ns.artifact(&id.to_string()))
                                    .await?,
                            );
                        }
                    }
                }
                // 1e. secret のタプル（owner/can_use・workflow プリンシパル委譲含む）。暗号化済み資格情報を
                //     残さないため secret:<tenant>|<id> を台帳から列挙して撤去する（SAAS.2 完全削除）。
                {
                    let mut last: Option<Uuid> = None;
                    loop {
                        let ids: Vec<Uuid> = sqlx::query_scalar(
                            "SELECT id FROM secret WHERE tenant_id = $1 \
                     AND ($2::uuid IS NULL OR id > $2) ORDER BY id LIMIT 500",
                        )
                        .bind(tenant_id)
                        .bind(last)
                        .fetch_all(&self.db)
                        .await?;
                        if ids.is_empty() {
                            break;
                        }
                        last = ids.last().copied();
                        for id in &ids {
                            tuples_deleted += u64::from(
                                self.authz
                                    .delete_object_tuples(&ns.secret(&id.to_string()))
                                    .await?,
                            );
                        }
                    }
                }

                // 1f. thread のタプル（owner／共有）。チャットは thread:<tenant>|<id> にタプルを張るが
                //     （chat/store/threads.rs・sharing.rs）、これを剥奪する経路が purge に無かった。
                //     本 PR で thread 行が撤去されるようになったため、ここで回収しないとタプルの列挙元が
                //     失われ **恒久的に残る孤児タプル**になる（fable5 レビュー）。
                {
                    let mut last: Option<Uuid> = None;
                    loop {
                        let ids: Vec<Uuid> = sqlx::query_scalar(
                            "SELECT id FROM thread WHERE tenant_id = $1 \
                     AND ($2::uuid IS NULL OR id > $2) ORDER BY id LIMIT 500",
                        )
                        .bind(tenant_id)
                        .bind(last)
                        .fetch_all(&self.db)
                        .await?;
                        if ids.is_empty() {
                            break;
                        }
                        last = ids.last().copied();
                        for id in &ids {
                            tuples_deleted += u64::from(
                                self.authz
                                    .delete_object_tuples(&ns.thread(&id.to_string()))
                                    .await?,
                            );
                        }
                    }
                }

                // 1g. channel のタプル（職員間メッセージのチャンネル・DM。admin／member／poster／org_reader／
                //     parent・design §4.14）。channel 行は 3. の汎用削除で消えるので、その前に台帳から列挙して
                //     撤去しないとタプルの列挙元が失われる。資料のチャンネル共有（file / folder の viewer に付けた
                //     channel#member）は 1a の node のタプルとして消える。
                //     channel 表は強制 RLS（テナント文脈が無いと 1 行も見えない）なので、対象テナントの文脈つきの
                //     トランザクションで読む。チャンネル・DM の作成は撤去ガードの共有ロックを取るので
                //     （messaging の作成経路）、ガードを持つ間に列挙の後から作られることはない。
                {
                    let mut last: Option<Uuid> = None;
                    loop {
                        let mut page =
                            crate::db_tenant::begin_tenant_tx(&self.db, guard.tenant()).await?;
                        // querylint: allow(scope/missing-predicate) テナント撤去は全 org のチャンネルを列挙する
                        let ids: Vec<Uuid> = sqlx::query_scalar(
                            "SELECT id FROM channel WHERE tenant_id = $1 \
                     AND ($2::uuid IS NULL OR id > $2) ORDER BY id LIMIT 500",
                        )
                        .bind(tenant_id)
                        .bind(last)
                        .fetch_all(&mut *page)
                        .await?;
                        page.commit().await?;
                        if ids.is_empty() {
                            break;
                        }
                        last = ids.last().copied();
                        for id in &ids {
                            tuples_deleted += u64::from(
                                self.authz
                                    .delete_object_tuples(&ns.channel(&id.to_string()))
                                    .await?,
                            );
                        }
                    }
                }

                // 2. オブジェクトストア: テナントに属する **全 prefix** を削除する。
                //    `{tenant_id}/` の外に置かれる種別があるので prefix を列挙する（fable5 レビュー）:
                //    ミニアプリのバンドル実体は `miniapp-bundle/{tenant_id}/{sha}`（content_address.rs）で、
                //    `{tenant_id}/` 走査では拾えず、顧客のアプリコードが撤去後も残っていた。
                //    新しいキー種別を足すときは content_address.rs とここを対で更新する。
                let mut objects_deleted: u64 = 0;
                for prefix in [
                    format!("{tenant_id}/"),
                    format!("miniapp-bundle/{tenant_id}/"),
                ] {
                    let mut continuation: Option<String> = None;
                    loop {
                        let (keys, next) = self
                            .store
                            .list_prefix(&prefix, continuation.as_deref())
                            .await?;
                        if !keys.is_empty() {
                            objects_deleted += keys.len() as u64;
                            self.store.delete_batch(&keys).await?;
                        }
                        match next {
                            Some(token) => continuation = Some(token),
                            None => break,
                        }
                    }
                }

                // 3. DB 行を 1 txn で物理削除。対象は `tenant_id` を持つ**全テーブル**を
                //    `information_schema` から導出し（FK 依存の子→親順）、保持するものだけを除く（#420）。
                //    手で列挙していた頃は 51 テーブル中 13 しか消しておらず、チャット履歴・RAG 本文・
                //    構造化データ・ワークフロー履歴が撤去後も残っていた（SAAS.2「完全削除」の未達）。
                let tables = crate::tenant_scope::tenant_scoped_tables(&self.db).await?;
                let int_tables = crate::tenant_scope::tenant_int_scoped_tables(&self.db).await?;
                let mut tx = self.db.begin().await?;
                // 強制 RLS の表（職員間メッセージなど）は、テナント文脈が無いと DELETE が 0 行になって残る。
                // 文脈を対象テナントに設定する（文脈が無ければ全行を許す表も、WHERE と同じ行だけになる）。
                crate::db_tenant::set_tenant(&mut tx, guard.tenant()).await?;
                let mut rows_deleted: u64 = 0;
                // 実際に消したテーブル数はループで数える（CodeRabbit）。`tables.len() - RETAINED.len()` は
                // 「保持対象が必ず導出集合に含まれる」前提に依存し、改名や保持対象の追加で usize が
                // アンダーフローする（debug は panic・DELETE 後 監査前なので撤去が中断する）。
                let mut tables_purged: usize = 0;
                for table in &tables {
                    if crate::tenant_scope::PURGE_RETAINED
                        .iter()
                        .any(|(retained, _)| retained == table)
                    {
                        continue;
                    }
                    tables_purged += 1;
                    rows_deleted +=
                        sqlx::query(&format!("DELETE FROM public.{table} WHERE tenant_id = $1"))
                            .bind(tenant_id)
                            .execute(&mut *tx)
                            .await?
                            .rows_affected();
                }
                // `tenant_id` を持たず内部整数キー `tenant_int` で境界を持つ表（構造化データの索引テーブル・
                // Task 15.2）も同じ Tx で消す。`tenant_placement`（保持）から tenant_int を引く。
                tables_purged += int_tables.len();
                rows_deleted +=
                    crate::tenant_scope::delete_tenant_int_rows(&mut tx, &int_tables, tenant_id)
                        .await?;
                // 撤去の監査（ハッシュチェーン連結・削除証跡）。
                audit::record_on(
                    &mut tx,
                    &ctx,
                    AuditEntry {
                        action: AuditAction::TenantPurge,
                        object_type: "organization",
                        object_id: org,
                        decision: Decision::Allow,
                        trace_id: None,
                        metadata: json!({
                            "tuples_deleted": tuples_deleted,
                            "objects_deleted": objects_deleted,
                            "roles": role_ids.len(),
                            "orgs": orgs,
                            // 撤去範囲の証跡（#420）: 何テーブル・何行消したかを削除証明として残す。
                            "tables_purged": tables_purged,
                            // 各 DELETE が**直接**消した行数。tenant_id を持たず親から ON DELETE CASCADE される
                            // 従属行は含まない（Codex P2）。#815 で generation_event / collab_update /
                            // app_function_run も tenant_id を持ち子→親順で直接消すようになり、現スキーマでは
                            // cascade だけで消える tenant 行は無い（tenant_id を持たないのは全体共有の表だけ）。
                            "rows_deleted_direct": rows_deleted,
                        }),
                    },
                    Chain::Yes,
                )
                .await?;
                tx.commit().await?;
                Ok((tuples_deleted, objects_deleted))
            }
            .await,
        )
    }

    // --- 内部ヘルパ ---

    /// 認可 check（deny は監査して Forbidden）。書込/管理系の権限判定で、即時の剥奪の反映は不要なので低レイテンシの
    /// 既定で問い合わせる。
    #[allow(clippy::too_many_arguments)] // check + 監査記録に必要なフィールド一式。
    pub(crate) async fn require(
        &self,
        ctx: &AuthContext,
        relation: Relation,
        object: &FgaObject,
        action: AuditAction,
        object_type: &str,
        object_id: &str,
        trace_id: Option<&str>,
    ) -> Result<(), StorageError> {
        self.require_with(
            ctx,
            relation,
            object,
            action,
            object_type,
            object_id,
            Consistency::MinimizeLatency,
            trace_id,
        )
        .await
    }

    /// [`Self::require`] の整合の強さを選べる版。
    #[allow(clippy::too_many_arguments)] // check + 監査記録に必要なフィールド一式。
    pub(crate) async fn require_with(
        &self,
        ctx: &AuthContext,
        relation: Relation,
        object: &FgaObject,
        action: AuditAction,
        object_type: &str,
        object_id: &str,
        consistency: Consistency,
        trace_id: Option<&str>,
    ) -> Result<(), StorageError> {
        let allowed = self
            .authz
            .check(&ctx.subject(), relation, object, consistency)
            .await?;
        if !allowed {
            self.audit
                .record(
                    ctx,
                    AuditEntry {
                        action,
                        object_type,
                        object_id,
                        decision: Decision::Deny,
                        trace_id,
                        metadata: json!({ "relation": relation.as_str() }),
                    },
                )
                .await?;
            return Err(StorageError::Forbidden);
        }
        Ok(())
    }

    /// 読取系の viewer 認可。deny は**存在を秘匿**するため `NotFound` を返す（403/404 で
    /// 私有ファイルの存在が漏れないようにする・P2-6）。deny の監査は残す。
    pub(crate) async fn require_read(
        &self,
        ctx: &AuthContext,
        object: &FgaObject,
        action: AuditAction,
        object_type: &str,
        object_id: &str,
        trace_id: Option<&str>,
    ) -> Result<(), StorageError> {
        self.require_read_annotated(
            ctx,
            object,
            action,
            object_type,
            object_id,
            trace_id,
            &serde_json::Map::new(),
        )
        .await
    }

    /// [`Self::require_read`] に、deny の監査 metadata へ書き足す値（会話・回答の ID など・#829）を添える。
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn require_read_annotated(
        &self,
        ctx: &AuthContext,
        object: &FgaObject,
        action: AuditAction,
        object_type: &str,
        object_id: &str,
        trace_id: Option<&str>,
        annotations: &serde_json::Map<String, serde_json::Value>,
    ) -> Result<(), StorageError> {
        // 読取認可。共有解除の即時反映（PIT-11）が要るため強整合で問い合わせる。
        let allowed = self
            .authz
            .check(
                &ctx.subject(),
                Relation::Viewer,
                object,
                Consistency::HigherConsistency,
            )
            .await?;
        if !allowed {
            self.audit
                .record(
                    ctx,
                    AuditEntry {
                        action,
                        object_type,
                        object_id,
                        decision: Decision::Deny,
                        trace_id,
                        metadata: annotated(
                            json!({ "relation": Relation::Viewer.as_str() }),
                            annotations,
                        ),
                    },
                )
                .await?;
            return Err(StorageError::NotFound);
        }
        Ok(())
    }
}

/// 監査の metadata（オブジェクト）に `annotations` を書き足す。
fn annotated(
    mut metadata: serde_json::Value,
    annotations: &serde_json::Map<String, serde_json::Value>,
) -> serde_json::Value {
    if let Some(obj) = metadata.as_object_mut() {
        obj.extend(annotations.clone());
    }
    metadata
}
