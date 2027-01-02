//! StorageService: サーバ内バイト直書き/読み戻し（Task 4.12 Stage A・HTTP 非公開）。
//!
//! サンドボックス成果物の保存など「サーバが既にバイトを所持している」経路のための内部 API。
//! 呼び出しは shiki-server 内のツール（発話ユーザーの `AuthContext`）に限り、HTTP には公開しない。
//! presigned 経路（declare→finalize）と同一の不変条件を保つ:
//! - 認可（配置先 editor@folder / member@org、読み取りは viewer@file）を必ず通す。
//! - content-addressing（sha256 キー・blob dedup・refcount＝node_version 行数）。
//! - 監査・書込イベント（RAG 増分索引トリガ）を同一 txn で原子的に記録する。
//! - FGA tuple は commit 前に書き、失敗時は revoke して DB/FGA の不整合を残さない（区間は別のタスクで
//!   最後まで走る・[`crate::tuple_commit`]）。
//!
//! `service.rs`（親）が持つ struct/フィールド/自由関数を `use super::*` で参照する。

// 分割した impl ブロック。親 `service.rs` の struct/フィールド/自由関数/型 import を総取りする。
#[allow(clippy::wildcard_imports)]
use super::*;
use crate::audit::AuditAction;

use super::upload::{lock_parent_for_create, BlobBody};
use crate::content_address::sha256_hex;
use crate::destination::SaveDestination;
use crate::naming::{numbered_name, OnNameTaken};
use crate::tuple_commit::{commit_tx_with_tuples, node_creation_tuples};
use serde_json::Value;
use sqlx::Connection as _;

/// 内部書込の結果（冪等版が dedup を区別するため）。
enum WriteCoreOut {
    // Node は大きいので Box 化してバリアント間サイズ差を抑える。
    Written(Box<Node>),
    Deduped(Value),
}

/// 書込結果の要約（effect_journal / 次ノードへ渡す・**本文は含めない**）。
fn write_summary(node: &Node) -> Value {
    json!({
        "id": node.id.to_string(),
        "name": node.name,
        "version": node.version,
        "sha256": node.blob_sha256,
        "size": node.size_bytes,
    })
}

impl StorageService {
    /// 確定済みの内部書込を復元する。現在そのファイルを読める主体にだけ結果を返す。
    /// コピー元や保存先の可変状態には依存せず、テナントと操作digestを照合する。
    pub async fn replay_internal_file_write(
        &self,
        ctx: &AuthContext,
        key: &str,
        digest: &str,
        trace_id: Option<&str>,
    ) -> Result<Option<Node>, StorageError> {
        let mut tx = crate::db_tenant::begin_tenant_tx(&self.db, ctx.tenant()).await?;
        let receipt: Option<(String, Option<Value>)> = sqlx::query_as(
            "SELECT op_digest, result_summary FROM effect_journal WHERE tenant_id = $1 AND idempotency_key = $2",
        )
        .bind(ctx.tenant_id())
        .bind(key)
        .fetch_optional(&mut *tx)
        .await?;
        tx.commit().await?;
        let Some((saved_digest, summary)) = receipt else {
            return Ok(None);
        };
        if saved_digest != digest {
            return Err(StorageError::Conflict);
        }
        let file_id = summary
            .as_ref()
            .and_then(|s| s.get("id"))
            .and_then(Value::as_str)
            .and_then(|id| Uuid::parse_str(id).ok())
            .ok_or_else(|| StorageError::Integrity("内部書込の確定結果が不正です".into()))?;
        let node = self.get_metadata(ctx, file_id, trace_id).await?;
        if node.kind != NodeKind::File {
            return Err(StorageError::NotFound);
        }
        Ok(Some(node))
    }

