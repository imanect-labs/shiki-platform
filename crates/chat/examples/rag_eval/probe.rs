//! 1 問ごとの記録: 解析層（チャンクに正解の一節があるか）と、検索の段階ごとの診断。

use rag::quality::{passage_found_in, PassageMatch};
use rag::SearchMode;
use serde_json::{json, Value};
use uuid::Uuid;

use crate::ingest::Ingested;
use crate::settings::Settings;
use crate::wiring::Env;
use crate::BoxError;

/// 診断を回す検索モード（埋め込み層は dense / keyword 単独、検索・リランク層は hybrid）。
const MODES: [(SearchMode, &str); 3] = [
    (SearchMode::Dense, "dense"),
    (SearchMode::Keyword, "keyword"),
    (SearchMode::Hybrid, "hybrid"),
];

/// 表・強調・見出しの記号を落とす（`eval/rag/check.py` の `normalize()` と同じ記号）。
/// 空白・全角半角の違いは [`passage_found_in`] 側が吸収する。
pub(crate) fn strip_markup(text: &str) -> String {
    text.chars()
        .filter(|c| !matches!(c, '|' | '*' | '#' | '`'))
        .collect()
}

fn passage_record(index: usize, m: PassageMatch) -> Value {
    match m {
        PassageMatch::Found { chunk_index } => {
            json!({"passage_index": index, "match": "found", "chunk_index": chunk_index})
        }
        PassageMatch::Split { first_half_in, .. } => {
            json!({"passage_index": index, "match": "split", "chunk_index": first_half_in})
        }
        PassageMatch::Missing => json!({"passage_index": index, "match": "missing"}),
    }
}

/// 埋め込み・全文索引に渡す検索用テキスト（`rag::types::Chunk::searchable_text` と同じ組み立て）。
///
/// 解析器が見出しに分類した行は `content` ではなく `heading_path` に入るので、`content` だけで
/// 照合すると、検索対象には残っている一節を解析の失敗に数えてしまう。
pub(crate) fn searchable_text(heading_path: &[String], content: &str) -> String {
    if heading_path.is_empty() {
        content.to_owned()
    } else {
        format!("{}\n{}", heading_path.join(" > "), content)
    }
}

/// 正解の文書の検索対象チャンク（leaf / table・最新版・出現順）の検索用テキスト。
///
/// 先に StorageService で本人が読めることを確かめ（OpenFGA の判定・監査つき）、読めたものだけ
/// 本人のテナント・組織で絞って引く。
async fn gold_chunks(env: &Env, file_id: Uuid) -> Result<Vec<String>, BoxError> {
    env.storage
        .get_metadata(&env.ctx, file_id, Some("rag-eval"))
        .await?;
    let rows: Vec<(Vec<String>, String)> = sqlx::query_as(
        "select heading_path, content from rag_chunk \
         where tenant_id = $1 and org = $2 and node_id = $3 and kind in ('leaf', 'table') \
           and version = (select max(version) from rag_chunk \
                          where tenant_id = $1 and org = $2 and node_id = $3) \
         order by ordinal",
    )
    .bind(env.ctx.tenant_id())
    .bind(env.ctx.org())
    .bind(file_id)
    .fetch_all(&env.pool)
    .await?;
    Ok(rows
        .iter()
        .map(|(heading_path, content)| searchable_text(heading_path, content))
        .collect())
}

pub(crate) fn strings(question: &Value, key: &str) -> Vec<String> {
    question
        .get(key)
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

/// 1 問分の記録（JSONL の 1 行）。
pub(crate) async fn question(
    env: &Env,
    settings: &Settings,
    files: &Ingested,
    question: &Value,
) -> Result<Value, BoxError> {
    let field = |k: &str| question.get(k).cloned().unwrap_or(Value::Null);
    let mut record = json!({
        "type": "question",
        "id": field("id"),
        "kind": field("kind"),
        "gold_file": field("gold_file"),
        "no_knowledge": field("no_knowledge"),
        // 生成の層の事実の照合に使う（`eval/rag/layers.py`）。
        "facts": field("facts"),
    });
    // 知識が無い問題は知識の層（answer.rs の回答と判定）で数える。ここでは診断しない。
    if question.get("no_knowledge").and_then(Value::as_bool) == Some(true) {
        return Ok(record);
    }
    let gold = question
        .get("gold_file")
        .and_then(Value::as_str)
        .ok_or("gold_file がありません")?;
    let (file_id, status) = files
        .get(gold)
        .ok_or_else(|| format!("{gold} は取り込んでいません"))?;
    let query = question
        .get("q")
        .and_then(Value::as_str)
        .ok_or("q がありません")?;

    let chunks: Vec<String> = gold_chunks(env, *file_id)
        .await?
        .iter()
        .map(|c| strip_markup(c))
        .collect();
    let passages: Vec<Value> = strings(question, "gold_passages")
        .iter()
        .enumerate()
        .map(|(i, p)| {
            passage_record(
                i,
                passage_found_in(&strip_markup(p), chunks.iter().map(String::as_str)),
            )
        })
        .collect();
    record["parse"] = json!({
        "ingest_status": status,
        "chunk_count": chunks.len(),
        "passages": passages,
    });

    let mut diagnose = serde_json::Map::new();
    for (mode, name) in MODES {
        let value = match env
            .search
            .diagnose(
                &env.ctx,
                query,
                *file_id,
                Some(settings.top_k),
                mode,
                Some("rag-eval"),
            )
            .await
        {
            Ok(d) => serde_json::to_value(d)?,
            Err(e) => json!({"error": e.to_string()}),
        };
        diagnose.insert(name.to_owned(), value);
    }
    record["diagnose"] = Value::Object(diagnose);
    Ok(record)
}
