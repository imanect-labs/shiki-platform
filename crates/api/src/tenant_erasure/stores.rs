//! 全置き場所への接続と、残りの集計。

use std::{collections::BTreeMap, path::Path, sync::Arc};

use anyhow::Context;
use authz::{OpenFgaClient, OpenFgaConfig, TenantId};
use llm_gateway::langfuse_store::LangfuseStore;
use sqlx::{postgres::PgPoolOptions, PgPool};
use storage::{ObjectStore, S3ObjectStore};

use super::{Finding, Place, Report, Residue};
use crate::{
    config::{AppConfig, ObjectStoreBackend},
    keycloak_admin::KeycloakAdmin,
    session::RedisSessionStore,
};

/// 全置き場所。設定から直接つなぐ（サーバの撤去と確認コマンドが、同じ場所を同じ方法で見る）。
pub struct Stores {
    config: Arc<AppConfig>,
    http: reqwest::Client,
    db: PgPool,
}

fn residue(kind: &str, count: u64) -> Option<Residue> {
    (count > 0).then(|| Residue {
        kind: kind.to_string(),
        count,
    })
}

fn by_kind(counts: BTreeMap<String, u64>) -> Finding {
    Finding::Counted(
        counts
            .into_iter()
            .filter_map(|(kind, n)| residue(&kind, n))
            .collect(),
    )
}

impl Stores {
    /// 設定から用意する（接続は使うときに張る）。
    ///
    /// # Errors
    ///
    /// 設定の接続文字列を読めない・HTTP クライアントを作れないとき。
    pub fn from_config(config: Arc<AppConfig>) -> anyhow::Result<Self> {
        let options: sqlx::postgres::PgConnectOptions = config
            .database
            .url
            .parse()
            .context("DATABASE_URL の解析に失敗")?;
        let db = PgPoolOptions::new()
            .max_connections(2)
            .acquire_timeout(std::time::Duration::from_secs(10))
            .connect_lazy_with(options.application_name("shiki-tenant-erasure"));
        // 内部のサービスだけに使う（リダイレクトを追わない）。
        let http = shiki_http_trace::internal_client_builder()
            .timeout(std::time::Duration::from_mins(1))
            .build()
            .context("HTTP クライアントの初期化に失敗")?;
        Ok(Stores { config, http, db })
    }

    /// OpenFGA（既にある store だけ。作らない）。
    pub(super) async fn fga(&self) -> anyhow::Result<OpenFgaClient> {
        let cfg = OpenFgaConfig {
            base_url: self.config.authz.base_url.clone(),
            store_name: self.config.authz.store_name.clone(),
        };
        OpenFgaClient::open_existing(self.http.clone(), &cfg)
            .await
            .context("OpenFGA へ接続できません")
    }

    /// Langfuse の保存先。Langfuse を使っていない構成なら `None`。
    pub(super) async fn langfuse(&self) -> anyhow::Result<Option<LangfuseStore>> {
        let Some(cfg) = self.config.llm.langfuse.as_ref() else {
            return Ok(None);
        };
        let gateway_cfg = llm_gateway::LangfuseConfig {
            base_url: cfg.base_url.clone(),
            public_key: cfg.public_key.clone(),
            secret_key: cfg.secret_key.clone(),
        };
        Ok(Some(
            LangfuseStore::connect(&self.http, &gateway_cfg, cfg.database_url.as_deref()).await?,
        ))
    }

    /// 撤去を始める前に、最後の段まで進める見込みがあるかを確かめる。
    ///
    /// 権限と Langfuse の段は最後のほうにあるので、つながらないまま始めると、ログインできなくなった
    /// だけでデータが残る状態が続く。届かなければ何も消さずに断る。
    ///
    /// # Errors
    ///
    /// OpenFGA か、使っている Langfuse に届かない・設定が足りないとき。
    pub async fn preflight(&self) -> anyhow::Result<()> {
        self.fga().await?;
        self.langfuse().await?;
        Ok(())
    }

    /// 全置き場所の残りを調べる。1 か所の失敗で止めず、調べられなかったことを結果に残す。
    pub async fn inspect(&self, tenant: &TenantId) -> Report {
        let mut report = Report::default();
        for place in Place::ALL {
            let finding = match self.count(*place, tenant, &mut report.retained).await {
                Ok(finding) => finding,
                // `{:#}` で原因までつなぐ（「接続できません」だけでは直せない）。
                Err(e) => Finding::Unknown(format!("{e:#}")),
            };
            report.findings.push((*place, finding));
        }
        report
    }

