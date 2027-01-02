//! メモリ上のライブドキュメント（1 ノード = 1 [`LiveDoc`]・プロセス内共有）。
//!
//! Doc/Awareness の変更と永続化・ブロードキャストの順序は次で固定する:
//! 「適用 → 追記（DB） → ブロードキャスト」。DB 追記前に配信しないことで、
//! クラッシュ時に「他クライアントは見たが永続化されていない update」を作らない。

use std::sync::atomic::{AtomicBool, AtomicI64, AtomicUsize, Ordering};
use std::sync::{Mutex, RwLock};
use std::time::Instant;

use authz::AuthContext;
use tokio::sync::broadcast;
use uuid::Uuid;
use yrs::sync::{Awareness, AwarenessUpdate};
use yrs::updates::decoder::Decode;
use yrs::{Doc, ReadTxn, StateVector, Transact, Update};

use crate::doc_kind::DocKind;
use crate::error::CollabError;
use crate::store::{DocStore, PersistedDoc, COMPACT_EVERY};
use crate::wire;

/// ブロードキャスト 1 フレーム。`from` は送信元接続 id（自己エコーの抑制に使う）。
#[derive(Clone, Debug)]
pub struct Frame {
    pub from: u64,
    pub data: Vec<u8>,
}

/// ブロードキャストチャネル容量。溢れたら遅い受信者は Lagged になり、
/// セッション側が接続を閉じて再同期させる（sync step1/2 で回復できるため安全）。
const BROADCAST_CAPACITY: usize = 256;

/// 1 つの文書が持つ awareness の記録（在席と、切断した client）の上限。初期の配信は
/// この件数までになる。接続ごとの上限（[`wire::MAX_AWARENESS_CLIENTS`]）の 4 接続分。
const MAX_DOCUMENT_AWARENESS: usize = 4 * wire::MAX_AWARENESS_CLIENTS;

/// プロセス内で共有するライブドキュメント。
pub struct LiveDoc {
    pub node_id: Uuid,
    /// ドキュメントのテナント（永続化はすべて tenant_id でも絞る・#815）。
    pub tenant_id: String,
    /// ドキュメント種（ファイル保存のシリアライズ形式を決める。None は保存を持たない）。
    kind: Option<DocKind>,
    /// Doc を内包する Awareness。ロックは同期区間のみ（await を跨いで保持しない）。
    awareness: RwLock<Awareness>,
    tx: broadcast::Sender<Frame>,
    /// 接続数（0 になったら hub がアンロードする）。
    conns: AtomicUsize,
    /// 最後の圧縮以降に追記した update 件数（[`COMPACT_EVERY`] で圧縮発火）。
    appended_since_compact: AtomicUsize,
    /// この LiveDoc が最後に永続化した update の seq（アンロード最終圧縮の削除上限に使う）。
    /// これを固定値で `compact` に渡すことで、アンロード中に別 LiveDoc の再 join/append が
    /// 進んでも、その新 seq を snapshot 外で削除して失う事故を防ぐ（`compact_latest` の
    /// `next_seq - 1` 再計算が起こしていたデータロスの修正）。
    last_persisted_seq: AtomicI64,
    /// メモリには適用したが log に残せなかった編集があるか（次の機会に snapshot へ残す）。
    unlogged: AtomicBool,
    /// ファイル保存（Task 11P.2/11.1）用の未保存状態。kind 無しのドキュメントでは使われない。
    dirty: DirtyState,
}

/// 未保存編集トラッキング（デバウンス保存の判定材料）。
#[derive(Default)]
struct DirtyState {
    dirty: AtomicBool,
    /// 最後の編集時刻。
    last_edit: Mutex<Option<Instant>>,
    /// 未保存編集の先頭時刻（SAVE_MAX 判定）。
    first_dirty: Mutex<Option<Instant>>,
    /// 保存の実行主体（最後に編集した人間/AI の AuthContext）。
    save_ctx: Mutex<Option<AuthContext>>,
}

