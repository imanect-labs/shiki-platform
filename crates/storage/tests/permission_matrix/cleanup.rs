//! 結合テストの後片付け。作る前に登録し、本体が途中で落ちても、1 つの片付けが失敗しても、残りをすべて試す。

use std::{
    future::Future,
    pin::Pin,
    sync::{Arc, Mutex},
};

use authz::{
    client::{OpenFgaClient, OpenFgaConfig},
    AuthzClient,
};

type Step = Pin<Box<dyn Future<Output = ()> + Send>>;

/// 登録した後片付け（登録と逆の順に、本体の後で走る）。
#[derive(Clone, Default)]
pub(crate) struct Cleanup(Arc<Mutex<Vec<(String, Step)>>>);

impl Cleanup {
    pub(crate) fn add(
        &self,
        what: impl Into<String>,
        step: impl Future<Output = ()> + Send + 'static,
    ) {
        let mut steps = self.0.lock().expect("後片付けの登録");
        steps.push((what.into(), Box::pin(step)));
    }
}

/// 準備から確かめるところまでを `body` で走らせ、登録された後片付けをすべて試してから、失敗を報告する。
#[allow(clippy::print_stderr)]
pub(crate) async fn with_cleanup<F, B>(body: F)
where
    F: FnOnce(Cleanup) -> B,
    B: Future<Output = ()> + Send + 'static,
{
    let cleanup = Cleanup::default();
    let outcome = tokio::spawn(body(cleanup.clone())).await;
    let steps = std::mem::take(&mut *cleanup.0.lock().expect("後片付けの登録"));
    let mut failed = Vec::new();
    for (what, step) in steps.into_iter().rev() {
        if let Err(e) = tokio::spawn(step).await {
            failed.push(format!("{what}: {e}"));
        }
    }
    if let Err(e) = outcome {
        eprintln!("失敗した後片付け: {failed:?}");
        std::panic::resume_unwind(e.into_panic());
    }
    assert!(failed.is_empty(), "失敗した後片付け: {failed:?}");
}

/// このテストだけが使うストアを持つ実 OpenFGA。接続先が未設定なら `None`。
#[allow(clippy::print_stderr)]
pub(crate) async fn connect_openfga(cleanup: &Cleanup) -> Option<Arc<dyn AuthzClient>> {
    let Ok(base_url) = shiki_testenv::var("OPENFGA_TEST_URL") else {
        eprintln!("OPENFGA_TEST_URL 未設定のためスキップ");
        return None;
    };
    let base_url = base_url.trim_end_matches('/').to_owned();
    let store_name = format!("permissions-{}", uuid::Uuid::new_v4());
    // ストアを作った後、モデルの登録で失敗することもあるので、ID ではなく名前で消す。
    cleanup.add(
        "OpenFGA のストア",
        delete_store(base_url.clone(), store_name.clone()),
    );
    let client = OpenFgaClient::connect(
        reqwest::Client::new(),
        &OpenFgaConfig {
            base_url,
            store_name,
        },
        &authz::model::default_model(),
    )
    .await
    .expect("OpenFGA へ接続できること");
    Some(Arc::new(client))
}

/// 名前が `name` のストアを消す（無ければ何もしない）。
async fn delete_store(base_url: String, name: String) {
    let http = reqwest::Client::new();
    let url = format!("{base_url}/stores");
    let mut token = String::new();
    loop {
        let page: serde_json::Value = http
            .get(&url)
            .query(&[("page_size", "100"), ("continuation_token", &token)])
            .send()
            .await
            .and_then(reqwest::Response::error_for_status)
            .expect("ストアの一覧")
            .json()
            .await
            .expect("ストアの一覧の形");
        let stores = page["stores"].as_array().expect("stores");
        if let Some(store) = stores.iter().find(|s| s["name"] == name.as_str()) {
            let id = store["id"].as_str().expect("ストアの ID");
            http.delete(format!("{url}/{id}"))
                .send()
                .await
                .and_then(reqwest::Response::error_for_status)
                .expect("ストアの削除");
            return;
        }
        token = page["continuation_token"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        if token.is_empty() {
            return;
        }
    }
}
