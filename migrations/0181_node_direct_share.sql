-- ドライブのノードの直接の共有（人・部署）の写し。
--
-- 認可の正本は OpenFGA のタプルのまま。この表は一覧に共有の状態を出すためだけに使い、**認可の判定に使わない**。
-- 書くのは StorageService の共有・解除（crates/storage/src/service/sharing.rs の change_share）だけで、監査と同じ
-- トランザクションで確定する。共有リンク（node_share_link）とそれを開いて付いたタプルは入れない。
--
-- - subject はテナント名を含まない形（`user:<id>`・`role:<id>#member`・storage::ShareTarget::local_subject）。
--   OpenFGA の形（`user:<tenant>|<id>`）で持つと、テナント移行が tenant_id 列だけを付け替えたときに古い名前が残る。
-- - node への外部キーは張らない（node_share_link と同じ）。完全削除（purge）が node の行と一緒に消す。
-- - node_id で引く索引は主キーが兼ねる。引くときは必ず tenant_id・org も等式で絞るので、先頭の 3 列で引ける。
create table node_direct_share (
    tenant_id text not null,
    org       text not null,
    node_id   uuid not null,
    subject   text not null,
    relation  text not null check (relation in ('viewer', 'editor')),
    primary key (tenant_id, org, node_id, subject, relation)
);

-- RLS（0114 と同じポリシー・移行モード）。新しいテナント表は、作る migration で付ける（docs/guides/db-maintenance.md §5）。
alter table node_direct_share enable row level security;
alter table node_direct_share force row level security;
create policy shiki_tenant_isolation on node_direct_share
    using ((select shiki_rls_tenant()) is null or tenant_id = (select shiki_rls_tenant()))
    with check ((select shiki_rls_tenant()) is null or tenant_id = (select shiki_rls_tenant()));
