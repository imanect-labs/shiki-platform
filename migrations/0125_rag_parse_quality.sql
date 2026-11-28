-- ファイルの版ごとの解析品質（#44）。
--
-- 表や見出しが壊れた・文字化けした、といった解析の失敗に後から気づけるよう、取り込み（インジェスト）
-- のたびに版ごとの数値（worker `/parse` の quality ＋チャンク長の分布）と、閾値を超えた信号を残す。
-- 型と判定は crates/rag/src/quality/parse.rs。
--
-- **文書の本文は保存しない。** metrics は Rust 側の型（数値と固定のラベルだけ）を直列化したもの、
-- signals は固定の語彙（CHECK）だけ。
--
-- 同じ版の再取り込みは上書き（主キーで upsert）、ファイルの削除（rag の delete）で全版を消す。
CREATE TABLE rag_parse_quality (
    tenant_id  text        NOT NULL,
    node_id    uuid        NOT NULL,
    version    bigint      NOT NULL,
    metrics    jsonb       NOT NULL CHECK (jsonb_typeof(metrics) = 'object'),
    signals    text[]      NOT NULL DEFAULT '{}' CHECK (signals <@ ARRAY[
        'no_text_pages', 'ocr_heavy', 'table_structure_lost', 'no_headings',
        'short_chunks', 'long_chunks', 'garbled_text', 'fallback']::text[]),
    created_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (tenant_id, node_id, version)
);

-- 取り込みの経路（crates/rag の pipeline）は app.tenant_id を設定しないため、0114 と同じ移行モード
-- （文脈が未設定なら通す）にそろえる。
ALTER TABLE rag_parse_quality ENABLE ROW LEVEL SECURITY;
ALTER TABLE rag_parse_quality FORCE ROW LEVEL SECURITY;
CREATE POLICY shiki_tenant_isolation ON rag_parse_quality
    USING ((SELECT shiki_rls_tenant()) IS NULL OR tenant_id = (SELECT shiki_rls_tenant()))
    WITH CHECK ((SELECT shiki_rls_tenant()) IS NULL OR tenant_id = (SELECT shiki_rls_tenant()));
