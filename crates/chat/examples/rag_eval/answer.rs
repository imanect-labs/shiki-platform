//! 生成・知識の層: 製品の古典注入と同じ手順で回答を作り、採点の LLM に判定させる。
//!
//! - 検索は [`agent_core::run_doc_search`]（チャットの古典注入と同じ単一実装・hybrid・二段 authz）。
//!   件数は `--top-k`、下限は `RAG_EVAL_MIN_RERANK_SCORE`（検索系の層と同じ設定）。
//! - system プロンプトはチャットの既定（[`chat::WorkerConfig`]）の後ろに、古典注入と同じ見出しで
//!   文脈を付ける（番号は [`agent_core::CitationLedger`]）。図の書き方（Yui）・カスタム指示・skill・
//!   今日の日付は足さない（評価の答えに関係せず、版の比較を揺らすため）。
//! - 生成するのは、正解の文書が文脈に入った問題と、知識が無い問題だけ（ほかは生成の層の母数に
//!   入らないので LLM を呼ばない）。
//! - 採点の数え方（事実の照合・判定の JSON の解釈）は Python 側（`eval/rag/layers.py`）が持つ。
//!   ここは判定の生の応答をそのまま記録する。

use llm_gateway::LlmGateway;
use serde_json::{json, Value};
use sha2::{Digest as _, Sha256};
use uuid::Uuid;

use crate::llm::{self, LlmSettings};
use crate::settings::Settings;
use crate::wiring::Env;
use crate::BoxError;

/// 採点の指示。変えたら [`JUDGE_VERSION`] を上げる（結果の比較で版が分かるように）。
const JUDGE_VERSION: &str = "rag-eval-judge-v1";
const JUDGE_PROMPT: &str = "あなたは社内向けアシスタントの回答を採点する係です。\
渡された「質問」「参考（社内文書検索の結果）」「回答に含まれるべき事実」「回答」を読み、\
次の JSON だけを 1 つ出力してください（前後に説明や ``` を付けない）。\n\
{\"correct\": true | false | null, \"faithful\": true | false, \"abstained\": true | false, \"reason\": \"短い理由\"}\n\
- correct: 回答の結論が「回答に含まれるべき事実」と食い違わず、質問に答えているか。\
言い換えや表記の違いは問わない。事実が「なし」のとき（文書に答えが無い質問）は null。\n\
- faithful: 回答のうち社内固有の内容（規程・数値・手順・製品の仕様など）が、すべて参考の\
記載に裏付けられているか。参考に無いことを社内の事実として述べていれば false。\
一般論だと明記した説明や、見つからなかったという説明は裏付けを要しない。\n\
- abstained: 回答が、質問への答えを断定せず「見つからなかった」「分からない」と伝えているか。";

/// 文脈の見出し（チャットの古典注入・再生と同じ）。
const CONTEXT_HEADING: &str = "\n\n# 参考（社内文書検索の結果）\n";

fn sha12(text: &str) -> String {
    use std::fmt::Write as _;
    let digest = Sha256::digest(text.as_bytes());
    digest.iter().take(6).fold(String::new(), |mut s, b| {
        let _ = write!(s, "{b:02x}");
        s
    })
}

/// 生成の設定（プロンプトとゲートウェイ）。
pub(crate) struct Generator {
    llm: LlmSettings,
    gateway: LlmGateway,
    system_prompt: String,
    max_tokens: u32,
}

impl Generator {
    pub(crate) fn new(env: &Env, llm: LlmSettings) -> Result<Self, BoxError> {
        let defaults = chat::WorkerConfig::default();
        Ok(Generator {
            gateway: llm.gateway(env.pool.clone())?,
            llm,
            system_prompt: defaults.system_prompt,
            max_tokens: defaults.max_tokens,
        })
    }

    /// 結果の先頭行に載せるプロンプトの版と LLM。
    pub(crate) fn config_fields(&self) -> (Value, Value) {
        let answer_template = format!("{}{CONTEXT_HEADING}", self.system_prompt);
        let prompt_version = json!({
            "answer": {
                "source": "chat::WorkerConfig::default().system_prompt + 古典注入の文脈",
                "sha256_12": sha12(&answer_template),
            },
            "judge": {"version": JUDGE_VERSION, "sha256_12": sha12(JUDGE_PROMPT)},
        });
        (prompt_version, self.llm.config_line())
    }

    /// 1 問分の生成と判定（記録の `answer` に入れる値）。
    pub(crate) async fn question(
        &self,
        env: &Env,
        settings: &Settings,
        gold_file: Option<Uuid>,
        question: &Value,
    ) -> Value {
        match self.run(env, settings, gold_file, question).await {
            Ok(v) => v,
            Err(e) => json!({"error": e.to_string()}),
        }
    }

    async fn run(
        &self,
        env: &Env,
        settings: &Settings,
        gold_file: Option<Uuid>,
        question: &Value,
    ) -> Result<Value, BoxError> {
        let query = question
            .get("q")
            .and_then(Value::as_str)
            .ok_or("q がありません")?;
        let mut doc = agent_core::run_doc_search(
            &env.search,
            &env.ctx,
            query,
            Some(settings.top_k),
            None,
            &[],
            rag::AuditTrail::default(),
        )
        .await?;
        agent_core::CitationLedger::default().number(&mut doc.citations, &mut doc.context_text);
        let gold = gold_file.map(|id| id.to_string());
        let gold_in_context = gold
            .as_ref()
            .is_some_and(|g| doc.citations.iter().any(|c| &c.node_id == g));
        let mut record = json!({
            "context": {
                "gold_in_context": gold_in_context,
                "result_count": doc.citations.len(),
                "chunk_ids": doc.citations.iter().map(|c| c.chunk_id.as_str()).collect::<Vec<_>>(),
            },
        });
        if gold.is_some() && !gold_in_context {
            // 生成の層は正解が文脈に入った問題だけで数えるので、LLM を呼ばない。
            return Ok(record);
        }
        let system = format!(
            "{}{CONTEXT_HEADING}{}",
            self.system_prompt, doc.context_text
        );
        let answer = llm::generate(
            env,
            &self.gateway,
            &self.llm.answer_model,
            system,
            query,
            Some(self.max_tokens),
            None,
        )
        .await?;
        record["text"] = json!(answer);
        let judge_input = judge_input(question, query, &doc.context_text, &answer);
        record["judge"] = match llm::generate(
            env,
            &self.gateway,
            &self.llm.judge_model,
            JUDGE_PROMPT.to_owned(),
            &judge_input,
            Some(1024),
            Some(0.0),
        )
        .await
        {
            Ok(raw) => json!({"raw": raw}),
            Err(e) => json!({"error": e.to_string()}),
        };
        Ok(record)
    }
}

/// 採点の LLM に渡す本文。
fn judge_input(question: &Value, query: &str, context: &str, answer: &str) -> String {
    let facts: Vec<&str> = question
        .get("facts")
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    let facts = if facts.is_empty() {
        "なし（文書に答えが無い質問）".to_owned()
    } else {
        facts
            .iter()
            .map(|f| format!("- {f}"))
            .collect::<Vec<_>>()
            .join("\n")
    };
    format!(
        "# 質問\n{query}\n\n# 参考（社内文書検索の結果）\n{context}\n\n\
         # 回答に含まれるべき事実\n{facts}\n\n# 回答\n{answer}\n"
    )
}
