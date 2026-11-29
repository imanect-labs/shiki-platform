-- 👎「見つからなかった」で本人が選んだ「出てほしかった文書」と、その場で走らせた診断の結果。
--
-- FR-16 の既定（メタデータのみ）に沿い、**質問の本文・回答の本文・文書の本文の列は持たない**
-- （スキーマ上置けない）。file_id はテナント内の ID で、テナントの外（ベンダーへのフィードバック）
-- には送らない。行は評価（message_feedback）に従属し、評価の取り消し・理由の変更で消える。
CREATE TABLE message_feedback_expected (
    tenant_id     text        NOT NULL,
    org           text        NOT NULL,
    message_id    uuid        NOT NULL,
    user_id       text        NOT NULL,
    file_id       uuid        NOT NULL,
    -- 診断した要求の trace_id（監査・Langfuse と突き合わせる）。
    trace_id      text,
    stage         text        NOT NULL CHECK (stage IN (
        'not_indexed', 'indexing', 'index_failed', 'not_retrieved', 'dropped',
        'outside_rerank_pool', 'below_min_score', 'outside_top_k', 'included'
    )),
    dense_rank    integer,
    keyword_rank  integer,
    rerank_rank   integer,
    score         real,
    created_at    timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (tenant_id, message_id, user_id, file_id),
    FOREIGN KEY (tenant_id, message_id, user_id)
        REFERENCES message_feedback (tenant_id, message_id, user_id) ON DELETE CASCADE
);
-- 管理者の集計（組織・期間で文書ごとに数える）。
CREATE INDEX message_feedback_expected_org_idx
    ON message_feedback_expected (tenant_id, org, created_at);
-- chat の SQL はまだテナント文脈を設定しないので、0114 の移行モードと同じ式にする。
ALTER TABLE message_feedback_expected ENABLE ROW LEVEL SECURITY;
ALTER TABLE message_feedback_expected FORCE ROW LEVEL SECURITY;
CREATE POLICY shiki_tenant_isolation ON message_feedback_expected
    USING ((SELECT shiki_rls_tenant()) IS NULL OR tenant_id = (SELECT shiki_rls_tenant()))
    WITH CHECK ((SELECT shiki_rls_tenant()) IS NULL OR tenant_id = (SELECT shiki_rls_tenant()));

-- 組織の設定: 期待した文書を選べるようにするか（既定はオン）。
ALTER TABLE ai_insight_settings
    ADD COLUMN expected_docs_enabled boolean NOT NULL DEFAULT true;
