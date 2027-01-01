//! 1 つの置き場所からテナントを消す。

use storage::blob_storage::TenantPurgeGuard;

use super::{Place, Stores};
use crate::{error::ApiError, keycloak_admin::KeycloakAdmin, state::AppState};

/// 失敗を、どの置き場所かの文脈つきで内部エラーにする（詳細はログにだけ出る）。
fn failed<E: std::fmt::Display>(place: Place) -> impl FnOnce(E) -> ApiError {
    move |e| ApiError::Internal(format!("テナント撤去（{}）: {e:#}", place.label()))
}

/// `place` からテナントのデータを消し、消した件数（概数）を返す。冪等で、途中で失敗してもやり直せる。
///
/// # Errors
///
/// 置き場所に届かない・消せないとき。
pub async fn purge(
    place: Place,
    state: &AppState,
    stores: &Stores,
    guard: &TenantPurgeGuard,
    org: &str,
    actor: &str,
) -> Result<u64, ApiError> {
    let tenant = guard.tenant();
    Ok(match place {
        Place::Sessions => state.sessions.delete_tenant(tenant).await?,
        Place::IdentityProvider => {
            let kc = KeycloakAdmin::from_config(&state.http, &state.config.auth)
                .map_err(failed(place))?;
            kc.delete_directory_integrations(tenant)
                .await
                .map_err(crate::directory_admin::connection::keycloak_error)?;
            let users = kc
                .find_users_by_tenant(tenant)
                .await
                .map_err(failed(place))?;
            for user in &users {
                kc.delete_user(&user.id).await.map_err(failed(place))?;
            }
            // group はテナントで修飾されている（`/tenants/<tenant>/...`）ので、同じ org slug を使う
            // 他テナントの group を巻き込まずに subtree ごと消せる（#811）。
            kc.delete_tenant_groups(tenant)
                .await
                .map_err(failed(place))?;
            // セッションの失効と IdP の利用者の削除の間に済んだログインが、新しいセッションを作っている
            // ことがある。IdP を塞いだ後にもう一度失効させる。
            users.len() as u64 + state.sessions.delete_tenant(tenant).await?
        }
        Place::Database => {
            // 構造化データを**先に**消す（#420）。storage の一掃が data_table の行を消すと、DataStore が
            // 副産物（権限・物理索引）の持ち主を並べられなくなる。
            let tables = state
                .data
                .purge_tenant(tenant)
                .await
                .map_err(failed(place))?;
            // 続けて storage: 台帳にある権限・実体・tenant_id を持つ全 DB 行（outbox・ジョブを含む）。
            let (tuples, objects) = state
                .storage
                .purge_tenant_with_guard(guard, org, actor)
                .await?;
            u64::from(tables) + tuples + objects
        }
        Place::Objects => state.storage.purge_tenant_objects(guard).await?,
        Place::SearchIndex => {
            // DB より**後**に消す（#420）。先に消すと、残っている outbox のイベントやジョブが索引を作り直す。
            state
                .rag_admin
                .purge_tenant(tenant)
                .await
                .map_err(failed(place))?;
            0
        }
        Place::PersonalCredential => {
            let settings =
                llm_gateway::ChatGptSettings::new(&state.config.llm.chatgpt.credential_path);
            // 動いている接続があれば、そこから外す（プロセスが持つ写しも消すため）。機能を止めた後の
            // ファイルだけが残っていれば、開いて外す。
            let running = state.llm.as_ref().and_then(|llm| llm.chatgpt());
            let forgotten = match running {
                Some(account) => account.forget_tenant(tenant).await,
                None => {
                    llm_gateway::ChatGptAccount::open(state.http.clone(), settings)
                        .forget_tenant(tenant)
                        .await
                }
            };
            u64::from(forgotten.map_err(failed(place))?)
        }
        Place::LlmTraces => match stores.langfuse().await.map_err(failed(place))? {
            Some(store) => store.purge_tenant(tenant).await.map_err(failed(place))?,
            None => 0,
        },
        Place::Permissions => stores
            .fga()
            .await
            .map_err(failed(place))?
            .purge_tenant_tuples(tenant)
            .await
            .map_err(failed(place))?,
    })
}
