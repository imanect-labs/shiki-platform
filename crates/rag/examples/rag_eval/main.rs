//! RAG の層別評価の CLI（`eval/rag/run.py` から呼ぶ）。
//!
//! compose のインフラ（Postgres・OpenFGA・Qdrant・RustFS・ingestion-worker）に直接つなぎ、
//! 評価ごとに新しいテナントを作って見本文書を取り込み、各問について
//!
//! - 解析層: 正解の文書のチャンク本文に正解の一節が入っているか（[`rag::quality::passage_found_in`]）
//! - 検索系: [`rag::SearchService::diagnose`] を mode=dense / keyword / hybrid で回した段階ごとの順位
//!
//! を JSONL に書く。数え方（層ごとのまとめ）は Python 側（`eval/rag/layers.py`）が持つ。
//!
//! - **`RAG_EVAL=1` が無ければ何もしないで終了する**（PR の CI では回さない）。
//! - 書き込み・読み出し・診断はすべて評価用ユーザー本人の `AuthContext` で、StorageService と
//!   SearchService（pre-filter ＋ post-filter の二段 authz）を通す。検索ロジックは複製しない。
//! - 取り込みは CLI 自身が relay → consumer を回す（Tantivy の索引は `--index-dir`）。
//!   shiki-server が同じ DB で動いていると outbox を取り合うので、止めてから回す。
//!
//! 使い方: `cargo run -p shiki-rag --example rag_eval -- --questions <json> --corpus-dir <dir>
//! --index-dir <dir> --out <jsonl>`（接続先は環境変数。`settings.rs` を参照）。

// 評価用の CLI: 失敗は標準エラーに出して終了コードで返す。
#![allow(clippy::print_stdout, clippy::print_stderr)]

mod ingest;
mod preflight;
mod probe;
mod settings;
mod wiring;

use std::io::Write as _;
use std::path::PathBuf;

type BoxError = Box<dyn std::error::Error + Send + Sync>;

/// コマンドライン引数。
struct Args {
    questions: PathBuf,
    corpus_dir: PathBuf,
    index_dir: PathBuf,
    out: PathBuf,
}

fn parse_args() -> Result<Args, BoxError> {
    let mut questions = None;
    let mut corpus_dir = None;
    let mut index_dir = None;
    let mut out = None;
    let mut it = std::env::args().skip(1);
    while let Some(flag) = it.next() {
        let value = it
            .next()
            .ok_or_else(|| format!("{flag} の値がありません"))?;
        let slot = match flag.as_str() {
            "--questions" => &mut questions,
            "--corpus-dir" => &mut corpus_dir,
            "--index-dir" => &mut index_dir,
            "--out" => &mut out,
            _ => return Err(format!("不明な引数: {flag}").into()),
        };
        *slot = Some(PathBuf::from(value));
    }
    let need = |v: Option<PathBuf>, name: &str| v.ok_or_else(|| format!("{name} が必要です"));
    Ok(Args {
        questions: need(questions, "--questions")?,
        corpus_dir: need(corpus_dir, "--corpus-dir")?,
        index_dir: need(index_dir, "--index-dir")?,
        out: need(out, "--out")?,
    })
}

#[tokio::main]
async fn main() {
    if !settings::enabled() {
        println!("RAG_EVAL=1 が無いため何もしません");
        return;
    }
    if let Err(err) = run().await {
        eprintln!("rag_eval: {err}");
        std::process::exit(1);
    }
}

async fn run() -> Result<(), BoxError> {
    let args = parse_args()?;
    let settings = settings::Settings::from_env()?;
    let questions: serde_json::Value = serde_json::from_slice(&std::fs::read(&args.questions)?)?;
    let questions = questions
        .get("questions")
        .and_then(serde_json::Value::as_array)
        .ok_or("質問集に questions がありません")?;
    let docs = ingest::corpus_files(&args.corpus_dir)?;

    let env = wiring::connect(&settings, &args.index_dir).await?;
    let mut out = std::io::BufWriter::new(std::fs::File::create(&args.out)?);
    writeln!(out, "{}", settings.config_line(env.ctx.tenant_id()))?;

    let files = ingest::ingest(&env, &settings, &docs).await?;
    for question in questions {
        let record = probe::question(&env, &settings, &files, question).await?;
        writeln!(out, "{record}")?;
    }
    out.flush()?;
    eprintln!(
        "rag_eval: {} 問を {} に書きました（テナント {}）",
        questions.len(),
        args.out.display(),
        env.ctx.tenant_id()
    );
    Ok(())
}