impl LiveDoc {
    /// 永続状態から復元する（snapshot → 残 update の順に適用）。
    pub fn restore(
        node_id: Uuid,
        tenant_id: &str,
        kind: Option<DocKind>,
        persisted: &PersistedDoc,
    ) -> Result<Self, CollabError> {
        let doc = Doc::new();
        {
            let mut txn = doc.transact_mut();
            for bytes in persisted.snapshot.iter().chain(&persisted.updates) {
                apply_bytes(&mut txn, bytes)?;
            }
        }
        let (tx, _) = broadcast::channel(BROADCAST_CAPACITY);
        Ok(LiveDoc {
            node_id,
            tenant_id: tenant_id.to_string(),
            kind,
            awareness: RwLock::new(Awareness::new(doc)),
            tx,
            conns: AtomicUsize::new(0),
            appended_since_compact: AtomicUsize::new(persisted.updates.len()),
            // ロード時点の最終 seq（next_seq は「次に発番する」ので -1 が最後の実在 seq）。
            last_persisted_seq: AtomicI64::new(persisted.next_seq - 1),
            unlogged: AtomicBool::new(false),
            dirty: DirtyState::default(),
        })
    }

    /// ドキュメント種（ファイル保存を持たないセッションは None）。
    pub fn kind(&self) -> Option<DocKind> {
        self.kind
    }

    /// ブロードキャスト購読（接続ごと）。
    pub fn subscribe(&self) -> broadcast::Receiver<Frame> {
        self.tx.subscribe()
    }

    /// フレームを他接続へ配信する（受信者ゼロは正常＝単独編集）。
    pub fn broadcast(&self, from: u64, data: Vec<u8>) {
        let _ = self.tx.send(Frame { from, data });
    }

    pub fn conn_joined(&self) -> usize {
        self.conns.fetch_add(1, Ordering::SeqCst) + 1
    }

    pub fn conn_left(&self) -> usize {
        self.conns.fetch_sub(1, Ordering::SeqCst) - 1
    }

    pub fn conn_count(&self) -> usize {
        self.conns.load(Ordering::SeqCst)
    }

    /// 受信 update を Doc に適用する（デコード失敗＝敵対的入力は拒否）。
    pub fn apply_update_bytes(&self, payload: &[u8]) -> Result<(), CollabError> {
        let awareness = self.read_awareness()?;
        let mut txn = awareness.doc().transact_mut();
        apply_bytes(&mut txn, payload)
    }

    /// サーバ側 state vector（sync step1 送信用）。
    pub fn state_vector(&self) -> Result<StateVector, CollabError> {
        let awareness = self.read_awareness()?;
        let txn = awareness.doc().transact();
        Ok(txn.state_vector())
    }

    /// クライアント state vector との差分（sync step2 応答用）。
    pub fn diff(&self, sv: &StateVector) -> Result<Vec<u8>, CollabError> {
        let awareness = self.read_awareness()?;
        let txn = awareness.doc().transact();
        Ok(txn.encode_state_as_update_v1(sv))
    }

    /// 全状態を 1 update に merge したもの（snapshot 圧縮用）。
    pub fn full_state(&self) -> Result<Vec<u8>, CollabError> {
        self.diff(&StateVector::default())
    }

    /// awareness update を適用する（プレゼンス・カーソル。viewer にも許可）。
    ///
    /// 文書が持つ記録は [`MAX_DOCUMENT_AWARENESS`] まで。超える分の新しい client は、切断した
    /// client の記録を整理しても入らなければ取り込まない（編集はそのまま続けられる）。
    /// 返すのは取り込んだ分で、ほかの接続へはこれだけを配る。
    pub fn apply_awareness(
        &self,
        mut update: AwarenessUpdate,
    ) -> Result<AwarenessUpdate, CollabError> {
        let mut awareness = self.write_awareness()?;
        let known = |awareness: &Awareness, id| awareness.meta(id).is_some();
        let new = update.clients.keys();
        let new = new.filter(|id| !known(&awareness, **id)).count();
        if new > 0 {
            if awareness.iter().count() + new > MAX_DOCUMENT_AWARENESS {
                forget_departed(&mut awareness, None)?;
            }
            let mut room = MAX_DOCUMENT_AWARENESS.saturating_sub(awareness.iter().count());
            update.clients.retain(|id, _| {
                if known(&awareness, *id) {
                    return true;
                }
                let fits = room > 0;
                room = room.saturating_sub(1);
                fits
            });
        }
        awareness
            .apply_update(update.clone())
            .map_err(awareness_error)?;
        Ok(update)
    }

