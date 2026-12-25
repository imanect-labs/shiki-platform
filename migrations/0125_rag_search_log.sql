-- 検索 1 回ごとの記録（段階ごとの件数・所要時間・ゼロ件の理由）。
--
-- 検索で欲しい文書が出なかった失敗を後から追えるようにするための土台。`SearchService` が計算して
-- 捨てていた `SearchDebug`（crates/rag/src/search_types.rs）を、検索 1 回につき 1 行残す。
--
-- **検索の文言・チャンク本文・スニペットは保存しない**（FR-16 の既定）。自由文を入れられる列を
-- 作らない: 文字列の列はどれも固定の語彙（CHECK）か、サーバが振る識別子（principal・trace_id）だけ。
-- 段階の件数も jsonb ではなく整数の列にしてある（jsonb だと何でも入れられる）。
--
-- 保持期間は監査ログと同じ `tenant.audit_retention_days`（0106・既定 365 日）に合わせる。
CREATE TABLE rag_search_log (
    tenant_id   text        NOT NULL,
    org         text        NOT NULL,
    id          uuid        NOT NULL,
    principal   text        NOT NULL,
    -- 要求ごとの相関 ID（サーバが振る OTel のトレース ID・ワークフローの実行 ID）。外から渡った値
    -- （検索語・トークン等）を入れさせないよう、32 桁の小文字 16 進だけ。
    trace_id    text        CHECK (trace_id ~ '^[0-9a-f]{32}$'),
    -- チャットの回答のための検索なら、会話と回答（AuditTrail・#829）。
    thread_id   uuid,
    message_id  uuid,
    -- 呼び出し元: doc_search ツール／古典 RAG 注入／POST /search／その他（ミニアプリ・ワークフロー等）。
    caller      text        NOT NULL CHECK (caller IN ('doc_search', 'classic_rag', 'api', 'other')),
    mode        text        NOT NULL CHECK (mode IN ('hybrid', 'dense', 'keyword')),
    -- 知識スコープ・絞り込みを掛けた検索か。
    scoped      boolean     NOT NULL,
    top_k       int         NOT NULL CHECK (top_k >= 0),
    returned    int         NOT NULL CHECK (returned >= 0),
    -- 段階ごとの件数（SearchDebug と同じ名前）。
    prefilter_mode      text CHECK (prefilter_mode IN ('tags', 'tenant_only')),
    readable_tags       int  NOT NULL,
    dense_hits          int  NOT NULL,
    keyword_hits        int  NOT NULL,
    fused               int  NOT NULL,
    authz_denied_chunks int  NOT NULL,
    authz_denied_files  int  NOT NULL,
    backfill_rounds     int  NOT NULL,
    hydrate_dropped     int  NOT NULL,
    reranked            int  NOT NULL,
    below_min_score     int  NOT NULL,
    -- 段階ごとの所要時間（ms・StageTimings）。
    readable_set_ms bigint NOT NULL,
    embed_ms        bigint NOT NULL,
    retrieve_ms     bigint NOT NULL,
    post_filter_ms  bigint NOT NULL,
    rerank_ms       bigint NOT NULL,
    hydrate_ms      bigint NOT NULL,
    -- 返した結果（配列の位置 = 順位）。同じ文書の別チャンクなら node_id は重複する。
    result_node_ids  uuid[] NOT NULL,
    result_chunk_ids uuid[] NOT NULL,
    -- 0 件の理由（件数から導く・crates/rag/src/search_log.rs の ZeroReason）。0 件のときだけ入る。
    zero_reason text CHECK (zero_reason IN (
        'narrow_empty', 'no_readable', 'no_candidates', 'authz_denied_all',
        'hydrate_dropped_all', 'out_of_scope', 'below_min_score_all', 'unknown')),
    created_at  timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (tenant_id, org, id),
    CHECK ((returned = 0) = (zero_reason IS NOT NULL)),
    CHECK (cardinality(result_node_ids) = returned AND cardinality(result_chunk_ids) = returned)
);

-- 一覧（新しい順）と保持期間の削除。
CREATE INDEX rag_search_log_recent ON rag_search_log (tenant_id, org, created_at DESC, id);
-- trace_id・回答からの突き合わせ（Tempo／Langfuse・回答ごとの信号）。
CREATE INDEX rag_search_log_trace ON rag_search_log (tenant_id, org, trace_id) WHERE trace_id IS NOT NULL;
CREATE INDEX rag_search_log_message ON rag_search_log (tenant_id, org, message_id) WHERE message_id IS NOT NULL;

ALTER TABLE rag_search_log ENABLE ROW LEVEL SECURITY;
ALTER TABLE rag_search_log FORCE ROW LEVEL SECURITY;
CREATE POLICY shiki_tenant_isolation ON rag_search_log
    USING (tenant_id = (SELECT shiki_rls_tenant()))
    WITH CHECK (tenant_id = (SELECT shiki_rls_tenant()));
