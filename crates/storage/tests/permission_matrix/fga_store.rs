//! テスト 1 本だけが使う OpenFGA のストア（終わったら、落ちたときも消す）。

use std::{future::Future, sync::Arc};

use authz::{
    client::{OpenFgaClient, OpenFgaConfig},
    AuthzClient,
};

pub(crate) struct FgaStore {
    base_url: String,
    id: String,
    pub(crate) authz: Arc<dyn AuthzClient>,
}

impl FgaStore {
    /// 新しいストアを作る。接続先が未設定なら `None`。
    #[allow(clippy::print_stderr)]
    pub(crate) async fn open() -> Option<Self> {
        let Ok(base_url) = shiki_testenv::var("OPENFGA_TEST_URL") else {
            eprintln!("OPENFGA_TEST_URL 未設定のためスキップ");
            return None;
        };
        let client = OpenFgaClient::connect(
            reqwest::Client::new(),
            &OpenFgaConfig {
                base_url: base_url.clone(),
                store_name: format!("permissions-{}", uuid::Uuid::new_v4()),
            },
            &authz::model::default_model(),
        )
        .await
        .expect("OpenFGA へ接続できること");
        Some(FgaStore {
            base_url,
            id: client.store_id().to_owned(),
            authz: Arc::new(client),
        })
    }

    /// `body` を走らせ、落ちてもストアを消して `cleanup` を済ませてから落とす。
    pub(crate) async fn run<B, C>(self, body: B, cleanup: C)
    where
        B: Future<Output = ()> + Send + 'static,
        C: Future<Output = ()>,
    {
        let outcome = tokio::spawn(body).await;
        let deleted = reqwest::Client::new()
            .delete(format!("{}/stores/{}", self.base_url, self.id))
            .send()
            .await
            .expect("OpenFGA のストアの削除");
        cleanup.await;
        if let Err(e) = outcome {
            std::panic::resume_unwind(e.into_panic());
        }
        assert!(deleted.status().is_success(), "{}", deleted.status());
    }
}
