//! WebSocket セッションループ（y-websocket 互換ワイヤ）。
//!
//! - 接続直後にサーバの sync step1（state vector）と awareness 全状態を送る。
//! - viewer は update（sync step2 / update）を**受理しない**（黙って破棄・fail-closed）。
//!   awareness（プレゼンス・カーソル）は viewer にも許可する。
//! - `CollabHub::recheck_interval` ごとに relation を再チェックし、剥奪されたら切断する（PIT-37②）。これは何も流れて
//!   いない接続のためのもので、内容が動くときは待たない: 更新は受理のたびに editor を確かめ直し、配信と読み取りは
//!   `CollabHub::read_age` より古い確認では行わない。降格・剥奪の後の更新は保存も配信もされない。
//! - broadcast の Lagged（受信遅延で取りこぼし）は切断する。クライアントは再接続時の
//!   sync step1/2 で全差分を回復できるため安全側に倒せる。

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Instant;

use authz::AuthContext;
use axum::extract::ws::{Message as WsMessage, WebSocket};
use tokio::sync::broadcast::error::RecvError;
use yrs::sync::{Message, SyncMessage};
use yrs::updates::decoder::Decode;
use yrs::updates::encoder::Encode;

use crate::doc::LiveDoc;
use crate::error::CollabError;
use crate::hub::{AccessMode, CollabHub};

/// 接続 id の発番（プロセス内一意・自己エコー抑制用）。
static NEXT_CONN_ID: AtomicU64 = AtomicU64::new(1);

/// 確かめ直しの応答が遅く、届いたときにはもう古いとき、続けて確かめる回数の上限。
const CONFIRM_ATTEMPTS: usize = 3;

/// この接続に許すアクセスと、それを確かめ始めた時刻。
struct Access {
    mode: AccessMode,
    checked_at: Instant,
}

impl Access {
    /// いまの権限を確かめる。共有解除（Forbidden）・判定不能・応答が遅すぎるときは、どれも `None`（呼ぶ側が切断する・
    /// fail-closed）。
    ///
    /// 応答を待つ間の変更を見落とさないよう、時刻は始めたときで数える。
    async fn confirm(hub: &CollabHub, ctx: &AuthContext, doc: &LiveDoc) -> Option<Self> {
        for _ in 0..CONFIRM_ATTEMPTS {
            let checked_at = Instant::now();
            let mode = hub.authorize(ctx, doc.node_id).await.ok()?;
            let access = Access { mode, checked_at };
            if access.is_fresh(hub) {
                return Some(access);
            }
        }
        None
    }

    fn is_fresh(&self, hub: &CollabHub) -> bool {
        self.checked_at.elapsed() < hub.read_age()
    }

    async fn refresh(&mut self, hub: &CollabHub, ctx: &AuthContext, doc: &LiveDoc) -> bool {
        match Self::confirm(hub, ctx, doc).await {
            Some(access) => {
                *self = access;
                true
            }
            None => false,
        }
    }

    /// 内容を渡す前に呼ぶ。確認が新しければ使い回す。
    async fn may_read(&mut self, hub: &CollabHub, ctx: &AuthContext, doc: &LiveDoc) -> bool {
        self.is_fresh(hub) || self.refresh(hub, ctx, doc).await
    }
}

/// 権限が無くなった接続を閉じる理由。
const REVOKED: &str = "permission revoked";

/// 認可済み接続のセッションを実行する（切断まで戻らない）。
///
/// 接続時の判定は、文書のロードを待つ間に古くなりうるので使わず、最初に確かめ直す。セッション中も再チェックで
/// 昇格/降格/剥奪を反映する。
pub async fn run_session(
    socket: WebSocket,
    hub: Arc<CollabHub>,
    ctx: AuthContext,
    doc: Arc<LiveDoc>,
) {
    let conn_id = NEXT_CONN_ID.fetch_add(1, Ordering::Relaxed);
    let result = session_loop(socket, &hub, &ctx, &doc, conn_id).await;
    if let Err(e) = result {
        tracing::debug!(node_id = %doc.node_id, conn_id, error = %e, "collab セッション終了（異常系）");
    }
    hub.leave(&doc).await;
}

/// セッション本体。ハンドシェイク／送受信ループを回し、終了理由（`Some`）またはエラーを返す。
/// **awareness の掃除は呼び出し元 [`session_loop`] が終了経路に関わらず必ず行う**ため、
/// ここでは早期 return（`?`）してよい（掃除漏れによるプレゼンス残留を起こさない）。
async fn session_body(
    socket: &mut WebSocket,
    hub: &Arc<CollabHub>,
    ctx: &AuthContext,
    doc: &Arc<LiveDoc>,
    conn_id: u64,
    announced_clients: &mut Vec<yrs::block::ClientID>,
) -> Result<Option<&'static str>, CollabError> {
    let mut rx = doc.subscribe();
    let Some(mut access) = Access::confirm(hub, ctx, doc).await else {
        return Ok(Some(REVOKED));
    };
    // 権限再チェック間隔（PIT-37②・WOPI と同じ「定期再チェック」の粒度）。
    let mut recheck = tokio::time::interval(hub.recheck_interval());
    recheck.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    recheck.tick().await; // 初回 tick は即時発火するため読み捨てる（上で判定済み）。

    // 初期ハンドシェイク: サーバ state vector と awareness 全状態。
    let sv = doc.state_vector()?;
    send_binary(
        socket,
        Message::Sync(SyncMessage::SyncStep1(sv)).encode_v1(),
    )
    .await?;
    if let Some(update) = doc.awareness_full()? {
        send_binary(socket, Message::Awareness(update).encode_v1()).await?;
    }

    let close_reason = loop {
        tokio::select! {
            incoming = socket.recv() => {
                match incoming {
                    Some(Ok(WsMessage::Binary(bytes))) => {
                        if let Some(reason) = handle_client_message(
                            socket, hub, doc, &mut access, conn_id, &bytes,
                            ctx, announced_clients,
                        ).await? {
                            break Some(reason);
                        }
                    }
                    // Ping/Pong は axum が応答する。Text は本プロトコルでは使わない。
                    Some(Ok(WsMessage::Close(_)) | Err(_)) | None => break None,
                    Some(Ok(_)) => {}
                }
            }
            frame = rx.recv() => {
                match frame {
                    Ok(f) if f.from == conn_id => {}
                    Ok(f) => {
                        if !access.may_read(hub, ctx, doc).await {
                            break Some(REVOKED);
                        }
                        send_binary(socket, f.data).await?;
                    }
                    // 取りこぼしは再接続での再同期に倒す（安全側）。
                    Err(RecvError::Lagged(_)) => break Some("resync required"),
                    Err(RecvError::Closed) => break None,
                }
            }
            _ = recheck.tick() => {
                if !access.refresh(hub, ctx, doc).await {
                    break Some(REVOKED);
                }
            }
        }
    };
    Ok(close_reason)
}