    /// バイト列を新規ファイルとして保存する（内部書き込み・presigned 経路と同一不変条件）。
    ///
    /// finalize の新規作成経路（`finalize.rs`）を「バイトを既に所持している」前提で写した実装。
    /// staging/incoming を経ず、sha256 をメモリ上で計算して content-addressed に直接昇格する
    /// （バイト所持＝所持証明そのものなので、宣言ハッシュ照合は不要）。公開 API。
    #[tracing::instrument(
        name = "storage.write_file",
        skip_all,
        fields(tenant_id = ctx.tenant_id(), node_kind = "file", bytes = bytes.len()),
    )]
    pub async fn write_file_internal(
        &self,
        ctx: &AuthContext,
        destination: impl Into<SaveDestination>,
        name: &str,
        bytes: &[u8],
        content_type: &str,
        trace_id: Option<&str>,
    ) -> Result<Node, StorageError> {
        crate::span_err::storage(
            async {
                self.write_file_named(
                    ctx,
                    destination,
                    name,
                    bytes,
                    content_type,
                    OnNameTaken::Fail,
                    trace_id,
                )
                .await
            }
            .await,
        )
    }

    /// 同名衝突時に ` (2)` `(3)` … を付けて保存する新規作成（Drive 風・上限あり・#381）。
    ///
    /// 「新規作成」の入口（`/notes`・`/slides`・`/documents`・AI の Office 作成ツール）が共有する
    /// 振る舞い。番号の規則は [`numbered_name`]（ワークフローの「ファイルを保存」と同じ・D-112）。
    /// 上限まで空きが無ければ [`StorageError::Conflict`]（黙って上書きしない・fail-closed）。
    #[tracing::instrument(
        name = "storage.write_file_unique",
        skip_all,
        fields(tenant_id = ctx.tenant_id(), node_kind = "file", bytes = bytes.len()),
    )]
    pub async fn write_file_unique_internal(
        &self,
        ctx: &AuthContext,
        destination: impl Into<SaveDestination>,
        file_name: &str,
        bytes: &[u8],
        content_type: &str,
        trace_id: Option<&str>,
    ) -> Result<Node, StorageError> {
        crate::span_err::storage(
            async {
                self.write_file_named(
                    ctx,
                    destination,
                    file_name,
                    bytes,
                    content_type,
                    OnNameTaken::AddNumber,
                    trace_id,
                )
                .await
            }
            .await,
        )
    }

    /// 同じ名前のファイルがあるときの扱いを選んで新規作成する（冪等キーなし・D-112）。
    ///
    /// [`Self::write_file_internal`]（失敗にする）と [`Self::write_file_unique_internal`]（番号を付ける）の
    /// 共通の本体。扱いを呼び出し側の入力で決める入口（CSV の新規保存など）が使う。
    #[allow(clippy::too_many_arguments)]
    pub async fn write_file_named(
        &self,
        ctx: &AuthContext,
        destination: impl Into<SaveDestination>,
        name: &str,
        bytes: &[u8],
        content_type: &str,
        on_taken: OnNameTaken,
        trace_id: Option<&str>,
    ) -> Result<Node, StorageError> {
        match self
            .write_file_core(
                ctx,
                destination.into(),
                name,
                bytes,
                content_type,
                on_taken,
                trace_id,
                None,
            )
            .await?
        {
            WriteCoreOut::Written(node) => Ok(*node),
            // idem=None は決して dedup しない。
            WriteCoreOut::Deduped(_) => Err(StorageError::Integrity(
                "idem 無し書込が dedup を返した".into(),
            )),
        }
    }

    /// バイト列を **冪等キー付きで** 保存する（チョークポイント側 in-TX effect_journal・PIT-31）。
    ///
    /// effect_journal の予約・結果記録を書込と **同一 TX** で行い、ワーカー kill を挟んだリトライでも
    /// **高々 1 バージョン**にする（reserve→write→record→commit が原子的・crash は tx rollback で
    /// 予約ごと消える）。並行ワーカーは `INSERT ON CONFLICT` が相手 tx の commit を待つため、
    /// 後続は確定済みの結果要約を dedup で受け取る。返り値は書込結果の要約（本文は含まない）。
    ///
    /// 同じ名前のファイルがあるときは `on_taken` に従う。番号を付けるときも予約・記録は頼まれた書込 1 つで、
    /// 空いている名前を同じ TX の中で探す（試し直しは記録済みの結果＝前に付けた名前を返す・D-112）。
    #[allow(clippy::too_many_arguments)]
    #[tracing::instrument(
        name = "storage.write_file_idempotent",
        skip_all,
        fields(tenant_id = ctx.tenant_id(), node_kind = "file", bytes = bytes.len()),
    )]
    pub async fn write_file_internal_idempotent(
        &self,
        ctx: &AuthContext,
        destination: impl Into<SaveDestination>,
        name: &str,
        bytes: &[u8],
        content_type: &str,
        on_taken: OnNameTaken,
        idempotency_key: &str,
        op_digest: &str,
        trace_id: Option<&str>,
    ) -> Result<Value, StorageError> {
        crate::span_err::storage(
            async {
                match self
                    .write_file_core(
                        ctx,
                        destination.into(),
                        name,
                        bytes,
                        content_type,
                        on_taken,
                        trace_id,
                        Some((idempotency_key, op_digest)),
                    )
                    .await?
                {
                    WriteCoreOut::Written(node) => Ok(write_summary(&node)),
                    WriteCoreOut::Deduped(summary) => Ok(summary),
                }
            }
            .await,
        )
    }

    /// 保存先を、実際に入れる親フォルダー（`None` はドライブのトップ）に決める。
    ///
    /// 保存先の解決はここだけで行う。いまは省略もトップに入れる。
    pub(crate) fn resolve_destination(destination: SaveDestination) -> Option<Uuid> {
        match destination {
            SaveDestination::Omitted | SaveDestination::Top => None,
            SaveDestination::Folder(id) => Some(id),
        }
    }

    /// 配置先（親フォルダ or org ルート）への新規作成権限を確認する（書込チョークポイントの
    /// 認可部のみ）。`write_file_core` が保存前に使うほか、重い前処理（例: docx 変換）を行う
    /// ハンドラが**変換前に fail-fast** するためにも公開する（未権限ユーザーに無駄な計算をさせない）。
    pub async fn authorize_create(
        &self,
        ctx: &AuthContext,
        destination: impl Into<SaveDestination>,
        trace_id: Option<&str>,
    ) -> Result<(), StorageError> {
        let parent_id = Self::resolve_destination(destination.into());
        self.authorize_create_at(ctx, parent_id, trace_id).await
    }

    /// [`Self::authorize_create`] の本体（保存先を決めた後）。
    async fn authorize_create_at(
        &self,
        ctx: &AuthContext,
        parent_id: Option<Uuid>,
        trace_id: Option<&str>,
    ) -> Result<(), StorageError> {
        match parent_id {
            Some(p) => {
                self.require(
                    ctx,
                    Relation::Editor,
                    &ctx.ns().folder(&p.to_string()),
                    AuditAction::FileWriteInternal,
                    "folder",
                    &p.to_string(),
                    trace_id,
                )
                .await?;
                self.ensure_folder(ctx, p).await?;
            }
            None => {
                self.require(
                    ctx,
                    Relation::Member,
                    &ctx.ns().organization(ctx.org()),
                    AuditAction::FileWriteInternal,
                    "organization",
                    ctx.org(),
                    trace_id,
                )
                .await?;
            }
        }
        Ok(())
    }

    /// 内部書込の中核。`idem=Some((key,digest))` なら effect_journal を同一 TX で予約/記録する。
    // blob 昇格→ノード化→FGA tuple を finalize と同じ順序・同じ補償で行うため長め。
    // 段階の不変条件を一望できるよう一体に保つ（finalize.rs と対称）。
    #[allow(clippy::too_many_lines, clippy::too_many_arguments)]
    async fn write_file_core(
        &self,
        ctx: &AuthContext,
        destination: SaveDestination,
        name: &str,
        bytes: &[u8],
        content_type: &str,
        on_taken: OnNameTaken,
        trace_id: Option<&str>,
        idem: Option<(&str, &str)>,
    ) -> Result<WriteCoreOut, StorageError> {
        validate_name(name)?;
        let size = i64::try_from(bytes.len())
            .map_err(|_| StorageError::Invalid("size が大きすぎます".into()))?;
        // presigned 経路（declare）と同じ容量ガード（ストレージ枯渇防止）。
        if size > self.max_upload_size {
            return Err(StorageError::Invalid(format!(
                "size が上限を超えています（最大 {} バイト）",
                self.max_upload_size
            )));
        }

        // 保存先はここで 1 回だけ決め、認可と書込の両方に同じ値を使う。
        let parent_id = Self::resolve_destination(destination);
        // 配置先の認可（finalize の新規作成経路と同一の要求）。
        self.authorize_create_at(ctx, parent_id, trace_id).await?;

        // content-addressing: バイトを所持しているのでメモリ上でハッシュし、新規 blob のみ書き込む。
        // 既存 blob があれば上書きしない（並行 finalize が参照する共有本体を壊さない・dedup）。
        // ここの put はロックの外なので、行を新しく作ったときは bump_blob がロックの中で本体を確かめ直す。
        let sha256 = sha256_hex(bytes);
        let final_key = blob_object_key(ctx.tenant_id(), ctx.org(), &sha256);
        let blob_exists: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM blob WHERE tenant_id = $1 AND org = $2 AND sha256 = $3)",
        )
        .bind(ctx.tenant_id())
        .bind(ctx.org())
        .bind(&sha256)
        .fetch_one(&self.db)
        .await?;
        if !blob_exists {
            self.store
                .put_object(&final_key, bytes.to_vec(), content_type)
                .await?;
        }

        // メタ確定（finalize の新規作成 txn と同一の順序・補償）。失敗時、新規 hash の孤児本体は
        // GC（blob 行を持たないキーの掃除）に委ねる（finalize と同じ方針・Lb76C 対称）。
        let mut tx = self.db.begin().await?;

        // 冪等予約（同一 TX）: 先に占有し、既存なら dedup で早期返却する。
        if let Some((key, digest)) = idem {
            let inserted: Option<(String, Option<Value>)> = sqlx::query_as(
                "INSERT INTO effect_journal (tenant_id, idempotency_key, op_digest) \
                 VALUES ($1, $2, $3) \
                 ON CONFLICT (tenant_id, idempotency_key) DO NOTHING \
                 RETURNING op_digest, result_summary",
            )
            .bind(ctx.tenant_id())
            .bind(key)
            .bind(digest)
            .fetch_optional(&mut *tx)
            .await?;
            if inserted.is_none() {
                // 競合: 相手 tx の commit を待った後の確定行を読む（in-TX なので summary は確定済み）。
                let (existing_digest, summary): (String, Option<Value>) = sqlx::query_as(
                    "SELECT op_digest, result_summary FROM effect_journal \
                     WHERE tenant_id = $1 AND idempotency_key = $2",
                )
                .bind(ctx.tenant_id())
                .bind(key)
                .fetch_one(&mut *tx)
                .await?;
                if existing_digest != digest {
                    // 同一冪等キーで別操作（permanent）。名前の衝突（Conflict）とは分ける（BUG-97）。
                    return Err(StorageError::IdempotencyConflict);
                }
                return match summary {
                    Some(v) => Ok(WriteCoreOut::Deduped(v)),
                    // 孤児予約（cross-TX 経路の未完）: 上位で回収/リトライさせる。
                    None => Err(StorageError::IdempotencyConflict),
                };
            }
        }

        // 親を Tx の中で確かめ直して押さえる（ロックの順 node → blob → 監査のチェーン・bump_blob より前）。
        // 論理削除と互いに待ち、削除したフォルダの下に生きたファイルを残さない。
        if let Some(p) = parent_id {
            lock_parent_for_create(&mut tx, ctx, p).await?;
        }
        self.bump_blob(
            &mut tx,
            ctx.tenant_id(),
            ctx.org(),
            &sha256,
            size,
            content_type,
            &final_key,
            BlobBody::Bytes(bytes),
        )
        .await?;
        let node = self
            .create_file_node_named(
                &mut tx,
                ctx,
                parent_id,
                name,
                on_taken,
                &sha256,
                size,
                content_type,
            )
            .await?;
        // 初版（version 1）を履歴に記録する（content-addressing で同一内容は blob 共有）。
        self.record_version(
            &mut tx,
            ctx,
            node.id,
            node.version,
            &sha256,
            size,
            content_type,
        )
        .await?;
        // 監査・書込イベントは FGA tuple を書く前に済ませる（finalize と同じ理由:
        // post-tuple の失敗で FGA tuple だけ残る不整合を避ける）。
        audit::record_on(
            &mut tx,
            ctx,
            AuditEntry {
                action: AuditAction::FileWriteInternal,
                object_type: "file",
                object_id: &node.id.to_string(),
                decision: Decision::Allow,
                trace_id,
                metadata: json!({ "sha256": sha256, "size": size }),
            },
            Chain::Yes,
        )
        .await?;
        // 書込イベント（後段 RAG 増分索引のトリガ）を同一 txn で発行する（Task 1.8）。
        event::emit_on(
            &mut tx,
            ctx,
            WriteEvent {
                node_id: node.id,
                version: node.version,
                op: WriteOp::Create,
                payload: json!({
                    "kind": "file",
                    "blob_sha256": sha256,
                    "size": size,
                    "parent_id": parent_id.map(|p| p.to_string()),
                }),
            },
            trace_id,
        )
        .await?;
        // 冪等結果を同一 TX で記録する（write と record を分離不能にする＝高々 1 回）。
        if let Some((key, _)) = idem {
            let summary = write_summary(&node);
            sqlx::query(
                "UPDATE effect_journal SET result_summary = $3 \
                 WHERE tenant_id = $1 AND idempotency_key = $2",
            )
            .bind(ctx.tenant_id())
            .bind(key)
            .bind(sqlx::types::Json(&summary))
            .execute(&mut *tx)
            .await?;
        }

        // DB 側が確定したので owner・parent の FGA tuple を書いてから commit する。区間は別のタスクで
        // 最後まで走り、呼ぶ側が捨てられても DB に無いノードのタプルを残さない（補償の決まりは tuple_commit・BUG-134）。
        let file_obj = ctx.ns().file(&node.id.to_string());
        commit_tx_with_tuples(
            self.authz.clone(),
            tx,
            node_creation_tuples(ctx, parent_id, &file_obj),
        )
        .await?;
        Ok(WriteCoreOut::Written(Box::new(node)))
    }

    /// 同じ名前のファイルがあるときの扱い（`on_taken`）に従って名前を決め、ファイルのノードを作る（同じ txn の中）。
    ///
    /// 番号を付けるときは、名前ごとに savepoint を置き、名前の衝突（[`StorageError::Conflict`]）だけを巻き戻して
    /// 次の名前（[`numbered_name`]）を試す。予約・blob・認可は 1 回で済み、書込は 1 つの TX のまま（打ち切りでも
    /// 予約ごと巻き戻る）。番号を付けた名前も [`validate_name`] に通す（長すぎる名前は `Invalid`）。
    #[allow(clippy::too_many_arguments)]
    async fn create_file_node_named(
        &self,
        conn: &mut PgConnection,
        ctx: &AuthContext,
        parent_id: Option<Uuid>,
        name: &str,
        on_taken: OnNameTaken,
        sha256: &str,
        size: i64,
        content_type: &str,
    ) -> Result<Node, StorageError> {
        if on_taken == OnNameTaken::Fail {
            // 1 回しか試さないので savepoint は要らない（衝突は TX ごと巻き戻る）。
            return self
                .create_file_node(conn, ctx, parent_id, name, sha256, size, content_type)
                .await;
        }
        for attempt in 1..=on_taken.tries() {
            let candidate = numbered_name(name, attempt);
            validate_name(&candidate)?;
            let mut sp = conn.begin().await?;
            match self
                .create_file_node(
                    &mut sp,
                    ctx,
                    parent_id,
                    &candidate,
                    sha256,
                    size,
                    content_type,
                )
                .await
            {
                Ok(node) => {
                    sp.commit().await?;
                    return Ok(node);
                }
                // 名前の衝突は次の名前へ。それ以外の失敗はそのまま返す。
                Err(StorageError::Conflict) => sp.rollback().await?,
                Err(e) => return Err(e),
            }
        }
        Err(StorageError::Conflict)
    }

    /// ファイル内容をサーバ内で読み戻す（内部読み取り・viewer 認可＋監査つき）。
    ///
    /// サイズは書き込み時に `max_upload_size` で有界化済みだが、（旧データ・別経路の巨大 blob に
    /// 備えて）読み戻し前にもノードの `size_bytes` で再確認し、無制限のメモリ載せを防ぐ。
    pub async fn read_file_internal(
        &self,
        ctx: &AuthContext,
        file_id: Uuid,
        trace_id: Option<&str>,
    ) -> Result<(Node, Vec<u8>), StorageError> {
        self.read_file_internal_bounded(ctx, file_id, self.max_upload_size, trace_id)
            .await
    }

    /// [`read_file_internal`](Self::read_file_internal) に呼び出し側の上限（バイト）を足したもの。
    ///
    /// 上限は**読み出す版そのもの**の `size_bytes` で、ダウンロードの前に判定する（blob は
    /// content-addressed なので、判定した版と取得する内容は一致する）。呼び出し側が事前に確認した
    /// サイズを渡せば、確認後に大きい版へ差し替わっても全体をメモリへ載せる前に拒否できる。
    #[tracing::instrument(
        name = "storage.read_file",
        skip_all,
        fields(
            tenant_id = ctx.tenant_id(),
            node_kind = "file",
            node_id = %file_id,
            bytes = tracing::field::Empty,
        ),
    )]
    pub async fn read_file_internal_bounded(
        &self,
        ctx: &AuthContext,
        file_id: Uuid,
        max_bytes: i64,
        trace_id: Option<&str>,
    ) -> Result<(Node, Vec<u8>), StorageError> {
        crate::span_err::storage(
            async {
                let node = self.load_node(ctx, file_id, false).await?;
                if node.kind != NodeKind::File {
                    return Err(StorageError::NotFound);
                }
                self.require_read(
                    ctx,
                    &ctx.ns().file(&file_id.to_string()),
                    AuditAction::FileReadInternal,
                    "file",
                    &file_id.to_string(),
                    trace_id,
                )
                .await?;
                let limit = max_bytes.min(self.max_upload_size);
                if node.size_bytes.unwrap_or(0) > limit {
                    return Err(StorageError::Invalid(format!(
                        "size が内部読み取りの上限を超えています（最大 {limit} バイト）"
                    )));
                }
                let sha = node.blob_sha256.as_ref().ok_or(StorageError::NotFound)?;
                let mut tx = crate::db_tenant::begin_tenant_tx(&self.db, ctx.tenant()).await?;
                let bytes = self
                    .content
                    .read_on(&mut tx, ctx.tenant(), ctx.org(), sha)
                    .await?;
                tx.commit().await?;
                self.audit
                    .record(
                        ctx,
                        AuditEntry {
                            action: AuditAction::FileReadInternal,
                            object_type: "file",
                            object_id: &file_id.to_string(),
                            decision: Decision::Allow,
                            trace_id,
                            metadata: json!({ "size": bytes.len() }),
                        },
                    )
                    .await?;
                tracing::Span::current().record("bytes", bytes.len());
                Ok((node, bytes))
            }
            .await,
        )
    }
}
