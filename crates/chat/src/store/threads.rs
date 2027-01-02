//! `ChatStore`: thread / message CRUD・線形取得（Task 3.1）。共有系は [`super::sharing`]。

#[allow(clippy::wildcard_imports)]
use super::*;
use storage::audit::AuditAction;

use authz::{AuthContext, Consistency, Relation};
use chrono::{DateTime, Utc};
use serde_json::json;
use sqlx::types::Json;
use storage::audit::{AuditEntry, Decision};
use uuid::Uuid;

use crate::model::{
    AutonomousMode, ContentBlock, LastModelChoice, Message, Role, RunStatus, SkillPin, Thread,
};

/// thread の SELECT 列（skill ピンは正規化テーブルから jsonb で集約・#344。
/// 承認モードは thread 列・#350）。`run_status` は進行中（非端末）の run の状態で、サイドバー履歴の
/// 「実行中」表示に使う（非端末 run の部分索引 `generation_run_live_thread_idx` で引く）。承認待ちの
/// run の後ろで別の run が生成中になり得る（承認待ちは後続を待たせない）ので、生成中を優先する。
pub(super) const THREAD_COLUMNS: &str = "id, title, agent_mode, autonomous_mode, \
    (SELECT coalesce(jsonb_agg(jsonb_build_object( \
        'skill_id', p.skill_id, 'skill_version', p.skill_version) \
        ORDER BY p.position, p.skill_id), '[]'::jsonb) \
     FROM thread_skill_pin p WHERE p.thread_id = thread.id) AS skill_pins, \
    mini_app_id, mini_app_version, origin_note_id, origin_note_name, pinned_at, \
    search_folder_id, search_folder_name, created_at, updated_at, \
    (SELECT r.status FROM generation_run r \
     WHERE r.tenant_id = thread.tenant_id AND r.thread_id = thread.id \
       AND r.status IN ('queued', 'running', 'waiting_approval') \
     ORDER BY (r.status = 'waiting_approval'), r.created_at LIMIT 1) AS run_status";

/// thread 行。
#[derive(sqlx::FromRow)]
pub(super) struct ThreadRow {
    id: Uuid,
    title: String,
    agent_mode: bool,
    autonomous_mode: String,
    skill_pins: Json<Vec<SkillPin>>,
    mini_app_id: Option<Uuid>,
    mini_app_version: Option<i64>,
    origin_note_id: Option<Uuid>,
    origin_note_name: Option<String>,
    pinned_at: Option<DateTime<Utc>>,
    search_folder_id: Option<Uuid>,
    search_folder_name: Option<String>,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
    run_status: Option<String>,
}

impl ThreadRow {
    pub(super) fn into_thread(self) -> Thread {
        Thread {
            id: self.id,
            title: self.title,
            agent_mode: self.agent_mode,
            // CHECK 制約で閉じている（乖離時は既定＝承認必須へ・fail-closed）。
            autonomous_mode: AutonomousMode::parse(&self.autonomous_mode).unwrap_or_default(),
            skill_pins: self.skill_pins.0,
            mini_app_id: self.mini_app_id,
            mini_app_version: self.mini_app_version,
            origin_note_id: self.origin_note_id,
            origin_note_name: self.origin_note_name,
            pinned_at: self.pinned_at,
            search_folder_id: self.search_folder_id,
            search_folder_name: self.search_folder_name,
            // CHECK 制約で閉じている（未知の値は「実行中でない」扱い）。
            run_status: self.run_status.as_deref().and_then(RunStatus::parse),
            last_model_choice: None,
            created_at: self.created_at,
            updated_at: self.updated_at,
        }
    }
}

/// run の列からモデル選択を組み立てる。
///
/// 利用者が送った解決前の選択（`requested`）があればそれを返す。組織の既定が特定のモデルだと
/// Auto や「既定のまま思考の深さだけ変える」も解決後は既定のモデルになり、明示の選択と
/// 区別できないため。記録の無い（この列以前の）run は解決後の値から推定する（Auto の run は
/// 振り先のモデルではなく Auto として返す）。
fn last_choice_of(
    requested: Option<LastModelChoice>,
    model: Option<String>,
    effort: Option<&str>,
    auto: bool,
) -> Option<LastModelChoice> {
    let normalize_effort = |e: Option<&str>| {
        e.and_then(llm_gateway::Effort::parse)
            .map(|e| e.as_str().to_string())
    };
    if let Some(r) = requested {
        return Some(LastModelChoice {
            model: r
                .model
                .filter(|m| !m.is_empty() && m != llm_gateway::AUTO_MODEL),
            effort: normalize_effort(r.effort.as_deref()),
        });
    }
    let model = model?;
    if auto {
        return Some(LastModelChoice {
            model: None,
            effort: None,
        });
    }
    Some(LastModelChoice {
        model: Some(model),
        effort: normalize_effort(effort),
    })
}

