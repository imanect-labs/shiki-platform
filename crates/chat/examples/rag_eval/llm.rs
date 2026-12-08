//! 生成と採点に使う LLM（llm-gateway 経由。プロバイダを直接呼ばない）。
//!
//! | 環境変数 | 既定値 |
//! |---|---|
//! | `RAG_EVAL_LLM_KIND` | `stub`（compose と同じ決定的スタブ。`openai` / `anthropic` / `openai_responses`） |
//! | `RAG_EVAL_LLM_BASE_URL` / `RAG_EVAL_LLM_API_KEY` | 未設定（スタブには要らない） |
//! | `RAG_EVAL_LLM_MODEL` | `shiki-default`（回答を作るモデル。プロバイダに渡す実 ID） |
//! | `RAG_EVAL_JUDGE_MODEL` | `RAG_EVAL_LLM_MODEL` と同じ（採点のモデル） |

use futures::StreamExt as _;
use llm_gateway::{
    GatewayConfig, GenerateRequest, LlmGateway, Message, ModelCatalog, ModelEntry, ProviderConfig,
    ProviderKind, Role, StreamDelta,
};
use sqlx::PgPool;

use crate::wiring::Env;
use crate::BoxError;

fn var(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.is_empty())
}

/// LLM の設定（結果に載せるのは種別とモデル名だけ。接続先と鍵は載せない）。
pub(crate) struct LlmSettings {
    pub kind: ProviderKind,
    pub base_url: Option<String>,
    pub api_key: Option<String>,
    pub answer_model: String,
    pub judge_model: String,
}

impl LlmSettings {
    pub(crate) fn from_env() -> Result<Self, BoxError> {
        let kind_name = var("RAG_EVAL_LLM_KIND").unwrap_or_else(|| "stub".into());
        let kind: ProviderKind = serde_json::from_value(serde_json::Value::String(kind_name))
            .map_err(|_| "RAG_EVAL_LLM_KIND を解釈できません（stub / openai / anthropic …）")?;
        let answer_model = var("RAG_EVAL_LLM_MODEL").unwrap_or_else(|| "shiki-default".into());
        Ok(LlmSettings {
            kind,
            base_url: var("RAG_EVAL_LLM_BASE_URL"),
            api_key: var("RAG_EVAL_LLM_API_KEY"),
            judge_model: var("RAG_EVAL_JUDGE_MODEL").unwrap_or_else(|| answer_model.clone()),
            answer_model,
        })
    }

    /// 結果の先頭行に載せる LLM の設定。
    pub(crate) fn config_line(&self) -> serde_json::Value {
        serde_json::json!({
            "kind": self.kind.as_str(),
            "answer_model": self.answer_model,
            "judge_model": self.judge_model,
        })
    }

    /// 評価用のゲートウェイ（回答と採点のモデルだけを載せたカタログ）。
    pub(crate) fn gateway(&self, pool: PgPool) -> Result<LlmGateway, BoxError> {
        let mut models = vec![self.answer_model.clone()];
        if self.judge_model != self.answer_model {
            models.push(self.judge_model.clone());
        }
        let config = GatewayConfig {
            provider: ProviderConfig {
                kind: self.kind,
                base_url: self.base_url.clone(),
                api_key: self.api_key.clone(),
                ..ProviderConfig::default()
            },
            catalog: ModelCatalog {
                default_model: self.answer_model.clone(),
                models: models
                    .into_iter()
                    .map(|id| ModelEntry {
                        id,
                        ..ModelEntry::default()
                    })
                    .collect(),
            },
            ..GatewayConfig::default()
        };
        Ok(LlmGateway::build(pool, reqwest::Client::new(), config)?)
    }
}

/// 1 往復生成して本文を返す（思考・ツールは捨てる）。
pub(crate) async fn generate(
    env: &Env,
    gateway: &LlmGateway,
    model: &str,
    system: String,
    user: &str,
    max_tokens: Option<u32>,
    temperature: Option<f32>,
) -> Result<String, BoxError> {
    let req = GenerateRequest {
        model: Some(model.to_owned()),
        system: Some(system),
        messages: vec![Message::text(Role::User, user)],
        tools: Vec::new(),
        effort: None,
        max_tokens,
        temperature,
        session_id: None,
        response_format: None,
    };
    let mut stream = gateway.stream(&env.ctx, req).await?;
    let mut text = String::new();
    while let Some(delta) = stream.next().await {
        if let StreamDelta::TextDelta { text: t } = delta? {
            text.push_str(&t);
        }
    }
    Ok(text)
}
