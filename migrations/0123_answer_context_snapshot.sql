-- 回答ごとの文脈の控え（answer context snapshot）。
--
-- チャットの回答 1 件ごとに、モデルへ渡した社内文書のチャンクを **ID だけ** で残す。
-- 誤答の原因が検索（正しい文書が文脈に無かった）か生成（あったのに誤った）かを後から分けるため。
-- 本文（snippet）は持たない（列が無い）。本文は rag_chunk 側が正本で、読み直すときは
-- その時点の権限で post-filter を通す。
--
-- entries: [{chunk_id, file_id, version, position, search_round, folded, via_subagent}]
--   position      文脈内の並び順（1 始まり）
--   search_round  何回目の検索で入ったか（1 始まり。classic 経路は常に 1）
--   folded        文脈長の都合で検索結果が畳まれた（切られた）か
--   via_subagent  子エージェントが参照したチャンク（親のモデルには子の findings だけが渡る）
-- truncated_count: folded のエントリ数。
--
-- 規約: tenant_id not null。読み出しは tenant_id ＋ org ＋スレッドの持ち主で絞る。
-- スレッド・メッセージの削除で CASCADE（テナント消去も thread から辿って消える）。

create table answer_context_snapshot (
    tenant_id        text        not null,
    org              text        not null,
    thread_id        uuid        not null references thread (id) on delete cascade,
    message_id       uuid        not null references message (id) on delete cascade,
    run_id           uuid        not null,
    entries          jsonb       not null default '[]'::jsonb
                                 check (jsonb_typeof(entries) = 'array'),
    truncated_count  integer     not null default 0 check (truncated_count >= 0),
    created_at       timestamptz not null default now(),
    primary key (message_id)
);

-- スレッド単位の読み出し（tenant 絞り）。
create index answer_context_snapshot_thread_idx
    on answer_context_snapshot (tenant_id, thread_id);

-- 0114 と同じ RLS（移行モード: 文脈が未設定なら通し、設定されていればその tenant の行だけ）。
SET LOCAL lock_timeout = '5s';
ALTER TABLE answer_context_snapshot ENABLE ROW LEVEL SECURITY;
ALTER TABLE answer_context_snapshot FORCE ROW LEVEL SECURITY;
CREATE POLICY shiki_tenant_isolation ON answer_context_snapshot
    USING ((SELECT shiki_rls_tenant()) IS NULL OR tenant_id = (SELECT shiki_rls_tenant()))
    WITH CHECK ((SELECT shiki_rls_tenant()) IS NULL OR tenant_id = (SELECT shiki_rls_tenant()));
