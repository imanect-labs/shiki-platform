//! 監査ログ基盤（Task 1.9）。
//!
//! 全データ操作と認可判定（who/what/object/decision/trace_id）を append-only に記録する。
//! 実データを変える操作の行は `prev_hash`/`entry_hash` でハッシュチェーンに連結し（会話の操作やワークフローの実行の
//! 開始など、数が多く組織ごとのロックを待たせられないものは連結しない）、
//! [`crate::audit_chain`] で先頭からたどって検証できる（#828）。鍵も外部アンカーも無いので、
//! DB に書き込める者がチェーンを丸ごと計算し直す改竄は検知できない（PIT-12）。
//! trace_id は OTel と共有し Langfuse 突合の土台とする。

use std::time::Duration;

use authz::AuthContext;
use chrono::{DateTime, SubsecRound, Utc};
use serde_json::Value;
use sha2::{Digest, Sha256};
use sqlx::{PgConnection, PgPool};

pub use crate::audit_action::{AuditAction, AuditCategory};
use crate::audit_trail::{self, AuditTrail};
use crate::error::StorageError;

/// 認可判定の結果（記録用）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Decision {
    Allow,
    Deny,
}

impl Decision {
    fn as_str(self) -> &'static str {
        match self {
            Decision::Allow => "allow",
            Decision::Deny => "deny",
        }
    }
}

/// 1 件の監査エントリ（記録対象の正規化フィールド）。
pub struct AuditEntry<'a> {
    pub action: AuditAction,
    pub object_type: &'a str,
    pub object_id: &'a str,
    pub decision: Decision,
    pub trace_id: Option<&'a str>,
    pub metadata: Value,
}

/// 監査レコーダ。txn 内（書込系）でも単独（読取/deny 系）でも記録できる。
#[derive(Clone)]
pub struct AuditRecorder {
    db: PgPool,
}

impl AuditRecorder {
    pub fn new(db: PgPool) -> Self {
        AuditRecorder { db }
    }

    /// 同じ接続プールで監査ログを読む窓口（#634）。書き込みとは型を分ける。
    pub fn viewer(&self) -> crate::audit_view::AuditViewer {
        crate::audit_view::AuditViewer::new(self.db.clone())
    }

    /// 同じ接続プールで保持期間を扱う窓口（#831）。
    pub fn retention(&self) -> crate::audit_retention::AuditRetention {
        crate::audit_retention::AuditRetention::new(self.db.clone())
    }

    /// 同じ接続プールでハッシュチェーンを検証する窓口（#828）。
    pub fn chain_verifier(&self) -> crate::audit_chain::AuditChainVerifier {
        crate::audit_chain::AuditChainVerifier::new(self.db.clone())
    }

    /// 専用トランザクションで 1 件記録する（読取/deny 経路用）。**チェーンしない**:
    /// 読取（URL 発行・メタ取得）や deny まで per-org の単一ロックに乗せると、読取主体の org の
    /// スループットが監査 insert の直列実行で頭打ちになるため、これらは prev_hash 連結も
    /// advisory ロックも行わず並行記録する（改竄チェーンは実データ変更操作のみ・PIT-12 は honest）。
    pub async fn record(
        &self,
        ctx: &AuthContext,
        entry: AuditEntry<'_>,
    ) -> Result<(), StorageError> {
        self.record_in_own_tx(ctx, entry, Chain::No, None).await
    }

    /// 専用トランザクションで 1 件記録し、**ハッシュチェーンにつなぐ**（[`Self::record`] の対）。
    ///
    /// 実データを変える操作のうち、変更そのものが Postgres の外（OpenFGA のタプル・別クレートの
    /// ストア）にあって同じトランザクションに乗せられない呼び手のための口。変更と監査が別の
    /// コミットになるので原子的ではない（変更の成功を見届けてから呼ぶ）。同じ txn で残せる
    /// 呼び手は [`record_on`] に `Chain::Yes` を渡す。
    pub async fn record_chained(
        &self,
        ctx: &AuthContext,
        entry: AuditEntry<'_>,
    ) -> Result<(), StorageError> {
        self.record_in_own_tx(ctx, entry, Chain::Yes, None).await
    }

