//! `clippy.toml` の `disallowed-methods` が、オブジェクトストアの削除をどの書き方でも見つけることの確かめ。
//!
//! 実行はしない。見つからない書き方が 1 つでもあれば、その `#[expect]` が満たされず、CI の clippy
//! （`--all-targets -- -D warnings`）が落ちる。
#![allow(dead_code)]

use super::{ObjectStore, ObjectStoreError, S3ObjectStore};

mod keys {
    pub(super) const RAW: &str = "raw";
    pub(super) const RAWS: &[String] = &[];
}

#[expect(clippy::disallowed_methods)]
async fn through_another_name(store: &dyn ObjectStore) -> Result<(), ObjectStoreError> {
    let http = store;
    http.delete(keys::RAW).await
}

#[expect(clippy::disallowed_methods)]
async fn batch_with_a_path_argument(
    object_store: &dyn ObjectStore,
) -> Result<(), ObjectStoreError> {
    object_store.delete_batch(keys::RAWS).await
}

#[expect(clippy::disallowed_methods)]
async fn through_the_trait(store: &dyn ObjectStore) -> Result<(), ObjectStoreError> {
    ObjectStore::delete(store, "k").await
}

#[expect(clippy::disallowed_methods)]
async fn split_by_a_comment(store: &dyn ObjectStore) -> Result<(), ObjectStoreError> {
    store./* 途中のコメント */ delete("k").await
}

#[expect(clippy::disallowed_methods)]
async fn on_the_implementation(store: &S3ObjectStore) -> Result<(), ObjectStoreError> {
    store.delete("k").await
}

#[expect(clippy::disallowed_methods)]
async fn bound_to_a_variable(store: &S3ObjectStore) -> Result<(), ObjectStoreError> {
    let delete = <S3ObjectStore as ObjectStore>::delete;
    delete(store, "k").await
}
