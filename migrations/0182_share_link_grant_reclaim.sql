-- 組織の member から外れた人がリンクで得た権限を片付けるための、解錠の台帳の列と索引（#395・PIT-53）。
--
-- 索引: 片付けは 1 人の有効な行を引き、定期の掃除は有効な行を持つ人を (tenant_id, user_id) の順に少しずつ読む。
-- これまでの索引は link_id・node_id が先頭で、どちらも台帳の全行を読んでいた。
create index node_share_link_grant_holder_idx
    on node_share_link_grant (tenant_id, user_id)
    where revoked_at is null;

alter table node_share_link_grant
    -- 解錠のときに、組織の member かを確かめ始めた時刻。org_member_join と比べて、どの在籍のときの付与かを決める
    -- （commit の時刻では、確かめた後に離れて戻った人の付与を、戻った後のものと取り違える）。前からある行は NULL で、
    -- granted_at で代える。
    add column member_checked_at timestamptz,
    -- 行が指すタプルが、つないでいる OpenFGA のストアにあると確かめて外し始めた時刻と、そのストア。外した後に中断しても、
    -- 同じストアにつないだサーバーが次の回に行を消して監査を書ける。外せなければ NULL に戻す。解錠し直しても NULL に戻る。
    add column release_started_at timestamptz,
    add column release_store text;

-- 組織の member に付けた時刻（member でないと確かめる直前の時刻）。これより前に member を確かめた解錠は、前の在籍のもの。
--
-- - 書くのは StorageService（share_link_departed.rs の prepare_joining）だけで、member のタプルを書く前に確定する。
-- - authz_store は、つないでいる OpenFGA のストアの識別子。別のストアにつなぐと全員が member でないように見えるので、
--   そのときの記録を、正しいストアでの判定に使わない。
create table org_member_join (
    tenant_id   text        not null,
    org         text        not null,
    user_id     text        not null,
    authz_store text        not null,
    joined_at   timestamptz not null,
    primary key (tenant_id, org, user_id, authz_store)
);

-- RLS（0114 と同じポリシー・移行モード）。
alter table org_member_join enable row level security;
alter table org_member_join force row level security;
create policy shiki_tenant_isolation on org_member_join
    using ((select shiki_rls_tenant()) is null or tenant_id = (select shiki_rls_tenant()))
    with check ((select shiki_rls_tenant()) is null or tenant_id = (select shiki_rls_tenant()));