    /// [`Self::record_chained`] と同じだが、`limit` までに書けなければ諦めて `Err` を返す。
    ///
    /// 取り消せない変更（外部のセッションの失効など）が済んだ後に使う。チェーンのロックや DB の接続を待つうちに
    /// リクエストの期限を過ぎると、済んだ操作が失敗として返ってしまう。
    pub async fn record_chained_within(
        &self,
        ctx: &AuthContext,
        entry: AuditEntry<'_>,
        limit: Duration,
    ) -> Result<(), StorageError> {
        // 1 ミリ秒に満たなければ始めない（DB の `lock_timeout` は 0 だと無制限になる）。
        if limit.as_millis() == 0 {
            return Err(StorageError::Integrity(
                "監査を書く時間が残っていません".into(),
            ));
        }
        // 待ちを DB の側でも打ち切る（こちらだけが諦めると、接続がロックを待ったまま残る）。
        let write = self.record_in_own_tx(ctx, entry, Chain::Yes, Some(limit));
        tokio::time::timeout(limit, write)
            .await
            .unwrap_or_else(|_| {
                Err(StorageError::Integrity(
                    "監査を期限内に書けませんでした".into(),
                ))
            })
    }

    /// 専用のトランザクションで 1 件書く。リクエストの入れ物には、**コミットできてから**入れる（INSERT の後の
    /// コミットの失敗を、記録済みと数えない）。
    async fn record_in_own_tx(
        &self,
        ctx: &AuthContext,
        entry: AuditEntry<'_>,
        chain: Chain,
        lock_timeout: Option<Duration>,
    ) -> Result<(), StorageError> {
        let (action, decision) = (entry.action, entry.decision);
        let mut tx = self.db.begin().await?;
        if let Some(limit) = lock_timeout {
            sqlx::query("SELECT pg_catalog.set_config('lock_timeout', $1, true)")
                .bind(format!("{}ms", limit.as_millis()))
                .execute(&mut *tx)
                .await?;
        }
        AuditTrail::new()
            .scope(record_on(&mut tx, ctx, entry, chain))
            .await?;
        tx.commit().await?;
        audit_trail::note(action, decision);
        Ok(())
    }
}

/// 監査エントリをハッシュチェーンに連結するか。実データ変更操作のみ `Yes`。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Chain {
    Yes,
    No,
}

/// `tenant_id` ＋ `org` のハッシュチェーンを、このトランザクションの間ロックする（advisory xact lock）。
///
/// キーは **64bit**（`hashtextextended`・#816）。旧実装の `hashtext` は 32bit で、フルプールで
/// テナント×org の組が増えると誕生日衝突で**無関係なテナント同士が互いの監査書込を待つ**
/// （約 7.7 万組で衝突確率 50%）。`audit_chain:` 接頭辞は他の bigint advisory lock
/// （`share_link:` 等）とキーを分けるため。
/// ⚠️ 旧版（32bit キー）と混在して動く間は、同じ (tenant, org) を新旧が別キーでロックするため
/// 直列化されず、chained 行が同じ prev_hash を指して**チェーンが分岐し得る**。このリリースは
/// **旧バイナリと並走させず非ローリングで切り替える**（docs/guides/tenant-ops.md「アップグレード時の注意」）。
pub(crate) async fn lock_chain(
    conn: &mut sqlx::PgConnection,
    tenant_id: &str,
    org: &str,
) -> Result<(), StorageError> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended('audit_chain:' || $1, 0))")
        .bind(format!("{tenant_id}|{org}"))
        .execute(&mut *conn)
        .await?;
    Ok(())
}