    /// 現在の全 awareness 状態（新規接続への初期配信用）。記録が空なら None。
    ///
    /// 切断した client の記録も含める。同じ `Awareness` のまま再接続したクライアントは、
    /// 切れていた間の離席をここで知る（件数は [`Self::remove_awareness_clients`] が抑える）。
    pub fn awareness_full(&self) -> Result<Option<AwarenessUpdate>, CollabError> {
        let awareness = self.read_awareness()?;
        let clients: Vec<_> = awareness.iter().map(|(id, _)| id).collect();
        if clients.is_empty() {
            return Ok(None);
        }
        awareness
            .update_with_clients(clients)
            .map(Some)
            .map_err(awareness_error)
    }

    /// 切断した接続が名乗っていた client 群の awareness を削除し、削除通知を返す。
    ///
    /// yrs は削除した client の記録（clock）を残す。遅れて届いた古い状態を退けるのと、
    /// 再接続したクライアントに離席を伝えるのに要るので、普段は残す。
    /// [`MAX_AWARENESS_CLIENTS`](wire::MAX_AWARENESS_CLIENTS) を超えたら、有効な状態と今回の
    /// 削除だけにする。
    pub fn remove_awareness_clients(
        &self,
        client_ids: &[yrs::block::ClientID],
    ) -> Result<Option<AwarenessUpdate>, CollabError> {
        if client_ids.is_empty() {
            return Ok(None);
        }
        let mut awareness = self.write_awareness()?;
        let known: Vec<_> = client_ids
            .iter()
            .copied()
            .filter(|id| awareness.meta(*id).is_some())
            .collect();
        for id in &known {
            awareness.remove_state(*id);
        }
        let removed = awareness
            .update_with_clients(known)
            .map_err(awareness_error)?;
        let gone = awareness.iter().filter(|(_, s)| s.data.is_none()).count();
        if gone > wire::MAX_AWARENESS_CLIENTS {
            forget_departed(&mut awareness, Some(&removed))?;
        }
        Ok((!removed.clients.is_empty()).then_some(removed))
    }

    /// update を「適用 → 追記 → （しきい値で）圧縮」まで済ませる。
    ///
    /// 順序と失敗時の扱い（重要）:
    /// - 適用（メモリ）→ DB 追記 → 圧縮。呼び出し側（session）はこの成功後に限り他接続へ
    ///   broadcast するため、「他クライアントは見たが未永続化」の update は作らない。
    /// - `append_update` 失敗時はメモリには適用済み・DB には未記録の乖離が一過性に生じるが、
    ///   本メソッドは `Err` を返し、session はそれを受けて**当該接続を切断**する
    ///   （[`crate::session`] の掃除経路）。切断＝最終接続なら [`Self::compact_now`] が
    ///   その時点の全メモリ状態（適用済み update を含む）を snapshot として永続化するため、
    ///   通常運用ではロスしない。残る唯一の窓は「圧縮前のプロセスクラッシュ」で、これは
    ///   best-effort として許容する（クライアントは再接続の sync step1/2 で回復）。
    /// - 圧縮自体も best-effort（失敗しても update は log にあり整合は崩れない）。
    ///
    /// 併せてノート保存のための dirty マークと実行主体を記録する。
    pub async fn apply_and_persist(
        &self,
        store: &DocStore,
        payload: &[u8],
        ctx: &AuthContext,
    ) -> Result<(), CollabError> {
        self.apply_update_bytes(payload)?;
        let author = ctx.principal().id.as_str();
        let seq = store
            .append_update(self.node_id, &self.tenant_id, payload, author)
            .await
            .inspect_err(|_| self.unlogged.store(true, Ordering::SeqCst))?;
        self.mark_dirty(ctx);
        self.appended(store, seq).await
    }

