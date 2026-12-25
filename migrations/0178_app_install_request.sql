-- ストアからのアプリの導入申請（#1482）。
--
-- アプリ（mini_app_code）のインストールは、アプリの artifact の owner だけができる（Task 9.13b・human 確定判断）。
-- ストアで「使いたい」と思った人は自分では入れられないので、申請を残し、インストールできる人（owner）が承認受信箱で
-- 承認（＝同意インストール）か却下を決める。承認できる人の判定は既存の owner の関係だけを使い、OpenFGA のモデルは
-- 変えない（PIT-79: 判断できる人の正は 1 つ）。
--
-- 申請は組織に閉じる（org は隔離境界・PIT-45）。同じ人が同じアプリを申請中のまま重ねて申請しないよう、
-- 申請中（pending）の行だけに部分一意索引を張る（決まった申請は履歴として残し、後で申請し直せる）。

create table app_install_request (
    tenant_id          text        not null,
    org                text        not null,
    id                 uuid        not null,
    app_name           text        not null,
    app_version        text        not null,
    registry_entry_id  uuid        not null,
    requested_by       text        not null,
    reason             text        not null default '',
    status             text        not null default 'pending'
        check (status in ('pending', 'approved', 'rejected', 'withdrawn')),
    decided_by         text,
    decided_at         timestamptz,
    decision_comment   text        not null default '',
    -- 申請した人が結果（承認・却下）を見たか（ベルの未読の数え）。
    requester_seen_at  timestamptz,
    created_at         timestamptz not null default now(),
    primary key (tenant_id, id),
    -- tenant_id を含む FK は DEFERRABLE にする（テナントのリネームが同じ txn で全表を書き換えるため・0061）。
    foreign key (tenant_id, registry_entry_id) references registry_entry (tenant_id, id)
        deferrable initially immediate
);

-- 同じ人が同じアプリを申請中に重ねない。
create unique index app_install_request_pending_uniq
    on app_install_request (tenant_id, org, requested_by, app_name)
    where status = 'pending';

-- 承認する人の受信箱（組織の申請中を新しい順）。
create index app_install_request_inbox_idx
    on app_install_request (tenant_id, org, created_at desc)
    where status = 'pending';

-- 申請した人の一覧（自分の申請を新しい順）。
create index app_install_request_requester_idx
    on app_install_request (tenant_id, org, requested_by, created_at desc);

-- RLS（0114 と同じポリシー・移行モード）。新しいテナント表は、作る migration で付ける（docs/guides/db-maintenance.md §5）。
alter table app_install_request enable row level security;
alter table app_install_request force row level security;
create policy shiki_tenant_isolation on app_install_request
    using ((select shiki_rls_tenant()) is null or tenant_id = (select shiki_rls_tenant()))
    with check ((select shiki_rls_tenant()) is null or tenant_id = (select shiki_rls_tenant()));
