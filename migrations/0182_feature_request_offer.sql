-- 会話の中に AI が出した機能の要望のフォーム。本文は bug_report の下書きにだけ持つ。
CREATE TABLE feature_request_offer (
    tenant_id text NOT NULL, org text NOT NULL,
    -- 1 回の回答（run）に出すフォームは 1 つ。
    run_id uuid NOT NULL,
    report_id uuid NOT NULL, reporter_id text NOT NULL, thread_id uuid NOT NULL,
    -- 出した試行。run のやり直し（fencing が進む）では、同じフォームを出し直す。
    fencing_token bigint NOT NULL,
    -- AI が付けた題のハッシュ。本人が題を直して送っても、同じ要望を出し直さない。
    title_hash text NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    -- 本人が保存か提出をした時刻。NULL の間は、本人の下書きの上限に数えない。
    accepted_at timestamptz,
    PRIMARY KEY (tenant_id, org, run_id),
    UNIQUE (tenant_id, org, report_id),
    FOREIGN KEY (tenant_id, org, report_id) REFERENCES bug_report (tenant_id, org, id)
);
CREATE INDEX feature_request_offer_person ON feature_request_offer (tenant_id, org, reporter_id, created_at DESC);
CREATE INDEX feature_request_offer_thread ON feature_request_offer (tenant_id, org, thread_id, reporter_id);
ALTER TABLE feature_request_offer ENABLE ROW LEVEL SECURITY;
ALTER TABLE feature_request_offer FORCE ROW LEVEL SECURITY;
CREATE POLICY shiki_tenant_isolation ON feature_request_offer
 USING (tenant_id = (SELECT shiki_rls_tenant())) WITH CHECK (tenant_id = (SELECT shiki_rls_tenant()));