    /// 追記の成功を数え、しきい値か、log に残せなかった編集があるときに圧縮する。
    async fn appended(&self, store: &DocStore, seq: i64) -> Result<(), CollabError> {
        self.last_persisted_seq.store(seq, Ordering::SeqCst);
        let appended = self.appended_since_compact.fetch_add(1, Ordering::SeqCst) + 1;
        if appended as i64 >= COMPACT_EVERY || self.unlogged.load(Ordering::SeqCst) {
            self.appended_since_compact.store(0, Ordering::SeqCst);
            let snapshot = self.full_state()?;
            store
                .compact(self.node_id, &self.tenant_id, &snapshot, seq)
                .await?;
            self.unlogged.store(false, Ordering::SeqCst);
        }
        Ok(())
    }

    /// log に残せなかった編集を含む全状態を snapshot に残す。書けたときだけ成功を返す。
    async fn snapshot_unlogged(&self, store: &DocStore) -> Result<(), CollabError> {
        let upto = self.last_persisted_seq.load(Ordering::SeqCst);
        let snapshot = self.full_state()?;
        if !store
            .compact_unlogged(self.node_id, &self.tenant_id, &snapshot, upto)
            .await?
        {
            return Err(CollabError::InvalidUpdate(
                "snapshot が先に進んでいて編集を残せない".into(),
            ));
        }
        self.appended_since_compact.store(0, Ordering::SeqCst);
        self.unlogged.store(false, Ordering::SeqCst);
        Ok(())
    }

    /// アンロード前の最終圧縮（未圧縮 update を snapshot に畳む）。
    ///
    /// 呼び出し時点の全状態を snapshot にし、発番済み seq 全てを消し込む
    /// （アンロード時＝新規 update が来ない前提で hub が直列に呼ぶ）。
    pub async fn compact_now(&self, store: &DocStore) -> Result<(), CollabError> {
        if self.unlogged.load(Ordering::SeqCst) {
            return self.snapshot_unlogged(store).await;
        }
        if self.appended_since_compact.swap(0, Ordering::SeqCst) == 0 {
            return Ok(());
        }
        // 削除上限はこの LiveDoc が最後に永続化した seq に固定する（DB の next_seq を
        // その場で読み直さない）。アンロード中に別 LiveDoc が再 join して新しい seq を
        // append しても、その新 update を snapshot 外で消して失う事故を防ぐ。
        let upto_seq = self.last_persisted_seq.load(Ordering::SeqCst);
        let snapshot = self.full_state()?;
        store
            .compact(self.node_id, &self.tenant_id, &snapshot, upto_seq)
            .await
    }

    // --- ファイル保存トラッキング（Task 11P.2/11.1）---

    /// 未保存編集をマークする（保存の実行主体を最後の編集者で更新）。
    pub fn mark_dirty(&self, ctx: &AuthContext) {
        let now = Instant::now();
        if let Ok(mut last) = self.dirty.last_edit.lock() {
            *last = Some(now);
        }
        if let Ok(mut first) = self.dirty.first_dirty.lock() {
            first.get_or_insert(now);
        }
        if let Ok(mut save_ctx) = self.dirty.save_ctx.lock() {
            *save_ctx = Some(ctx.clone());
        }
        self.dirty.dirty.store(true, Ordering::SeqCst);
    }

    /// 保存条件（アイドル or 最大滞留）を満たしているか。
    pub fn should_save(&self, idle: std::time::Duration, max: std::time::Duration) -> bool {
        if !self.dirty.dirty.load(Ordering::SeqCst) {
            return false;
        }
        let now = Instant::now();
        let idle_ok = self
            .dirty
            .last_edit
            .lock()
            .ok()
            .and_then(|g| *g)
            .is_some_and(|t| now.duration_since(t) >= idle);
        let max_ok = self
            .dirty
            .first_dirty
            .lock()
            .ok()
            .and_then(|g| *g)
            .is_some_and(|t| now.duration_since(t) >= max);
        idle_ok || max_ok
    }

    /// dirty を消費して保存主体を取り出す（dirty でなければ None）。
    pub fn take_dirty(&self) -> Option<AuthContext> {
        if !self.dirty.dirty.swap(false, Ordering::SeqCst) {
            return None;
        }
        if let Ok(mut first) = self.dirty.first_dirty.lock() {
            *first = None;
        }
        self.dirty.save_ctx.lock().ok().and_then(|g| g.clone())
    }