/// 既存のトランザクション上で 1 件記録する（書込系は同一 txn で原子的に残す）。
///
/// `chain == Yes` のときのみ per-org の advisory xact ロックを取り、`prev_hash` で直前エントリに
/// 連結する（ハッシュチェーン）。これは finalize/update/delete/restore など**実データ変更操作**に
/// 限定し、読取/URL 発行/deny は `Chain::No` で並行記録してロック競合を避ける。
pub async fn record_on(
    conn: &mut PgConnection,
    ctx: &AuthContext,
    entry: AuditEntry<'_>,
    chain: Chain,
) -> Result<(), StorageError> {
    let chained = chain == Chain::Yes;
    // チェーン対象のみ **tenant_id + org 単位**で直列化し、直前の **chained 行** に連結する
    // （未チェーンの読取/deny 行は跨いで無視する）。SaaS の共用プール Postgres でも
    // ハッシュチェーンをテナント内に閉じる（同一 org を複数テナントが共有しても越境連結しない・SAAS.1）。
    // ロックは `lock_chain`（64bit キー・#816）。保持期間の削除（#831）も同じキーで直列化する。
    let prev_hash: Option<String> =
        if chained {
            lock_chain(&mut *conn, ctx.tenant_id(), ctx.org()).await?;
            let last: Option<Option<String>> = sqlx::query_scalar(
                "SELECT entry_hash FROM audit_log \
             WHERE tenant_id = $1 AND org = $2 AND chained ORDER BY id DESC LIMIT 1",
            )
            .bind(ctx.tenant_id())
            .bind(ctx.org())
            .fetch_optional(&mut *conn)
            .await?;
            match last {
                Some(hash) => hash,
                // 連結行が 1 件も無い: 保持期間で全部消したチェーンなら、消した最後の行（境目）に
                // つなぐ（#831）。境目も無ければチェーンの先頭（prev なし）。
                None => sqlx::query_scalar(
                    "SELECT anchor_hash FROM audit_chain_anchor WHERE tenant_id = $1 AND org = $2",
                )
                .bind(ctx.tenant_id())
                .bind(ctx.org())
                .fetch_optional(&mut *conn)
                .await?,
            }
        } else {
            None
        };

    let metadata_str = entry.metadata.to_string();
    // ハッシュに入れる metadata は、連結行では **Postgres が jsonb として表記した文字列**にする（#828）。
    // serde_json の表記は jsonb を往復すると変わることがある（`1e16` が整数の桁に展開される・
    // キーの並び・空白）ので、記録時も検証時も同じ `::jsonb::text` を使う。連結しない行は検証しない
    // ので、往復を省いて serde_json の表記のまま計算する。
    let hashed_metadata = if chained {
        sqlx::query_scalar::<_, String>("SELECT $1::jsonb::text")
            .bind(&metadata_str)
            .fetch_one(&mut *conn)
            .await?
    } else {
        metadata_str.clone()
    };
    // 作成時刻もハッシュに入れる（#828）。DB の既定値ではなくここで決め、マイクロ秒に丸めて
    // そのまま保存する（timestamptz の精度と揃え、検証で同じ値を作り直せるようにする）。
    let created_at = Utc::now().trunc_subsecs(6);
    let entry_hash = entry_hash(&HashInput {
        version: HASH_VERSION,
        prev_hash: prev_hash.as_deref(),
        tenant_id: ctx.tenant_id(),
        org: ctx.org(),
        actor: &ctx.principal().id,
        action: entry.action.as_str(),
        object_type: entry.object_type,
        object_id: entry.object_id,
        decision: entry.decision.as_str(),
        trace_id: entry.trace_id,
        metadata: &hashed_metadata,
        created_at,
    });

    sqlx::query(
        "INSERT INTO audit_log \
         (tenant_id, org, actor, action, object_type, object_id, decision, trace_id, metadata, chained, prev_hash, entry_hash, created_at, hash_version) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9::jsonb, $10, $11, $12, $13, $14)",
    )
    .bind(ctx.tenant_id())
    .bind(ctx.org())
    .bind(&ctx.principal().id)
    .bind(entry.action.as_str())
    .bind(entry.object_type)
    .bind(entry.object_id)
    .bind(entry.decision.as_str())
    .bind(entry.trace_id)
    .bind(&metadata_str)
    .bind(chained)
    .bind(prev_hash.as_deref())
    .bind(&entry_hash)
    .bind(created_at)
    .bind(HASH_VERSION)
    .execute(&mut *conn)
    .await?;
    audit_trail::note(entry.action, entry.decision);
    Ok(())
}

