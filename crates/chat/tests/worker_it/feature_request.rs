use super::*;
use shiki_bug_report::{BugReportService, BugReportStore};

const SECRET: &str = "記録に残してはいけない要約";

struct NoEmbed;
#[async_trait::async_trait]
impl rag::EmbeddingProvider for NoEmbed {
    fn model_version(&self) -> &'static str {
        "fixture"
    }
    async fn embed(
        &self,
        _: &AuthContext,
        _: rag::EmbedInput,
        _: &[String],
    ) -> Result<rag::EmbedResponse, rag::RagError> {
        Err(rag::RagError::Worker("offline".into()))
    }
}
/// 1 件だけの同梱ヘルプ（要望の道具は、ヘルプを引ける構成でだけ渡す）。
fn help_service() -> Arc<rag::help::HelpSearchService> {
    use sha2::{Digest, Sha256};
    let hash = |b: &[u8]| format!("{:x}", Sha256::digest(b));
    let dir = std::env::temp_dir().join(format!("help-offer-{}", uuid::Uuid::new_v4()));
    let version = "a".repeat(40);
    let id = "b".repeat(64);
    let text = "設定から変更します。";
    let chunks = format!(
        "{}\n",
        serde_json::json!({"schema_version":1,"corpus_version":version,"page_id":"settings","chunk_id":id,
            "title":"設定","heading_path":["手順"],"relative_url":"/help/settings/","text":text,
            "status":"reviewed","content_sha256":hash(text.as_bytes())})
    );
    let vectors = format!(
        "{}\n",
        serde_json::json!({"chunk_id":id,"vector":[1.0,0.0]})
    );
    let manifest = serde_json::json!({"schema_version":1,"corpus_id":"shiki-help","corpus_version":version,
        "source_commit":version,"visibility":"public","inclusion":"reviewed/final","chunk_count":1,
        "asset_count":0,"chunks_bytes":chunks.len(),"chunks_sha256":hash(chunks.as_bytes())});
    let vector_manifest = serde_json::json!({"schema_version":1,"corpus_version":version,
        "chunks_sha256":hash(chunks.as_bytes()),"model_version":"fixture","dimension":2,"normalized":true,
        "query_prefix":"検索クエリ: ","document_prefix":"検索文書: ","vectors_sha256":hash(vectors.as_bytes())});
    std::fs::create_dir_all(&dir).unwrap();
    for (name, body) in [
        ("manifest.json", manifest.to_string()),
        ("chunks.jsonl", chunks),
        ("vectors.manifest.json", vector_manifest.to_string()),
        ("vectors.jsonl", vectors),
    ] {
        std::fs::write(dir.join(name), body).unwrap();
    }
    let config = rag::help::HelpConfig {
        data_path: dir.to_str().unwrap().into(),
        ..Default::default()
    };
    let service = rag::help::HelpSearchService::load(config, Arc::new(NoEmbed))
        .unwrap()
        .unwrap();
    std::fs::remove_dir_all(dir).unwrap();
    Arc::new(service)
}

struct Outcome {
    /// 専用の DB（落とすと消えるので、確かめ終わるまで持つ）。
    _db: Box<dyn std::any::Any>,
    answer: Vec<ContentBlock>,
    events: Vec<StreamEventKind>,
    service: Arc<BugReportService>,
    ctx: AuthContext,
}