/// セッションを実行し、**正常・異常のいずれの終了でも** awareness を掃除する。
///
/// 本体（[`session_body`]）の送信/永続化失敗による早期 return でも、名乗り済み client の
/// awareness 削除通知を必ず流す（掃除漏れで切断済み接続のプレゼンスが残る不具合の修正）。
async fn session_loop(
    mut socket: WebSocket,
    hub: &Arc<CollabHub>,
    ctx: &AuthContext,
    doc: &Arc<LiveDoc>,
    conn_id: u64,
) -> Result<(), CollabError> {
    // この接続が awareness で名乗った client 群（終了時に削除通知を流す）。
    let mut announced_clients: Vec<yrs::block::ClientID> = Vec::new();
    let outcome = session_body(&mut socket, hub, ctx, doc, conn_id, &mut announced_clients).await;

    // 切断掃除（終了理由に関わらず必ず実行）。掃除自体の失敗は best-effort で握る。
    if let Ok(Some(update)) = doc.remove_awareness_clients(&announced_clients) {
        doc.broadcast(conn_id, Message::Awareness(update).encode_v1());
    }

    let close_reason = outcome?;
    if let Some(reason) = close_reason {
        let _ = socket
            .send(WsMessage::Close(Some(axum::extract::ws::CloseFrame {
                code: 4403,
                reason: reason.into(),
            })))
            .await;
    }
    Ok(())
}

/// クライアントからの 1 メッセージを処理する。`Some(reason)` はセッション終了指示。
#[allow(clippy::too_many_arguments)] // セッションループの内部分割（状態は借用で受ける）。
async fn handle_client_message(
    socket: &mut WebSocket,
    hub: &Arc<CollabHub>,
    doc: &Arc<LiveDoc>,
    access: &mut Access,
    conn_id: u64,
    bytes: &[u8],
    ctx: &AuthContext,
    announced_clients: &mut Vec<yrs::block::ClientID>,
) -> Result<Option<&'static str>, CollabError> {
    // デコード不能な入力は敵対的とみなし切断する（PIT-23 と同じ前提）。
    let Ok(message) = Message::decode_v1(bytes) else {
        return Ok(Some("invalid message"));
    };
    if !access.may_read(hub, ctx, doc).await {
        return Ok(Some(REVOKED));
    }
    match message {
        Message::Sync(SyncMessage::SyncStep1(sv)) => {
            let diff = doc.diff(&sv)?;
            let reply = Message::Sync(SyncMessage::SyncStep2(diff)).encode_v1();
            send_binary(socket, reply).await?;
        }
        Message::Sync(SyncMessage::SyncStep2(update) | SyncMessage::Update(update)) => {
            // 受理する直前に必ず確かめ直す（使い回さない）。閲覧の接続の更新は、確かめるまでもなく捨てる。
            if access.mode == AccessMode::Editor && !access.refresh(hub, ctx, doc).await {
                return Ok(Some(REVOKED));
            }
            if access.mode != AccessMode::Editor {
                // viewer の書込は受理しない。プロトコル違反として扱わず黙って破棄する
                // （読取専用 UI でも過渡的に update が飛び得るため接続は維持する）。
                tracing::debug!(node_id = %doc.node_id, conn_id, "viewer からの update を破棄");
                return Ok(None);
            }
            doc.apply_and_persist(hub.store(), &update, ctx).await?;
            doc.broadcast(
                conn_id,
                Message::Sync(SyncMessage::Update(update)).encode_v1(),
            );
        }
        Message::Awareness(update) => {
            for client_id in update.clients.keys() {
                if !announced_clients.contains(client_id) {
                    announced_clients.push(*client_id);
                }
            }
            doc.apply_awareness(update.clone())?;
            doc.broadcast(conn_id, Message::Awareness(update).encode_v1());
        }
        Message::AwarenessQuery => {
            if let Some(update) = doc.awareness_full()? {
                send_binary(socket, Message::Awareness(update).encode_v1()).await?;
            }
        }
        // Auth はサーバ→クライアント通知専用・Custom は未使用（無視して前進互換に倒す）。
        Message::Auth(_) | Message::Custom(..) => {}
    }
    Ok(None)
}

async fn send_binary(socket: &mut WebSocket, data: Vec<u8>) -> Result<(), CollabError> {
    socket
        .send(WsMessage::Binary(data.into()))
        .await
        .map_err(|e| CollabError::InvalidUpdate(format!("ws send: {e}")))
}