    /// 現在の内容を正規化 md（frontmatter 付き）へシリアライズする。
    pub fn to_markdown(&self) -> Result<String, CollabError> {
        let awareness = self.read_awareness()?;
        Ok(crate::note::doc_to_markdown(awareness.doc()))
    }

    /// ドキュメント種に応じたファイル保存形式へシリアライズする（kind 無しは Err）。
    pub fn serialize_content(&self) -> Result<String, CollabError> {
        let awareness = self.read_awareness()?;
        match self.kind {
            Some(DocKind::Note) => Ok(crate::note::doc_to_markdown(awareness.doc())),
            Some(DocKind::Slide) => Ok(crate::slide::doc_to_slide_json(awareness.doc())),
            None => Err(CollabError::InvalidUpdate(
                "このドキュメント種はファイル保存を持たない".into(),
            )),
        }
    }

    /// ファイル内容をドキュメント種に応じて**全置換**で取り込む（外部書込のインポート）。
    pub fn import_content(&self, content: &str) -> Result<(), CollabError> {
        let awareness = self.read_awareness()?;
        match self.kind {
            Some(DocKind::Note) => {
                crate::note::import_markdown(awareness.doc(), content);
                Ok(())
            }
            Some(DocKind::Slide) => crate::slide::import_slide_json(awareness.doc(), content),
            None => Err(CollabError::InvalidUpdate(
                "このドキュメント種はインポートを持たない".into(),
            )),
        }
    }

    /// AI 編集オペを共有ドキュメントに適用し、生成された update（差分）と適用結果を返す
    /// （Task 11P.4）。トランザクション origin を AI にして人間編集と区別する。返した
    /// update は呼び出し側が永続化＋ブロードキャストする（人間の update と同じ経路）。
    ///
    /// **全部適用するか、何も適用しない**（#886）。先に写しで試し、1 つでも適用できない操作が
    /// あれば共有ドキュメントは変えずに理由を返す（`applied == 0`・update は空）。一部だけ
    /// 適用して失敗を返すと、AI が同じ ops を送り直して適用済みの分が二重に入る。
    pub fn apply_ai_edit(
        &self,
        ops: &[crate::note::EditOp],
        mode: crate::note::EditMode,
    ) -> Result<(Vec<u8>, crate::note::EditReport), CollabError> {
        let awareness = self.read_awareness()?;
        let doc = awareness.doc();
        // 写し（別の client id）で試し、全部通ったら写しで作った update をそのまま共有
        // ドキュメントへ取り込む。試しと本番を別々に適用すると、その間に入った人の編集で
        // 本番だけが一部失敗しうる。取り込みは CRDT のマージなので、人の編集とも収束する。
        let trial = Doc::new();
        let base = {
            let full = doc
                .transact()
                .encode_state_as_update_v1(&StateVector::default());
            let mut txn = trial.transact_mut();
            apply_bytes(&mut txn, &full)?;
            txn.state_vector()
        };
        let report = {
            let fragment = trial.get_or_insert_xml_fragment(crate::note::yjs_map::FRAGMENT_NAME);
            let meta = trial.get_or_insert_map(crate::note::yjs_map::META_MAP_NAME);
            let mut txn = trial.transact_mut();
            crate::note::ai_edit::apply_ops(&mut txn, &fragment, &meta, ops, mode)
        };
        if !report.skipped.is_empty() {
            return Ok((
                Vec::new(),
                crate::note::EditReport {
                    applied: 0,
                    skipped: report.skipped,
                },
            ));
        }
        let update = trial.transact().encode_state_as_update_v1(&base);
        {
            let mut txn = doc.transact_mut_with(crate::note::AI_ORIGIN);
            apply_bytes(&mut txn, &update)?;
        }
        Ok((update, report))
    }