/// スレッドの由来ノート（ノートの分割ビューから作られたスレッド・issue #282）。
#[derive(Debug, Clone)]
pub struct ThreadOrigin {
    pub note_id: Uuid,
    pub note_name: String,
}

/// message 行。
#[derive(sqlx::FromRow)]
struct MessageRow {
    id: Uuid,
    role: String,
    content: Json<Vec<ContentBlock>>,
    agent_mode: bool,
    parent_id: Option<Uuid>,
    /// 回答が途中で止まった理由（GAP-106・check 制約で閉じた値）。
    stop_reason: Option<String>,
    created_at: DateTime<Utc>,
}

impl MessageRow {
    /// 行を DTO へ写す（`invoked_actions` は行に無いので呼び出し側が後から埋める・#410）。
    fn into_message(self) -> Result<Message, ChatError> {
        Ok(Message {
            id: self.id,
            role: Role::parse(&self.role)
                .ok_or_else(|| ChatError::Internal(format!("bad role: {}", self.role)))?,
            content: self.content.0,
            agent_mode: self.agent_mode,
            parent_id: self.parent_id,
            sibling_ids: Vec::new(),
            invoked_actions: Vec::new(),
            bound_actions: Vec::new(),
            ui_runs: Vec::new(),
            stop_reason: self
                .stop_reason
                .as_deref()
                .and_then(crate::model::StopReason::parse),
            created_at: self.created_at,
        })
    }
}

