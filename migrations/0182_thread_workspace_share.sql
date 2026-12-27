-- 会話を共有した相手ごとの、作業フォルダの権限。
--
-- 認可の正本は OpenFGA のタプルのまま。この表は「会話の持ち主がその相手に何を許したか」と「この会話がフォルダに
-- 付けたタプル」を覚える。フォルダは共有の後にできることがあり、タプルだけでは許可を覚えられないため。
-- 書くのは ChatStore の 1 か所だけ（crates/chat/src/store/workspace_access.rs）。
--
--   access             許した権限。会話を編集で共有した相手は viewer 以上、閲覧・コメントの相手は viewer 以下
--   granted            この会話が新しく付けたタプルの relation。null は付けていない（ドライブの共有や、同じフォルダを
--                      使うほかの会話が先に付けていた分も null）。共有を外すときは、ここに残した分だけを消す
--   applied_folder_id  access をタプルに反映し終えたフォルダ。null はまだ（フォルダが無い）
--
-- この表が入る前の共有には行が無い。行が無い相手のうち、フォルダに editor のタプルがある人は、この会話が付けたものと
-- みなす（自動では下げない）。
--   inferred           granted が推定か。この表が入る前の共有を引き取った行だけ true（同じフォルダを使う別の古い会話も、同じ
--                      タプルに頼っているかもしれない）。この会話が新しく付けたと分かっている行は false
--   granted_after      新しく付けたときの、変更の監査（audit_log）の最後の id。これより後にドライブで同じ共有が付いていれば、
--                      会話の共有を外してもタプルを残す。推定の行と、付けていない行は null
--
-- 外部キーと索引は、使用中の thread にもロックを取る。待ちが長引いて会話の書き込みを止めないよう、最初に上限を置く。
SET LOCAL lock_timeout = '5s';

create table thread_workspace_share (
    tenant_id          text        not null,
    thread_id          uuid        not null,
    target_type        text        not null check (target_type in ('user', 'role')),
    target_id          text        not null,
    access             text        not null check (access in ('none', 'viewer', 'editor')),
    granted            text        check (granted in ('viewer', 'editor')),
    inferred           boolean     not null default false,
    granted_after      bigint,
    applied_folder_id  uuid,
    updated_at         timestamptz not null default now(),
    primary key (tenant_id, thread_id, target_type, target_id),
    -- 会話と行のテナントの一致を DB で保証する（0080 と同じ流儀）。
    constraint thread_workspace_share_tenant_id_thread_id_fkey
        foreign key (tenant_id, thread_id) references thread (tenant_id, id)
        on delete cascade deferrable initially immediate
);

-- 同じフォルダを使うほかの会話が、同じ相手に同じ権限を要るかを引く。
create index thread_workspace_share_folder_idx
    on thread_workspace_share (tenant_id, applied_folder_id, target_type, target_id)
    where applied_folder_id is not null;

-- 同じフォルダを使うほかの会話を引く。
--
-- 会話が多い既存の DB では、索引を作る間 thread への書き込みが止まる。デプロイの前に手で作っておけば、下の文は何もしない
-- （CONCURRENTLY をここに書かない理由は 0062）:
--   CREATE INDEX CONCURRENTLY IF NOT EXISTS thread_workspace_folder_idx
--       ON thread (tenant_id, workspace_folder_id)
--       WHERE workspace_folder_id IS NOT NULL AND deleted_at IS NULL;
create index if not exists thread_workspace_folder_idx
    on thread (tenant_id, workspace_folder_id)
    where workspace_folder_id is not null and deleted_at is null;

-- 0114 と同じ RLS（移行モード: 文脈が未設定なら通し、設定されていればその tenant の行だけ）。
ALTER TABLE thread_workspace_share ENABLE ROW LEVEL SECURITY;
ALTER TABLE thread_workspace_share FORCE ROW LEVEL SECURITY;
CREATE POLICY shiki_tenant_isolation ON thread_workspace_share
    USING ((SELECT shiki_rls_tenant()) IS NULL OR tenant_id = (SELECT shiki_rls_tenant()))
    WITH CHECK ((SELECT shiki_rls_tenant()) IS NULL OR tenant_id = (SELECT shiki_rls_tenant()));
