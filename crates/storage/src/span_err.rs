//! span へのエラー記録（`#[instrument(err)]` の代わり）。
//!
//! `err` はエラーの Display をそのまま span に載せる。ObjectStore のキーや OpenFGA の応答本文、
//! DB のエラー文言などの生の文字列をトレース・ログへ出さないよう、**エラーの種別だけ**を ERROR
//! イベントとして記録する（ERROR イベントで span は error 状態になる）。

use crate::{error::StorageError, object_store::ObjectStoreError};

fn object_store_kind(e: &ObjectStoreError) -> &'static str {
    match e {
        ObjectStoreError::NotFound(_) => "not_found",
        ObjectStoreError::Backend(_) => "backend",
        ObjectStoreError::Presign(_) => "presign",
    }
}

pub(crate) fn storage_kind(e: &StorageError) -> &'static str {
    match e {
        StorageError::Forbidden => "forbidden",
        StorageError::NotFound => "not_found",
        StorageError::Conflict => "conflict",
        StorageError::IdempotencyConflict => "idempotency_conflict",
        StorageError::VersionConflict { .. } => "version_conflict",
        StorageError::FolderNotEmpty => "folder_not_empty",
        StorageError::Locked => "locked",
        StorageError::ResyncRequired => "resync_required",
        StorageError::RateLimited => "rate_limited",
        StorageError::Invalid(_) => "invalid",
        StorageError::Integrity(_) => "integrity",
        StorageError::ObjectStore(_) => "object_store",
        StorageError::Db(_) => "db",
        StorageError::Authz(_) => "authz",
    }
}

/// 利用者の操作が原因の失敗か（API では 4xx になる）。
///
/// 存在しないファイルを開く・権限の無い操作・名前や版の衝突・不正な入力は想定内の結果なので、
/// ERROR（障害）として扱わない。
///
/// `Integrity` は API では 400 に写るが、保存済み実体のハッシュ不一致・認可応答の件数不一致・
/// 保存表現の復号失敗など**サーバ側の異常**にも使われるため、障害として ERROR に残す
/// （アップロード確定時の申告ハッシュ不一致も ERROR になるが、取りこぼすより安全側に倒す）。
fn is_client_error(e: &StorageError) -> bool {
    match e {
        StorageError::Forbidden
        | StorageError::NotFound
        | StorageError::Conflict
        | StorageError::IdempotencyConflict
        | StorageError::VersionConflict { .. }
        | StorageError::FolderNotEmpty
        | StorageError::Locked
        | StorageError::ResyncRequired
        | StorageError::RateLimited
        | StorageError::Invalid(_) => true,
        StorageError::Integrity(_)
        | StorageError::ObjectStore(_)
        | StorageError::Db(_)
        | StorageError::Authz(_) => false,
    }
}

/// StorageService の結果を span に記録する（失敗なら種別だけを残す）。
///
/// サーバ側の障害（整合性・ObjectStore・DB・認可）は ERROR（span は error 状態）、利用者の操作が原因の
/// 失敗（4xx 相当）は INFO で残す。4xx まで ERROR にすると、想定内の失敗が障害として通知される。
pub(crate) fn storage<T>(r: Result<T, StorageError>) -> Result<T, StorageError> {
    if let Err(e) = &r {
        let kind = storage_kind(e);
        if is_client_error(e) {
            tracing::info!(error.kind = kind, "ストレージ操作が利用者の操作により失敗");
        } else {
            let cause = match e {
                StorageError::ObjectStore(inner) => Some(object_store_kind(inner)),
                _ => None,
            };
            tracing::error!(
                error.kind = kind,
                error.cause = cause,
                "ストレージ操作に失敗"
            );
        }
    }
    r
}