impl ChatStore {
    /// スレッドを新規作成する（作成者を owner タプルで付与）。
    ///
    /// `title` は仮のタイトル（発話の切り詰め・文書名など）として扱い、最初の生成で要約タイトルに
    /// 置き換える（`title_pending`・[`Self::set_generated_title`]）。
    pub async fn create_thread(
        &self,
        ctx: &AuthContext,
        title: &str,
        agent_mode: bool,
        origin: Option<ThreadOrigin>,
        trace_id: Option<&str>,
    ) -> Result<Thread, ChatError> {
        let id = Uuid::new_v4();
        let title = {
            let t = title.trim();
            if t.is_empty() {
                "新しいチャット"
            } else {
                t
            }
        };
        let (origin_note_id, origin_note_name) = match &origin {
            Some(o) => (Some(o.note_id), Some(o.note_name.as_str())),
            None => (None, None),
        };
        // テナントの撤去と直列化する（撤去がタプルを回収した後に owner のタプルを書かない）。行の作成から
        // タプルの付与・補償の削除まで、同じ接続でセッションの共有ロックを持つ。撤去中なら作らない。
        // ガードが接続を持ち、外せない・中断された（リクエストの打ち切りなど）接続はプールへ戻さず閉じる。
        let mut guard =
            storage::session_lock::SessionLock::tenant_lifecycle(&self.db, ctx.tenant())
                .await
                .map_err(|e| match e {
                    storage::StorageError::NotFound => ChatError::NotFound,
                    other => ChatError::Internal(format!("tenant lifecycle: {other}")),
                })?;
        let created = match guard.conn() {
            Some(conn) => {
                self.create_thread_guarded(
                    conn,
                    ctx,
                    id,
                    title,
                    agent_mode,
                    origin_note_id,
                    origin_note_name,
                )
                .await
            }
            None => Err(ChatError::Internal(
                "tenant lifecycle: 接続がありません".into(),
            )),
        };
        guard.release().await;
        let row = created?;
        self.after_thread_created(ctx, id, row, agent_mode, origin_note_id, trace_id)
            .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn create_thread_guarded(
        &self,
        conn: &mut sqlx::PgConnection,
        ctx: &AuthContext,
        id: Uuid,
        title: &str,
        agent_mode: bool,
        origin_note_id: Option<Uuid>,
        origin_note_name: Option<&str>,
    ) -> Result<ThreadRow, ChatError> {
        let row: ThreadRow = sqlx::query_as(
            // 作成直後のピンは常に空（set_thread_pins が後から入れる）。
            "INSERT INTO thread (id, org, tenant_id, owner, title, agent_mode, origin_note_id, origin_note_name, title_pending) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, true) \
             RETURNING id, title, agent_mode, autonomous_mode, '[]'::jsonb AS skill_pins, mini_app_id, mini_app_version, origin_note_id, origin_note_name, pinned_at, search_folder_id, search_folder_name, created_at, updated_at, NULL::text AS run_status",
        )
        .bind(id)
        .bind(ctx.org())
        .bind(ctx.tenant_id())
        .bind(&ctx.principal().id)
        .bind(title)
        .bind(agent_mode)
        .bind(origin_note_id)
        .bind(origin_note_name)
        .fetch_one(&mut *conn)
        .await
        .map_err(map_db)?;

        // 作成者を owner に（FGA）。失敗したら行を補償削除して漏れを残さない。
        let obj = ctx.ns().thread(&id.to_string());
        if let Err(e) = self
            .authz
            .write_tuple(&ctx.subject(), Relation::Owner, &obj)
            .await
        {
            let _ = sqlx::query("DELETE FROM thread WHERE id = $1 AND tenant_id = $2")
                .bind(id)
                .bind(ctx.tenant_id())
                .execute(&mut *conn)
                .await;
            return Err(ChatError::Internal(format!("owner tuple: {e}")));
        }
        Ok(row)
    }

    async fn after_thread_created(
        &self,
        ctx: &AuthContext,
        id: Uuid,
        row: ThreadRow,
        agent_mode: bool,
        origin_note_id: Option<Uuid>,
        trace_id: Option<&str>,
    ) -> Result<Thread, ChatError> {
        self.audit
            .record(
                ctx,
                AuditEntry {
                    action: AuditAction::ThreadCreate,
                    object_type: "thread",
                    object_id: &id.to_string(),
                    decision: Decision::Allow,
                    trace_id,
                    metadata: json!({ "agent_mode": agent_mode, "origin_note_id": origin_note_id }),
                },
            )
            .await
            .map_err(map_storage)?;
        Ok(row.into_thread())
    }

    /// スレッドの由来ノートを（後付けで）設定する（下書き確定→ノート実体化の紐付け・issue #282）。
    ///
    /// チャットで作った下書きを「ドライブに保存」したとき、その会話を新しく実体化したノートへ
    /// 紐付けて「ノート由来」にする。owner のみ（自分の会話の紐付け）。ノートの存在/閲覧可否は
    /// API 層が**発話ユーザーの viewer 権限**で検証してから呼ぶこと（見えないノートに紐づけない）。
    pub async fn set_thread_origin_note(
        &self,
        ctx: &AuthContext,
        thread_id: Uuid,
        note_id: Uuid,
        note_name: &str,
        trace_id: Option<&str>,
    ) -> Result<(), ChatError> {
        self.require_thread(
            ctx,
            thread_id,
            Relation::Owner,
            AuditAction::ThreadSetOrigin,
            trace_id,
        )
        .await?;
        let updated = sqlx::query(
            "UPDATE thread SET origin_note_id = $3, origin_note_name = $4, updated_at = now() \
             WHERE id = $1 AND tenant_id = $2 AND deleted_at IS NULL",
        )
        .bind(thread_id)
        .bind(ctx.tenant_id())
        .bind(note_id)
        .bind(note_name)
        .execute(&self.db)
        .await
        .map_err(map_db)?;
        if updated.rows_affected() == 0 {
            return Err(ChatError::NotFound);
        }
        self.audit
            .record(
                ctx,
                AuditEntry {
                    action: AuditAction::ThreadSetOrigin,
                    object_type: "thread",
                    object_id: &thread_id.to_string(),
                    decision: Decision::Allow,
                    trace_id,
                    metadata: json!({ "origin_note_id": note_id.to_string() }),
                },
            )
            .await
            .map_err(map_storage)?;
        Ok(())
    }

    /// 自分が owner のスレッド一覧（更新日降順・keyset ページング）。
    ///
    /// `origin_note_id` を渡すと当該ノート由来のスレッドのみに絞る（ノート側の会話一覧・issue #282）。
    /// 未指定（None）はサイドバー履歴の全件（現行挙動）。
    /// `title_query` はタイトルの部分一致（大小無視・ワイルドカードは無害化・#591）。空白のみは無指定扱い。
    /// ピン留めは [`Self::list_pinned_threads`] で別に引く（こちらはピン留めも含めた更新日順）。
    pub async fn list_threads(
        &self,
        ctx: &AuthContext,
        before_updated_at: Option<DateTime<Utc>>,
        before_id: Option<Uuid>,
        origin_note_id: Option<Uuid>,
        title_query: Option<&str>,
        limit: i64,
    ) -> Result<Vec<Thread>, ChatError> {
        let limit = limit.clamp(1, 100);
        let title_pattern = title_query
            .map(str::trim)
            .filter(|q| !q.is_empty())
            .map(|q| format!("%{}%", storage::escape_like(q)));
        let rows: Vec<ThreadRow> = sqlx::query_as(&format!(
            "SELECT {THREAD_COLUMNS} FROM thread \
             WHERE tenant_id = $1 AND org = $2 AND owner = $3 AND deleted_at IS NULL \
               AND ($4::timestamptz IS NULL OR (updated_at, id) < ($4::timestamptz, $5)) \
               AND ($7::uuid IS NULL OR origin_note_id = $7) \
               AND ($8::text IS NULL OR title ILIKE $8 ESCAPE '\\') \
             ORDER BY updated_at DESC, id DESC LIMIT $6",
        ))
        .bind(ctx.tenant_id())
        .bind(ctx.org())
        .bind(&ctx.principal().id)
        .bind(before_updated_at)
        .bind(before_id)
        .bind(limit)
        .bind(origin_note_id)
        .bind(title_pattern)
        .fetch_all(&self.db)
        .await
        .map_err(map_db)?;
        Ok(rows.into_iter().map(ThreadRow::into_thread).collect())
    }

    /// スレッドを取得する（viewer 認可・剥奪即時反映のため HigherConsistency）。
    pub async fn get_thread(
        &self,
        ctx: &AuthContext,
        thread_id: Uuid,
        trace_id: Option<&str>,
    ) -> Result<Thread, ChatError> {
        self.require_thread(
            ctx,
            thread_id,
            Relation::Viewer,
            AuditAction::ThreadGet,
            trace_id,
        )
        .await?;
        let row: Option<ThreadRow> = sqlx::query_as(&format!(
            "SELECT {THREAD_COLUMNS} FROM thread \
             WHERE id = $1 AND tenant_id = $2 AND deleted_at IS NULL",
        ))
        .bind(thread_id)
        .bind(ctx.tenant_id())
        .fetch_optional(&self.db)
        .await
        .map_err(map_db)?;
        row.map(ThreadRow::into_thread).ok_or(ChatError::NotFound)
    }

    /// 会話画面向けの単体取得（[`Self::get_thread`] ＋ 自分が最後に送った発話のモデル選択・#1050）。
    /// run を引く分のクエリが増えるので、SSE の購読など選択を使わない経路は `get_thread` を使う。
    pub async fn get_thread_for_view(
        &self,
        ctx: &AuthContext,
        thread_id: Uuid,
        trace_id: Option<&str>,
    ) -> Result<Thread, ChatError> {
        let mut thread = self.get_thread(ctx, thread_id, trace_id).await?;
        thread.last_model_choice = self.last_model_choice(ctx, thread_id).await?;
        Ok(thread)
    }

    /// 呼び出しユーザーがこのスレッドで最後に投入した run のモデル選択（共有先の他人の選択は
    /// 引き継がない）。run にモデルが無い（列以前・gateway 未構成）なら `None`。
    async fn last_model_choice(
        &self,
        ctx: &AuthContext,
        thread_id: Uuid,
    ) -> Result<Option<LastModelChoice>, ChatError> {
        type Row = (
            Option<Json<LastModelChoice>>,
            Option<String>,
            Option<String>,
            bool,
        );
        let row: Option<Row> = sqlx::query_as(
            "SELECT requested_choice, model, effort, model_auto FROM generation_run \
             WHERE tenant_id = $1 AND thread_id = $2 AND actor = $3 \
             ORDER BY created_at DESC LIMIT 1",
        )
        .bind(ctx.tenant_id())
        .bind(thread_id)
        .bind(&ctx.principal().id)
        .fetch_optional(&self.db)
        .await
        .map_err(map_db)?;
        Ok(row.and_then(|(requested, model, effort, auto)| {
            last_choice_of(requested.map(|r| r.0), model, effort.as_deref(), auto)
        }))
    }

    /// スレッドの表示中の枝を線形取得する（viewer 認可・根から葉の順・#1166）。
    ///
    /// 葉は `thread.active_message_id`（無ければ最も新しいメッセージ）から最も新しい子を辿った
    /// もの。各メッセージには枝の切り替え先（`sibling_ids`）を載せる。
    pub async fn get_messages(
        &self,
        ctx: &AuthContext,
        thread_id: Uuid,
        trace_id: Option<&str>,
    ) -> Result<Vec<Message>, ChatError> {
        self.messages_on_path(ctx, thread_id, None, trace_id).await
    }

    /// 根から `leaf` までの経路を取得する（viewer 認可・`leaf` から子は辿らない）。
    ///
    /// 生成ワーカーの履歴（生成対象の祖先だけ）と「新しいチャットに分岐」に使う。`leaf` が
    /// このスレッドに無ければ NotFound。
    pub async fn get_message_path(
        &self,
        ctx: &AuthContext,
        thread_id: Uuid,
        leaf: Uuid,
        trace_id: Option<&str>,
    ) -> Result<Vec<Message>, ChatError> {
        let messages = self
            .messages_on_path(ctx, thread_id, Some(leaf), trace_id)
            .await?;
        if messages.is_empty() {
            return Err(ChatError::NotFound);
        }
        Ok(messages)
    }

    pub(super) async fn messages_on_path(
        &self,
        ctx: &AuthContext,
        thread_id: Uuid,
        leaf: Option<Uuid>,
        trace_id: Option<&str>,
    ) -> Result<Vec<Message>, ChatError> {
        self.require_thread(
            ctx,
            thread_id,
            Relation::Viewer,
            AuditAction::ThreadMessages,
            trace_id,
        )
        .await?;
        // 木（id・親・時刻だけ）を引いて経路を決め、本文は経路の分だけ引く（他の枝の本文は読まない）。
        let mut conn = self.db.acquire().await.map_err(map_db)?;
        let (tree, active) =
            super::branches::load_tree(&mut conn, thread_id, ctx.tenant_id()).await?;
        let leaf = match leaf {
            Some(id) => Some(id).filter(|id| tree.contains(*id)),
            None => tree.active_leaf(active),
        };
        let Some(leaf) = leaf else {
            return Ok(Vec::new());
        };
        let path = tree.path_to(leaf);
        let rows: Vec<MessageRow> = sqlx::query_as(
            "SELECT id, role, content, agent_mode, parent_id, stop_reason, created_at FROM message \
             WHERE id = ANY($1) AND thread_id = $2 AND tenant_id = $3",
        )
        .bind(&path)
        .bind(thread_id)
        .bind(ctx.tenant_id())
        .fetch_all(&mut *conn)
        .await
        .map_err(map_db)?;
        drop(conn);
        let mut by_id: std::collections::HashMap<Uuid, MessageRow> =
            rows.into_iter().map(|r| (r.id, r)).collect();
        let rows: Vec<MessageRow> = path.iter().filter_map(|id| by_id.remove(id)).collect();
        let mut messages: Vec<Message> = rows
            .into_iter()
            .map(MessageRow::into_message)
            .collect::<Result<_, ChatError>>()?;
        super::branches::attach_siblings(&tree, &mut messages);

        // 本文の図（```ui）のボタンの実行済み（#410・#604）・ワークフローの束縛・起動の記録を
        // 同梱する。図の「送信済み」はローカル state ではなくこれを根拠に描く（再描画・リロードで
        // 未回答へ戻さない）。スレッド 1 件につき主キー先頭 2 列で引ける 1 クエリ（メッセージ数に
        // 比例させない）。図の無いスレッドでは引かない（生成ワーカーの履歴組み立てを含め、
        // 大半のスレッドで往復が減る）。
        let has_figures = messages
            .iter()
            .any(|m| m.role == Role::Assistant && crate::yui_actions::may_have_yui(&m.content));
        if has_figures {
            let mut invoked = self.invoked_ui_actions(ctx, thread_id).await?;
            for m in &mut messages {
                if let Some(ids) = invoked.remove(&m.id) {
                    m.invoked_actions = ids;
                }
            }
        }
        if has_figures {
            self.attach_yui_state(ctx, thread_id, &mut messages).await?;
        }

        // 共有されたスレッドの閲覧は**閲覧者自身の権限で引用を再評価**する（#37・
        // 「他人の引用をそのまま見せない」）。閲覧者が読めない引用チャンクは落とす
        // （所有者は自分の引用を全て読めるため実質そのまま）。
        self.filter_citations_for_viewer(ctx, &mut messages).await?;
        // ツール結果の観測本文は**実行主体本人にだけ**見せる（#386 でチャットに描画するようにした）。
        // 引用と違い tool_result は node に紐づかないため個別に再認可できず、doc_search の
        // スニペット・document.read の本文・csv.query の行・shell の出力などが、共有スレッドの
        // 閲覧者（元ファイルの閲覧権限なし）へそのまま渡り得る。
        self.redact_tool_results_for_viewer(ctx, &mut messages)
            .await?;
        Ok(messages)
    }

    /// 単一メッセージを取得する（thread viewer 認可・UI アクションの束縛照合用・Task 6.5）。
    pub async fn get_message(
        &self,
        ctx: &AuthContext,
        thread_id: Uuid,
        message_id: Uuid,
        trace_id: Option<&str>,
    ) -> Result<Message, ChatError> {
        self.require_thread(
            ctx,
            thread_id,
            Relation::Viewer,
            AuditAction::ThreadMessage,
            trace_id,
        )
        .await?;
        let row: Option<MessageRow> = sqlx::query_as(
            "SELECT id, role, content, agent_mode, parent_id, stop_reason, created_at FROM message \
             WHERE id = $1 AND thread_id = $2 AND tenant_id = $3",
        )
        .bind(message_id)
        .bind(thread_id)
        .bind(ctx.tenant_id())
        .fetch_optional(&self.db)
        .await
        .map_err(map_db)?;
        // 束縛の照合が用途なので `invoked_actions` は埋めない（二重送信の判定は台帳の
        // 確保そのもので行う・#410）。一覧取得（`get_messages`）だけが UI へ同梱する。
        row.ok_or(ChatError::NotFound)?.into_message()
    }

    /// スレッドへの relation を要求し、FGA object を返す（不足は監査 deny＋Forbidden）。
    ///
    /// 削除済みのスレッドは relation があっても NotFound（共有タプルは残るため、ここで閉じる。
    /// メッセージ・ストリーム・投稿・共有などスレッド配下の全操作がこの関数を通る）。
    pub(super) async fn require_thread(
        &self,
        ctx: &AuthContext,
        thread_id: Uuid,
        relation: Relation,
        action: AuditAction,
        trace_id: Option<&str>,
    ) -> Result<authz::FgaObject, ChatError> {
        let obj = ctx.ns().thread(&thread_id.to_string());
        // 認可と生存の確認は互いに依存しないので並行に引く（往復を直列に重ねない）。
        let check = async {
            self.authz
                .check(
                    &ctx.subject(),
                    relation,
                    &obj,
                    Consistency::HigherConsistency,
                )
                .await
                .map_err(|e| ChatError::Internal(e.to_string()))
        };
        let alive = async {
            sqlx::query_scalar::<_, bool>(
                "SELECT EXISTS (SELECT 1 FROM thread \
                 WHERE id = $1 AND tenant_id = $2 AND deleted_at IS NULL)",
            )
            .bind(thread_id)
            .bind(ctx.tenant_id())
            .fetch_one(&self.db)
            .await
            .map_err(map_db)
        };
        let (ok, alive) = tokio::try_join!(check, alive)?;
        if !ok {
            let _ = self
                .audit
                .record(
                    ctx,
                    AuditEntry {
                        action,
                        object_type: "thread",
                        object_id: &thread_id.to_string(),
                        decision: Decision::Deny,
                        trace_id,
                        metadata: json!({ "relation": relation.as_str() }),
                    },
                )
                .await;
            return Err(ChatError::Forbidden);
        }
        if !alive {
            return Err(ChatError::NotFound);
        }
        Ok(obj)
    }
}

#[allow(clippy::needless_pass_by_value)]
pub(super) fn map_db(e: sqlx::Error) -> ChatError {
    ChatError::Internal(format!("db: {e}"))
}

#[allow(clippy::needless_pass_by_value)]
pub(super) fn map_storage(e: storage::StorageError) -> ChatError {
    ChatError::Internal(format!("audit: {e}"))
}
