//! テナントの名前空間にあるタプルの一掃と集計（テナント撤去と、撤去後の確認）。
//!
//! 台帳（DB の行）から消す対象を並べる方法は、種類の足し忘れと、並べた後に届いた書き込みで漏れる。
//! そこで store の全タプルを読み、`<type>:<tenant>|…` に当たるものだけを扱う。種類を並べないので、
//! authorization model に型を足しても対象から漏れない。
//!
//! OpenFGA の Read API はテナントで絞れないため、かかる時間は **store 全体のタプル数**に比例する
//! （100 件で 1 往復）。呼ぶのは撤去と確認のときだけにし、利用者の要求の中では使わない。

use std::collections::BTreeMap;

use crate::{
    client::OpenFgaClient, error::AuthzError, fga_http::ReadTupleKey, object::TENANT_SEP,
    tenant_id::TenantId,
};

/// 識別子（`<type>:<tenant>|<local>`・userset も可）が `tenant` の名前空間なら type を返す。
///
/// 区切りまで含めて比べるので、`acme` で `acme2` のものに当たらない。
fn type_in_tenant<'a>(qualified: &'a str, tenant: &TenantId) -> Option<&'a str> {
    let (object_type, id) = qualified.split_once(':')?;
    let (owner, _) = id.split_once(TENANT_SEP)?;
    (owner == tenant.as_str()).then_some(object_type)
}

/// タプルが `tenant` のものなら、集計に使う種類（object の type。object が他所なら user の type）を返す。
///
/// 識別子はどちらも同じ [`Namespace`](crate::Namespace) で組むので、片側だけがテナントに属すタプルは
/// 通常は無い。あれば撤去したテナントの主体が残ることになるので、user 側だけの一致も対象にする。
fn kind_in_tenant<'a>(t: &'a ReadTupleKey, tenant: &TenantId) -> Option<&'a str> {
    type_in_tenant(&t.object, tenant).or_else(|| type_in_tenant(&t.user, tenant))
}

impl OpenFgaClient {
    /// `tenant` の名前空間のタプルをすべて外し、外した件数を返す（冪等）。
    ///
    /// 読んだページの分を外しながら進む。続きの位置は最後に読んだタプルの後ろを指すので、途中で
    /// 外しても読み飛ばさない。呼ぶ側は、先に新しい書き込みを止めておく。
    #[tracing::instrument(name = "authz.purge_tenant_tuples", skip_all, fields(tenant_id = %tenant))]
    pub async fn purge_tenant_tuples(&self, tenant: &TenantId) -> Result<u64, AuthzError> {
        let mut deleted = 0;
        let mut token = String::new();
        loop {
            let (page, next) = self.fga().read_all_page(self.store_id(), &token).await?;
            let mine: Vec<ReadTupleKey> = page
                .into_iter()
                .filter(|t| kind_in_tenant(t, tenant).is_some())
                .collect();
            if !mine.is_empty() {
                deleted += u64::from(
                    self.fga()
                        .delete_tuples_batch(self.store_id(), self.model_id(), &mine)
                        .await?,
                );
            }
            if next.is_empty() {
                return Ok(deleted);
            }
            token = next;
        }
    }

    /// `tenant` の名前空間に残るタプルを、種類（object の type）ごとに数える。無い種類は載らない。
    #[tracing::instrument(name = "authz.count_tenant_tuples", skip_all, fields(tenant_id = %tenant))]
    pub async fn count_tenant_tuples(
        &self,
        tenant: &TenantId,
    ) -> Result<BTreeMap<String, u64>, AuthzError> {
        let mut counts = BTreeMap::new();
        let mut token = String::new();
        loop {
            let (page, next) = self.fga().read_all_page(self.store_id(), &token).await?;
            for kind in page.iter().filter_map(|t| kind_in_tenant(t, tenant)) {
                *counts.entry(kind.to_string()).or_insert(0) += 1;
            }
            if next.is_empty() {
                return Ok(counts);
            }
            token = next;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tuple(user: &str, object: &str) -> ReadTupleKey {
        serde_json::from_value(
            serde_json::json!({ "user": user, "relation": "viewer", "object": object }),
        )
        .unwrap()
    }

    #[test]
    fn matches_only_the_exact_tenant() {
        let acme = TenantId::parse("acme").unwrap();
        assert_eq!(type_in_tenant("file:acme|f1", &acme), Some("file"));
        assert_eq!(
            type_in_tenant("role:acme|sales#member", &acme),
            Some("role")
        );
        // 前方が同じ別テナント・名前空間の無い識別子・全員を表す `user:*` には当たらない。
        for other in ["file:acme2|f1", "file:acm|f1", "file:f1", "user:*", "acme"] {
            assert_eq!(type_in_tenant(other, &acme), None, "{other}");
        }
    }

    #[test]
    fn object_type_wins_and_a_foreign_object_falls_back_to_the_user() {
        let acme = TenantId::parse("acme").unwrap();
        let own = tuple("user:acme|u", "data_record:acme|r");
        assert_eq!(kind_in_tenant(&own, &acme), Some("data_record"));
        let stray = tuple("user:acme|u", "file:other|f");
        assert_eq!(kind_in_tenant(&stray, &acme), Some("user"));
        let other = tuple("user:other|u", "file:other|f");
        assert_eq!(kind_in_tenant(&other, &acme), None);
    }
}