/// ObjectStore の結果を span に記録する（キー・バックエンドの文言は載せない）。
pub(crate) fn object_store<T>(r: Result<T, ObjectStoreError>) -> Result<T, ObjectStoreError> {
    if let Err(e) = &r {
        tracing::error!(
            error.kind = object_store_kind(e),
            "オブジェクトストア操作に失敗"
        );
    }
    r
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kinds_do_not_carry_raw_text() {
        let e = ObjectStoreError::NotFound("tenant/org/secret-key".into());
        assert_eq!(object_store_kind(&e), "not_found");
        assert_eq!(
            storage_kind(&StorageError::ObjectStore(ObjectStoreError::Backend(
                "body".into()
            ))),
            "object_store"
        );
        for (e, k) in [
            (StorageError::Forbidden, "forbidden"),
            (StorageError::NotFound, "not_found"),
            (StorageError::Conflict, "conflict"),
            (
                StorageError::VersionConflict { current: 2 },
                "version_conflict",
            ),
            (StorageError::Locked, "locked"),
            (StorageError::Invalid("x".into()), "invalid"),
            (StorageError::Integrity("x".into()), "integrity"),
            (StorageError::Db(sqlx::Error::RowNotFound), "db"),
        ] {
            assert_eq!(storage_kind(&e), k);
        }
        assert_eq!(
            object_store_kind(&ObjectStoreError::Presign("x".into())),
            "presign"
        );
        // 失敗・成功のどちらも値はそのまま返す。
        assert!(storage::<()>(Err(StorageError::Forbidden)).is_err());
        assert!(object_store::<()>(Err(e)).is_err());
        assert_eq!(storage(Ok::<_, StorageError>(1)).unwrap(), 1);
    }

    /// `storage()` が出したイベントの水準とメッセージを集める。
    fn captured_levels(e: StorageError) -> Vec<(tracing::Level, String)> {
        use std::sync::{Arc, Mutex};
        use tracing_subscriber::layer::{Context, SubscriberExt};

        #[derive(Default)]
        struct Message(String);
        impl tracing::field::Visit for Message {
            fn record_debug(&mut self, f: &tracing::field::Field, v: &dyn std::fmt::Debug) {
                if f.name() == "message" {
                    self.0 = format!("{v:?}");
                }
            }
        }
        struct Capture(Arc<Mutex<Vec<(tracing::Level, String)>>>);
        impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for Capture {
            fn on_event(&self, ev: &tracing::Event<'_>, _: Context<'_, S>) {
                let mut m = Message::default();
                ev.record(&mut m);
                self.0.lock().unwrap().push((*ev.metadata().level(), m.0));
            }
        }

        let got = Arc::new(Mutex::new(Vec::new()));
        let sub = tracing_subscriber::registry().with(Capture(got.clone()));
        tracing::subscriber::with_default(sub, || {
            let _ = storage::<()>(Err(e));
        });
        let out = got.lock().unwrap().clone();
        out
    }

    /// 利用者の操作が原因の失敗（4xx 相当）は ERROR で出さない（preview の障害通知に載せない）。
    #[test]
    fn client_errors_are_not_logged_as_error() {
        for e in [
            StorageError::Forbidden,
            StorageError::NotFound,
            StorageError::Conflict,
            StorageError::VersionConflict { current: 2 },
            StorageError::Locked,
            StorageError::Invalid("x".into()),
        ] {
            let kind = storage_kind(&e);
            let events = captured_levels(e);
            assert_eq!(events.len(), 1, "{kind}: {events:?}");
            assert_eq!(events[0].0, tracing::Level::INFO, "{kind}");
            assert_ne!(events[0].1, "ストレージ操作に失敗", "{kind}");
        }
    }

    /// サーバ側の障害（整合性・ObjectStore・DB）は従来どおり ERROR で残す。
    /// 整合性は保存済み実体のハッシュ不一致などサーバ側の異常にも使われるため ERROR のまま。
    #[test]
    fn server_errors_are_logged_as_error() {
        for e in [
            StorageError::Integrity("x".into()),
            StorageError::ObjectStore(ObjectStoreError::Backend("body".into())),
            StorageError::Db(sqlx::Error::PoolTimedOut),
        ] {
            let kind = storage_kind(&e);
            let events = captured_levels(e);
            assert_eq!(events.len(), 1, "{kind}: {events:?}");
            assert_eq!(events[0].0, tracing::Level::ERROR, "{kind}");
            assert_eq!(events[0].1, "ストレージ操作に失敗", "{kind}");
        }
    }
}