/// 要望の道具を呼ぶ run を 1 本流す。`searched` なら、この run のヘルプ検索の成功記録を先に置く
/// （stub の LLM は 1 回の run で道具を 1 つしか呼べない）。
async fn offer(name: &str, searched: bool, sharing: bool, with_help: bool) -> Option<Outcome> {
    let (pool, db) = isolated_setup(name).await?;
    let c = ctx(&format!("t-{}", uuid::Uuid::new_v4()));
    let store = ChatStore::connect(pool.clone(), Arc::new(AllowAll), None)
        .await
        .unwrap();
    let service = Arc::new(BugReportService::new(
        BugReportStore::new(pool.clone()),
        Arc::new(AllowAll),
    ));
    let mut policy = service.policy(&c, "fixture").await.unwrap();
    policy.allow_content_sharing = sharing;
    service.set_policy(&c, policy, "fixture").await.unwrap();
    let thread = store
        .create_thread(&c, "相談", false, None, None)
        .await
        .unwrap();
    let text = format!(
        "calltool:{} {}",
        agent_core::ToolName::FeatureRequestDraft.as_str(),
        serde_json::json!({"title":"毎週まとめたい","goal":SECRET})
    );
    let post = store
        .post_message(
            &c,
            thread.id,
            &text,
            &[],
            None,
            Some(false),
            false,
            &[],
            None,
        )
        .await
        .unwrap();
    if searched {
        sqlx::query("INSERT INTO help_resolution_case (tenant_id,org,id,reporter_id,thread_id,guidance_message_id,run_id,help_tool_call_id,receipt,fencing_token) SELECT tenant_id,org,gen_random_uuid(),actor,thread_id,message_id,run_id,'fixture','{\"hit_count\":0,\"corpus_versions\":[],\"chunk_ids\":[]}',fencing_token+1 FROM generation_run WHERE tenant_id=$1 AND org=$2 AND run_id=$3")
            .bind(c.tenant_id()).bind(c.org()).bind(post.run_id).execute(&pool).await.unwrap();
    }
    let help = with_help.then(help_service);
    let tasks = ChatWorker::new(
        pool.clone(),
        store.clone(),
        test_deps(stub_gateway(pool.clone())),
        WorkerConfig {
            model: Some("m".into()),
            max_steps: 4,
            lease_secs: 120,
            ..Default::default()
        },
    )
    .with_bug_report(Some(service.clone()))
    .with_help_search(help)
    .spawn(1);
    let mut stream = store.event_stream(c.tenant_id(), post.run_id, 0);
    let mut events = vec![];
    while let Some(event) = tokio::time::timeout(Duration::from_secs(30), stream.next())
        .await
        .unwrap()
    {
        let done = matches!(event.event, StreamEventKind::Done { .. });
        events.push(event.event);
        if done {
            break;
        }
    }
    for task in tasks {
        task.abort();
    }
    let answer = store
        .get_messages(&c, thread.id, None)
        .await
        .unwrap()
        .into_iter()
        .find(|m| m.id == post.assistant_message_id)
        .unwrap()
        .content;
    Some(Outcome {
        _db: Box::new(db),
        answer,
        events,
        service,
        ctx: c,
    })
}
fn form(blocks: &[ContentBlock]) -> Option<uuid::Uuid> {
    blocks.iter().find_map(|b| match b {
        ContentBlock::FeatureRequestDraft { report_id } => report_id.parse().ok(),
        _ => None,
    })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn form_is_offered_after_help_search_without_leaking_the_input() {
    let Some(run) = offer("feature_offer_ok", true, true, true).await else {
        return;
    };
    let id = form(&run.answer).expect("要望のフォームの参照");
    let report = run.service.get(&run.ctx, id, "test").await.unwrap();
    assert_eq!(report.status, shiki_bug_report::BugReportStatus::Draft);
    assert_eq!(report.content.symptom, SECRET);
    // 本人が話していない欄は省かせるので、空で残る。
    assert_eq!(report.content.expected_behavior, "");
    assert_eq!(report.content.steps_tried, "");
    assert!(run
        .events
        .iter()
        .any(|e| matches!(e, StreamEventKind::FeatureRequestDraft { .. })));
    // stub は発話を本文へ写すので、本文以外（道具の入力・結果・参照）を見る。
    let blocks: Vec<_> = run
        .answer
        .iter()
        .filter(|b| !matches!(b, ContentBlock::Text { .. }))
        .collect();
    assert!(!serde_json::to_string(&blocks).unwrap().contains(SECRET));
    for event in &run.events {
        if matches!(
            event,
            StreamEventKind::ToolCall { .. }
                | StreamEventKind::ToolResult { .. }
                | StreamEventKind::FeatureRequestDraft { .. }
        ) {
            assert!(!serde_json::to_string(event).unwrap().contains(SECRET));
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn form_is_not_offered_without_help_search() {
    let Some(run) = offer("feature_offer_no_search", false, true, true).await else {
        return;
    };
    assert!(form(&run.answer).is_none());
    // 道具は渡っていて、呼び出しが失敗として返る（作る瞬間の検査で断る）。
    assert!(run
        .answer
        .iter()
        .any(|b| matches!(b, ContentBlock::ToolResult { ok: false, .. })));
    let page = run.service.list(&run.ctx, false, None, "t").await.unwrap();
    assert!(page.items.is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tool_is_withheld_when_sharing_is_prohibited_or_help_is_missing() {
    for (name, sharing, help) in [
        ("feature_offer_no_sharing", false, true),
        ("feature_offer_no_help", true, false),
    ] {
        let Some(run) = offer(name, true, sharing, help).await else {
            return;
        };
        assert!(form(&run.answer).is_none());
        assert!(
            !run.answer
                .iter()
                .any(|b| matches!(b, ContentBlock::ToolCall { .. })),
            "{name}"
        );
    }
}
