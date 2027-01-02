-- 検索の索引（ベクタ・全文）を rag_chunk から作り直す実行と、突き合わせの記録。
--
-- 運用者が `shiki-admin search-index` で行を作り、取り込みのリーダー（crates/rag/src/pipeline/index_run）が進める。
-- 全文索引の書き手はプロセスをまたいで 1 つなので、コマンドからは索引に直接書かない。1 文書・1 ページごとに続きの
-- 位置と件数を同じ UPDATE で進めるので、中断しても再開できる。
--
-- - batch_id: 1 回のコマンドで作った行（テナントごとに 1 行）のまとまり。
-- - whole: 全テナントの実行か（最後に、索引にだけ残るテナントも突き合わせる）。
-- - phase: rebuild（作り直し）→ verify（突き合わせ）→ done。突き合わせだけの実行は verify から始まる。
--   突き合わせを続けられなかったものは failed、運用者が止めたものは cancelled。
-- - only_nodes: 前回失敗した文書だけをやり直すときの対象（null = 全部）。
-- - next_at: 次に進めてよい時刻（一時的な失敗のやり直しを待つ間、ほかのテナントを先に進める）。
-- - report: 索引ごとの足りない・余っている件数（索引の種類が増えても列を足さない）。
create table rag_index_run (
    id            bigserial   primary key,
    tenant_id     text        not null,
    batch_id      uuid        not null,
    whole         boolean     not null,
    rebuilds      boolean     not null,
    requested_by  text        not null,
    phase         text        not null check (phase in ('rebuild', 'verify', 'done', 'failed', 'cancelled')),
    only_nodes    uuid[],
    after_node    uuid,
    nodes_total   bigint      not null default 0,
    nodes_done    bigint      not null default 0,
    nodes_skipped bigint      not null default 0,
    nodes_failed  bigint      not null default 0,
    failed_nodes  uuid[]      not null default '{}',
    attempts int         not null default 0,
    last_error    text,
    after_chunk   uuid,
    report        jsonb       not null default '{}',
    next_at       timestamptz not null default now(),
    started_at    timestamptz not null default now(),
    updated_at    timestamptz not null default now(),
    finished_at   timestamptz
);

-- 同じテナントで動くものは 1 つまで。
create unique index rag_index_run_active_idx on rag_index_run (tenant_id) where phase in ('rebuild', 'verify');
-- 進める順。
create index rag_index_run_due_idx on rag_index_run (next_at, id) where phase in ('rebuild', 'verify');
create index rag_index_run_batch_idx on rag_index_run (batch_id);

-- 突き合わせが、テナントの検索対象のチャンクを id の順に少しずつ読む。
create index rag_chunk_verify_idx on rag_chunk (tenant_id, id) where kind <> 'parent';

-- RLS（0114 と同じポリシー・移行モード）。
alter table rag_index_run enable row level security;
alter table rag_index_run force row level security;
create policy shiki_tenant_isolation on rag_index_run
    using ((select shiki_rls_tenant()) is null or tenant_id = (select shiki_rls_tenant()))
    with check ((select shiki_rls_tenant()) is null or tenant_id = (select shiki_rls_tenant()));
