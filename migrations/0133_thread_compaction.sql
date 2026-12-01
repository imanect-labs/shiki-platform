-- 会話の手動の圧縮（コンパクション）の記録。
--
-- 利用者がコンテキスト画面のボタン（またはコマンド）で会話を圧縮すると、その時点の枝の最後の
-- メッセージ（through_message_id）までを LLM が要約し、ここに 1 行残す。次のターンからの履歴は
-- 「要約＋through_message_id より後のメッセージ」になる（画面のメッセージは消さない）。
--
-- - 編集で枝分かれした会話では、through_message_id が生成対象の祖先にあるときだけ効く。
-- - 再圧縮は新しい行を足す（前の要約を入力に含めて置き換える）。経路上で最も新しい行を使う。
-- - summary は会話の本文から作ったもので、本文と同じくスレッドの閲覧権限の範囲にある
--   （API では返さず、モデルへの入力にだけ使う）。
--
-- 規約: tenant_id not null。読み出しは tenant_id ＋ thread_id で絞る。スレッド・メッセージの
-- 削除で CASCADE。

create table thread_compaction (
    id                  uuid        primary key default gen_random_uuid(),
    tenant_id           text        not null,
    org                 text        not null,
    thread_id           uuid        not null references thread (id) on delete cascade,
    through_message_id  uuid        not null references message (id) on delete cascade,
    summary             text        not null check (length(summary) > 0),
    model               text        not null,
    created_by          text        not null,
    created_at          timestamptz not null default now()
);

create index thread_compaction_thread_idx
    on thread_compaction (tenant_id, thread_id, created_at desc);

-- 圧縮の最中の印（同じ会話で同時に 2 つ要約しない・二重課金を防ぐ）。10 分で失効させる。
ALTER TABLE thread ADD COLUMN compaction_started_at timestamptz;

-- 0114 と同じ RLS（移行モード: 文脈が未設定なら通し、設定されていればその tenant の行だけ）。
SET LOCAL lock_timeout = '5s';
ALTER TABLE thread_compaction ENABLE ROW LEVEL SECURITY;
ALTER TABLE thread_compaction FORCE ROW LEVEL SECURITY;
CREATE POLICY shiki_tenant_isolation ON thread_compaction
    USING ((SELECT shiki_rls_tenant()) IS NULL OR tenant_id = (SELECT shiki_rls_tenant()))
    WITH CHECK ((SELECT shiki_rls_tenant()) IS NULL OR tenant_id = (SELECT shiki_rls_tenant()));