    /// 1 つの置き場所の残りを数える。
    async fn count(
        &self,
        place: Place,
        tenant: &TenantId,
        retained: &mut Vec<(&'static str, &'static str, u64)>,
    ) -> anyhow::Result<Finding> {
        Ok(match place {
            Place::Sessions => {
                let store = RedisSessionStore::connect(&self.config.session.redis_url).await?;
                let n = store.count_tenant(tenant).await?;
                Finding::Counted(residue("session", n).into_iter().collect())
            }
            Place::IdentityProvider => {
                let kc = KeycloakAdmin::from_config(&self.http, &self.config.auth)?;
                let users = kc.find_users_by_tenant(tenant).await?.len() as u64;
                let group = kc
                    .find_group_path(&[authz::org_group::TENANTS_GROUP, tenant])
                    .await?;
                let ad = kc.count_directory_integrations(tenant).await?;
                Finding::Counted(
                    [
                        residue("user", users),
                        residue("group", u64::from(group.is_some())),
                        residue("AD 連携", ad),
                    ]
                    .into_iter()
                    .flatten()
                    .collect(),
                )
            }
            Place::Database => {
                let rows = storage::tenant_scope::tenant_rows(&self.db, tenant).await?;
                *retained = rows.retained;
                by_kind(rows.residue)
            }
            Place::Objects => Finding::Counted(self.count_objects(tenant).await?),
            Place::SearchIndex => self.count_index(tenant).await?,
            Place::PersonalCredential => {
                let path = Path::new(&self.config.llm.chatgpt.credential_path);
                let held = llm_gateway::chatgpt::credential_belongs_to(path, tenant)
                    .with_context(|| format!("{} を読めません", path.display()))?;
                Finding::Counted(residue("ChatGPT", u64::from(held)).into_iter().collect())
            }
            Place::LlmTraces => match self.langfuse().await? {
                Some(store) => by_kind(store.count_tenant(tenant).await?),
                None => Finding::NotUsed("llm.langfuse が未設定"),
            },
            Place::Permissions => by_kind(self.fga().await?.count_tenant_tuples(tenant).await?),
        })
    }

    /// 実体を prefix ごとに数える。
    async fn count_objects(&self, tenant: &TenantId) -> anyhow::Result<Vec<Residue>> {
        let store = match self.config.storage.backend {
            ObjectStoreBackend::S3 => S3ObjectStore::new(
                self.config
                    .storage
                    .s3
                    .as_ref()
                    .context("storage.s3 が未設定です（backend=s3）")?,
            ),
            ObjectStoreBackend::Gcs => anyhow::bail!("storage.backend=gcs は未対応です"),
        };
        let mut found = Vec::new();
        for prefix in storage::content_address::tenant_object_prefixes(tenant) {
            let mut n = 0;
            let mut token: Option<String> = None;
            loop {
                let (keys, next) = store.list_prefix(&prefix, token.as_deref()).await?;
                n += keys.len() as u64;
                if next.is_none() {
                    break;
                }
                token = next;
            }
            found.extend(residue(&prefix, n));
        }
        Ok(found)
    }

    /// 検索の索引を種類ごとに数える。索引の種類を足したら、ここと `RagAdmin::purge_tenant` に足す。
    async fn count_index(&self, tenant: &TenantId) -> anyhow::Result<Finding> {
        let cfg = &self.config.rag;
        if !cfg.enabled {
            return Ok(Finding::NotUsed("rag.enabled=false"));
        }
        let qdrant = rag::QdrantVectorStore::new(
            self.http.clone(),
            &cfg.qdrant_url,
            &cfg.embedding_model_version,
        )
        .with_api_key(cfg.qdrant_api_key.as_deref())?;
        let vectors = qdrant.count_tenant(tenant).await?;
        let fulltext = rag::tenant_index_exists(Path::new(&cfg.index_data_dir), tenant)?;
        Ok(Finding::Counted(
            [
                residue("Qdrant", vectors),
                residue("Tantivy", u64::from(fulltext)),
            ]
            .into_iter()
            .flatten()
            .collect(),
        ))
    }
}
