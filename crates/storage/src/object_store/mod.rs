//! `ObjectStore` トレイト（差し替え点）と S3 互換実装（RustFS 等）。
//!
//! バイトの実体はこのトレイト裏に閉じ込め、cloud/onprem の差（S3 互換↔GCS）を
//! 実装差し替えで吸収する（docs/design.md §3.1）。Phase 1 は **presigned URL 方式**:
//! バイトはクライアント↔オブジェクトストア直で転送し、StorageService は presigned URL の
//! 発行（認可・監査つき）と server-side のメタ操作（copy/head/delete）だけを担う（PIT-6）。

use std::time::Duration;

pub mod s3;

#[cfg(test)]
mod delete_lint_tests;

pub use s3::{S3Config, S3ObjectStore};

#[derive(Debug, thiserror::Error)]
pub enum ObjectStoreError {
    #[error("オブジェクトが存在しません: {0}")]
    NotFound(String),
    #[error("オブジェクトストアのエラー: {0}")]
    Backend(String),
    #[error("presigned URL 発行に失敗: {0}")]
    Presign(String),
}

/// オブジェクトストア（content-addressed blob の置き場）の抽象。
///
/// 直アクセス禁止の不変条件を守るため、これを公開するのは StorageService のみ。
#[async_trait::async_trait]
pub trait ObjectStore: Send + Sync {
    /// バケットの存在（と CORS）を保証する。起動時に一度呼ぶ。
    async fn ensure_bucket(&self) -> Result<(), ObjectStoreError>;

    /// アップロード用 presigned PUT URL を発行する（staging キー宛て）。
    /// `content_length` を署名に含め、クライアントが宣言サイズと異なるバイト数を
    /// アップロードできないように束縛する（巨大オブジェクトの押し込みを防ぐ）。
    async fn presign_put(
        &self,
        key: &str,
        ttl: Duration,
        content_length: i64,
    ) -> Result<String, ObjectStoreError>;

    /// ダウンロード用 presigned GET URL を発行する。
    /// `filename`/`content_type` は response ヘッダ上書き（ブラウザ DL の挙動制御）。
    async fn presign_get(
        &self,
        key: &str,
        ttl: Duration,
        filename: Option<&str>,
        content_type: Option<&str>,
    ) -> Result<String, ObjectStoreError>;

    /// **内部エンドポイント**で署名したダウンロード presigned GET URL を発行する。
    ///
    /// ingestion-worker 等、同一ネットワーク内のサービスが blob を読む用途。
    /// ブラウザ向けの [`presign_get`](Self::presign_get) は公開エンドポイントで署名する
    /// ため、コンテナ内からは到達できない。TTL は短く保ち、発行経路は
    /// `IndexerStorage`（インデクサ専用ファサード）に閉じる。
    async fn presign_get_internal(
        &self,
        key: &str,
        ttl: Duration,
    ) -> Result<String, ObjectStoreError>;

    /// オブジェクトを server-side で読み、`(sha256 hex, バイト数)` を返す（finalize の再ハッシュ用）。
    /// 内容を逐次読みしながらハッシュするため、巨大ファイルでもメモリに載せきらない。
    /// 対象が存在しない場合は [`ObjectStoreError::NotFound`]。
    async fn read_and_hash(&self, key: &str) -> Result<(String, u64), ObjectStoreError>;

    /// バイト列を server-side で直接書き込む（**内部書き込み専用**・Task 4.12 Stage A）。
    ///
    /// サンドボックス成果物など「サーバ内で既にバイトを所持している」経路のためのもので、
    /// クライアントのアップロードは従来どおり presigned PUT（PIT-6）を使う。呼び出しは
    /// `StorageService` の internal_io（認可・監査つき）に閉じ、サイズはそこで有界化する。
    async fn put_object(
        &self,
        key: &str,
        bytes: Vec<u8>,
        content_type: &str,
    ) -> Result<(), ObjectStoreError>;

    /// オブジェクトを server-side で読み戻す（**内部読み取り専用**・Task 4.12 Stage A）。
    ///
    /// 呼び出しは `StorageService` の internal_io（認可・監査・サイズ上限つき）に閉じる。
    /// 対象が存在しない場合は [`ObjectStoreError::NotFound`]。
    async fn get_object(&self, key: &str) -> Result<Vec<u8>, ObjectStoreError>;

    /// オブジェクトの存在確認。
    async fn exists(&self, key: &str) -> Result<bool, ObjectStoreError>;

    /// server-side copy（staging → content-addressed への昇格。バイトはアプリを通らない）。
    async fn copy(&self, src_key: &str, dst_key: &str) -> Result<(), ObjectStoreError>;

    /// オブジェクトを削除する（staging の後始末・blob GC）。
    async fn delete(&self, key: &str) -> Result<(), ObjectStoreError>;

    /// prefix 配下のオブジェクトキーを 1 ページ列挙する（テナント撤去/移行用・SAAS.2）。
    ///
    /// `continuation` は前回応答の続き（`None` で先頭から）。返り値は
    /// `(キー列, 次の continuation)`。次が `None` なら末尾。実装は 1 ページ 1000 件程度を
    /// 上限とし、全件を一度にメモリへ載せない。
    async fn list_prefix(
        &self,
        prefix: &str,
        continuation: Option<&str>,
    ) -> Result<(Vec<String>, Option<String>), ObjectStoreError>;

    /// 複数キーをまとめて削除する（テナント撤去用）。存在しないキーは無視（冪等）。
    async fn delete_batch(&self, keys: &[String]) -> Result<(), ObjectStoreError>;
}