/// 人のリクエストではない処理（掃除・自動実行・運用者の操作）の記録者として、監査に渡す文脈を作る。
///
/// `actor` は監査の actor にそのまま載る（掃除なら `system:<名前>`）。権限の確認には使わない。
pub fn actor_ctx(tenant_id: &str, org: &str, actor: &str) -> Result<AuthContext, StorageError> {
    crate::service::system_ctx(tenant_id, org, actor)
}

/// 新しく記録する行のハッシュの版（#828）。
///
/// - 1: `sha256(prev_hash | tenant_id | org | actor | action | object_type | object_id | decision | trace_id | metadata)`
///   （#828 より前の行。作成時刻を含まない）
/// - 2: 1 の末尾に `| v2 | created_at（UNIX マイクロ秒）` を足したもの。metadata は Postgres の
///   `jsonb::text` の表記（版 1 は serde_json の表記）
pub const HASH_VERSION: i16 = 2;

/// ハッシュの入力（記録と検証で同じものを使う）。
#[derive(Debug, Clone, Copy)]
pub struct HashInput<'a> {
    pub version: i16,
    pub prev_hash: Option<&'a str>,
    pub tenant_id: &'a str,
    pub org: &'a str,
    pub actor: &'a str,
    pub action: &'a str,
    pub object_type: &'a str,
    pub object_id: &'a str,
    pub decision: &'a str,
    pub trace_id: Option<&'a str>,
    /// metadata の文字列（版 2 は Postgres の `jsonb::text`、版 1 は serde_json の既定の表記）。
    pub metadata: &'a str,
    pub created_at: DateTime<Utc>,
}

/// `entry_hash`。決定的（テスト可能）。版 1 は作成時刻を含まない。
pub fn entry_hash(h: &HashInput<'_>) -> String {
    let mut hasher = Sha256::new();
    hasher.update(h.prev_hash.unwrap_or("").as_bytes());
    for field in [
        h.tenant_id,
        h.org,
        h.actor,
        h.action,
        h.object_type,
        h.object_id,
        h.decision,
        h.trace_id.unwrap_or(""),
        h.metadata,
    ] {
        hasher.update(b"|");
        hasher.update(field.as_bytes());
    }
    if h.version >= 2 {
        hasher.update(b"|v2|");
        hasher.update(h.created_at.timestamp_micros().to_string().as_bytes());
    }
    hex::encode(hasher.finalize())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input(version: i16) -> HashInput<'static> {
        HashInput {
            version,
            prev_hash: Some("prev"),
            tenant_id: "default",
            org: "acme",
            actor: "alice",
            action: AuditAction::FileUploadFinalize.as_str(),
            object_type: "file",
            object_id: "f1",
            decision: Decision::Allow.as_str(),
            trace_id: Some("trace-1"),
            metadata: "{}",
            created_at: DateTime::from_timestamp_micros(1_792_000_000_123_456).unwrap_or_default(),
        }
    }

    #[test]
    fn entry_hash_is_deterministic() {
        assert_eq!(entry_hash(&input(2)), entry_hash(&input(2)));
        assert_eq!(entry_hash(&input(2)).len(), 64);
    }

    #[test]
    fn entry_hash_chains_on_prev_and_covers_fields() {
        let base = entry_hash(&input(2));
        let mut h = input(2);
        h.prev_hash = None;
        // prev が変われば hash も変わる（チェーンが効く）。
        assert_ne!(entry_hash(&h), base);
        let mut h = input(2);
        h.decision = Decision::Deny.as_str();
        assert_ne!(entry_hash(&h), base);
        let mut h = input(2);
        h.metadata = r#"{"k":1}"#;
        assert_ne!(entry_hash(&h), base);
    }

    #[test]
    fn v2_covers_created_at_but_v1_does_not() {
        let mut later = input(2);
        later.created_at += chrono::Duration::microseconds(1);
        assert_ne!(
            entry_hash(&later),
            entry_hash(&input(2)),
            "時刻の書き換えを検知する"
        );
        let mut later_v1 = input(1);
        later_v1.created_at += chrono::Duration::seconds(10);
        assert_eq!(
            entry_hash(&later_v1),
            entry_hash(&input(1)),
            "版 1 は時刻を含まない"
        );
        assert_ne!(entry_hash(&input(1)), entry_hash(&input(2)));
    }
}