    /// AI 編集オペ（スライド版）を共有ドキュメントに適用する（Task 11.3・apply_ai_edit と同型）。
    pub fn apply_ai_slide_edit(
        &self,
        ops: &[crate::slide::SlideEditOp],
    ) -> Result<(Vec<u8>, crate::note::EditReport), CollabError> {
        let awareness = self.read_awareness()?;
        let doc = awareness.doc();
        let slides = doc.get_or_insert_array(crate::slide::yjs_doc::SLIDES_ARRAY_NAME);
        let meta = doc.get_or_insert_map(crate::note::yjs_map::META_MAP_NAME);
        let before = doc.transact().state_vector();
        let report = {
            let mut txn = doc.transact_mut_with(crate::note::AI_ORIGIN);
            crate::slide::ai_edit::apply_ops(&mut txn, &slides, &meta, ops)
        };
        let update = doc.transact().encode_state_as_update_v1(&before);
        Ok((update, report))
    }

    /// AI 由来の update を「追記（DB）→（しきい値で）圧縮」する（適用は済んでいる前提）。
    /// dirty マークも付け、デバウンス保存で md へ落ちるようにする。
    pub async fn persist_ai_update(
        &self,
        store: &DocStore,
        update: &[u8],
        ctx: &AuthContext,
    ) -> Result<(), CollabError> {
        // 適用はメモリに済んでいるため、追記の成否に関わらず先に dirty を立てる
        // （追記失敗時もデバウンス保存がファイルへ回収し、編集が黙って消えない）。
        self.mark_dirty(ctx);
        let author = format!("ai:{}", ctx.principal().id);
        let seq = match store
            .append_update(self.node_id, &self.tenant_id, update, &author)
            .await
        {
            Ok(seq) => seq,
            Err(e) => {
                // update log に残せなかった編集は再ロードで消える（snapshot+log 再生に
                // 含まれない）ため、全状態 snapshot へ残せたときだけ成功を返す。
                self.unlogged.store(true, Ordering::SeqCst);
                return self.snapshot_unlogged(store).await.map_err(|_| e);
            }
        };
        self.appended(store, seq).await
    }

    /// md 全文を全置換で取り込む（外部書込のインポート・Task 11P.2 単方向規約）。
    pub fn import_markdown(&self, markdown: &str) -> Result<(), CollabError> {
        let awareness = self.read_awareness()?;
        crate::note::import_markdown(awareness.doc(), markdown);
        Ok(())
    }

    fn read_awareness(&self) -> Result<std::sync::RwLockReadGuard<'_, Awareness>, CollabError> {
        self.awareness
            .read()
            .map_err(|_| CollabError::InvalidUpdate("awareness lock poisoned".into()))
    }

    fn write_awareness(&self) -> Result<std::sync::RwLockWriteGuard<'_, Awareness>, CollabError> {
        self.awareness
            .write()
            .map_err(|_| CollabError::InvalidUpdate("awareness lock poisoned".into()))
    }
}

/// 切断した client の記録を捨てる（`keep` の分は残す）。消す手段が yrs に無いので、有効な状態
/// だけを移した新しい [`Awareness`] に差し替える。
fn forget_departed(
    awareness: &mut Awareness,
    keep: Option<&AwarenessUpdate>,
) -> Result<(), CollabError> {
    let mut fresh = Awareness::new(awareness.doc().clone());
    let active = awareness.update().map_err(awareness_error)?;
    fresh.apply_update(active).map_err(awareness_error)?;
    if let Some(keep) = keep {
        fresh.apply_update(keep.clone()).map_err(awareness_error)?;
    }
    *awareness = fresh;
    Ok(())
}

// map_err に渡すため値で受ける。
#[allow(clippy::needless_pass_by_value)]
fn awareness_error(e: yrs::sync::awareness::Error) -> CollabError {
    CollabError::InvalidUpdate(format!("awareness: {e}"))
}

