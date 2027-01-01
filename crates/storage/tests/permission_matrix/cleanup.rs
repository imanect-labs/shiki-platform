//! 結合テストの後片付け。作る前に登録し、本体が途中で落ちても、1 つの片付けが失敗しても、残りをすべて試す。

use std::{
    future::Future,
    pin::Pin,
    sync::{Arc, Mutex, OnceLock},
    time::Duration,
};

use authz::{
    client::{OpenFgaClient, OpenFgaConfig},
    AuthzClient,
};

type Step = Pin<Box<dyn Future<Output = ()> + Send>>;

/// 1 つの後片付けにかけてよい時間。
const LIMIT: Duration = Duration::from_mins(1);

/// 登録した後片付け（本体の後で、互いに待たずに走る）。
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
    // 1 つが待たされても、ほかが始まるように、まとめて走らせる。
    let running: Vec<_> = steps
        .into_iter()
        .map(|(what, step)| (what, tokio::spawn(tokio::time::timeout(LIMIT, step))))
        .collect();
    let mut failed = Vec::new();
    for (what, step) in running {
        match step.await {
            Ok(Ok(())) => {}
            Ok(Err(_)) => failed.push(format!("{what}: {LIMIT:?} で終わらない")),
            Err(e) => failed.push(format!("{what}: {e}")),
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
    let id = Arc::new(OnceLock::new());
    cleanup.add(
        "OpenFGA のストア",
        delete_store(base_url.clone(), Arc::clone(&id), store_name.clone()),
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
    id.set(client.store_id().to_owned())
        .expect("接続は 1 回だけ");
    Some(Arc::new(client))
}

/// ストアを消す。作った後、モデルの登録で失敗すると ID が分からないので、そのときだけ名前で探す（無ければ何もしない）。
async fn delete_store(base_url: String, id: Arc<OnceLock<String>>, name: String) {
    let http = reqwest::Client::new();
    let id = match id.get() {
        Some(id) => id.clone(),
        None => match find_store(&http, &base_url, &name).await {
            Some(id) => id,
            None => return,
        },
    };
    http.delete(format!("{base_url}/stores/{id}"))
        .send()
        .await
        .and_then(reqwest::Response::error_for_status)
        .expect("ストアの削除");
}

async fn find_store(http: &reqwest::Client, base_url: &str, name: &str) -> Option<String> {
    let mut token = String::new();
    loop {
        let page: serde_json::Value = http
            .get(format!("{base_url}/stores"))
            .query(&[("page_size", "100"), ("continuation_token", &token)])
            .send()
            .await
            .and_then(reqwest::Response::error_for_status)
            .expect("ストアの一覧")
            .json()
            .await
            .expect("ストアの一覧の形");
        let stores = page["stores"].as_array().expect("stores");
        if let Some(store) = stores.iter().find(|s| s["name"] == name) {
            return Some(store["id"].as_str().expect("ストアの ID").to_owned());
        }
        page["continuation_token"]
            .as_str()
            .unwrap_or_default()
            .clone_into(&mut token);
        if token.is_empty() {
            return None;
        }
    }
}
