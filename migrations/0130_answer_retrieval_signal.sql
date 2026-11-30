-- 回答ごとの検索の取りこぼし信号（answer retrieval signal・#40 の 2/3）。
--
-- 検索したのに役立たなかった回答（👎 が付かないもの）を運用側から引けるようにする。回答 1 件
-- （検索した回答だけ）につき 1 行、検索の回ごとの数・引用の数・何回目の検索が引用されたか・
-- 取りこぼしの疑いの理由を残す。
--
-- **質問・検索語・チャンク本文は保存しない。** 自由文を入れられる列を作らない: 文字列の列は
-- 固定の語彙（CHECK）か、サーバが振る識別子（trace_id）だけ。
--
-- searches: [{hits, top_relevance, reason}]（検索した順。top_relevance は high/medium/low/null、
--   reason は 0 件の理由の分類で、分類が入るまでは null）
-- cited_search_index: 引用されたチャンクを返した回（1 始まり・昇順）
--
-- 規約: tenant_id not null。回答・スレッドの削除で CASCADE。

create table answer_retrieval_signal (
    message_id          uuid        not null references message (id) on delete cascade,
    thread_id           uuid        not null references thread (id) on delete cascade,
    org                 text        not null,
    tenant_id           text        not null,
    -- 生成の OTel トレース ID（Tempo / Langfuse との突き合わせ）。32 桁の小文字 16 進だけ。
    trace_id            text        check (trace_id ~ '^[0-9a-f]{32}$'),
    search_count        integer     not null check (search_count > 0),
    searches            jsonb       not null check (jsonb_typeof(searches) = 'array'),
    cited_count         integer     not null check (cited_count >= 0),
    cited_search_index  integer[]   not null default '{}',
    suspected_miss      boolean     not null,
    reasons             text[]      not null default '{}'
                                    check (reasons <@ array['zero_hits', 'unused_hits',
                                        're_searched', 'low_relevance']::text[]),
    created_at          timestamptz not null default now(),
    primary key (message_id),
    check (jsonb_array_length(searches) = search_count),
    check (suspected_miss = (cardinality(reasons) > 0)),
    -- searches の要素は {hits, top_relevance, reason} だけ。値は数と固定の語彙に限る（自由文を入れさせない）。
    -- jsonpath の lax モードは配列を自動で展開するので（["low", "自由文"] が語彙の照合を 1 要素で
    -- 通ってしまう）、語彙を照合する前に型を固定する。reason の語彙は rag_search_log.zero_reason（0125）と同じ。
    check (not jsonb_path_exists(searches, '$[*] ? (@.type() != "object")')),
    check (not jsonb_path_exists(searches,
        '$[*].keyvalue() ? (!(@.key == "hits" || @.key == "top_relevance" || @.key == "reason"))')),
    check (not jsonb_path_exists(searches, '$[*] ? (!(@.hits.type() == "number"))')),
    check (not jsonb_path_exists(searches,
        '$[*] ? (!(@.top_relevance.type() == "null" || @.top_relevance.type() == "string"))')),
    check (not jsonb_path_exists(searches,
        '$[*] ? (@.top_relevance.type() == "string" && !(@.top_relevance like_regex "^(high|medium|low)$"))')),
    check (not jsonb_path_exists(searches,
        '$[*] ? (!(@.reason.type() == "null" || @.reason.type() == "string"))')),
    check (not jsonb_path_exists(searches,
        '$[*] ? (@.reason.type() == "string" && !(@.reason like_regex "^(narrow_empty|no_readable|no_candidates|authz_denied_all|hydrate_dropped_all|out_of_scope|below_min_score_all|unknown)$"))'))
);

-- 「疑いのある回答」の一覧（新しい順）。
create index answer_retrieval_signal_suspected
    on answer_retrieval_signal (tenant_id, org, created_at desc)
    where suspected_miss;
-- スレッドの削除（thread への ON DELETE CASCADE）で全表を走査しないための索引。
create index answer_retrieval_signal_thread
    on answer_retrieval_signal (thread_id);
-- trace_id からの突き合わせ。
create index answer_retrieval_signal_trace
    on answer_retrieval_signal (tenant_id, org, trace_id)
    where trace_id is not null;

-- 0114 と同じ RLS（移行モード: 文脈が未設定なら通し、設定されていればその tenant の行だけ）。
-- chat の SQL はまだ app.tenant_id を設定しないため、tenant 一致だけにすると実行ロールで書けない。
SET LOCAL lock_timeout = '5s';
ALTER TABLE answer_retrieval_signal ENABLE ROW LEVEL SECURITY;
ALTER TABLE answer_retrieval_signal FORCE ROW LEVEL SECURITY;
CREATE POLICY shiki_tenant_isolation ON answer_retrieval_signal
    USING ((SELECT shiki_rls_tenant()) IS NULL OR tenant_id = (SELECT shiki_rls_tenant()))
    WITH CHECK ((SELECT shiki_rls_tenant()) IS NULL OR tenant_id = (SELECT shiki_rls_tenant()));