/// yrs update v1 バイト列をトランザクションに適用する（不正入力は拒否・fail-closed）。
///
/// update を読む入口はここだけにする（受信・保存済みの復元・AI 編集のどれも同じ検査を通る）。
fn apply_bytes(txn: &mut yrs::TransactionMut<'_>, payload: &[u8]) -> Result<(), CollabError> {
    wire::check_update(payload)?;
    let update =
        Update::decode_v1(payload).map_err(|e| CollabError::InvalidUpdate(e.to_string()))?;
    txn.apply_update(update)
        .map_err(|e| CollabError::InvalidUpdate(e.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use yrs::block::ClientID;
    use yrs::sync::awareness::AwarenessUpdateEntry;

    fn state(client: u64) -> AwarenessUpdate {
        let entry = AwarenessUpdateEntry {
            clock: 1,
            json: "{}".into(),
        };
        AwarenessUpdate {
            clients: [(ClientID::new(client), entry)].into(),
        }
    }

    fn live() -> LiveDoc {
        let persisted = PersistedDoc {
            snapshot: None,
            snapshot_seq: 0,
            next_seq: 1,
            updates: Vec::new(),
            saved_node_version: None,
            pending_save: false,
        };
        LiveDoc::restore(Uuid::nil(), "t", None, &persisted).expect("restore")
    }

    fn come_and_go(live: &LiveDoc, client: u64) {
        live.apply_awareness(state(client)).expect("参加");
        let removed = live
            .remove_awareness_clients(&[ClientID::new(client)])
            .expect("離脱")
            .expect("削除の通知");
        assert_eq!(&*removed.clients[&ClientID::new(client)].json, "null");
    }

    /// 在席している client。
    fn present(live: &LiveDoc) -> Vec<u64> {
        let awareness = live.read_awareness().expect("lock");
        let active = awareness.iter().filter(|(_, s)| s.data.is_some());
        active.map(|(id, _)| id.get()).collect()
    }

    #[test]
    fn 切断した_client_の記録は上限までしか残らない() {
        let max = wire::MAX_AWARENESS_CLIENTS;
        let live = live();
        live.apply_awareness(state(1)).expect("在席");
        let records = || live.read_awareness().expect("lock").iter().count();
        for client in 0..max as u64 {
            come_and_go(&live, client + 2);
        }
        assert_eq!(records(), 1 + max, "上限までは残す");
        come_and_go(&live, max as u64 + 2);
        assert_eq!(records(), 2, "超えたら在席と今回の削除だけにする");
        assert_eq!(present(&live), [1], "在席は残る");
        let full = live.awareness_full().expect("full").expect("記録あり");
        let kept = &state(1).clients[&ClientID::new(1)];
        assert_eq!(&full.clients[&ClientID::new(1)], kept, "clock も変わらない");
    }

    #[test]
    fn 文書の_awareness_は上限までしか持たない() {
        let max = MAX_DOCUMENT_AWARENESS as u64;
        let live = live();
        come_and_go(&live, max + 1);
        for client in 0..max {
            let taken = live.apply_awareness(state(client)).expect("参加");
            assert_eq!(taken.clients.len(), 1, "切断した分を整理して上限まで入る");
        }
        let taken = live.apply_awareness(state(max)).expect("参加");
        assert!(taken.clients.is_empty(), "超えた分は取り込まない");
        assert_eq!(
            live.awareness_full()
                .expect("full")
                .expect("在席あり")
                .clients
                .len(),
            MAX_DOCUMENT_AWARENESS
        );
        // 在席している client の更新と、空いた後の参加は通る。
        assert_eq!(
            live.apply_awareness(state(0)).expect("更新").clients.len(),
            1
        );
        live.remove_awareness_clients(&[ClientID::new(0)])
            .expect("離脱");
        assert_eq!(
            live.apply_awareness(state(max))
                .expect("参加")
                .clients
                .len(),
            1
        );
        // 取り込まなかった client の離脱は、何も配らない。
        let unknown = [ClientID::new(max + 9)];
        assert!(live
            .remove_awareness_clients(&unknown)
            .expect("離脱")
            .is_none());
    }

    #[test]
    fn 切断した_client_の古い状態は遅れて届いても戻らない() {
        let live = live();
        come_and_go(&live, 2);
        live.apply_awareness(state(2)).expect("遅れて届いた状態");
        assert!(present(&live).is_empty());
        // 記録を整理した直後でも、今回切断した分は戻らない。
        let last = wire::MAX_AWARENESS_CLIENTS as u64 + 2;
        for client in 3..=last {
            come_and_go(&live, client);
        }
        live.apply_awareness(state(last)).expect("遅れて届いた状態");
        assert!(present(&live).is_empty());
    }
}
