-- 組織のテンプレート（ストアのテンプレート・#1482）。
--
-- ドライブの Office ファイル（Word・Excel・PowerPoint）を「テンプレートにする」と、その時点の写しをシステム領域
-- （ドライブの一覧・検索に出ない・#392）に置き、写しにだけ `organization#member` の viewer を張る
-- （StorageService::publish_org_snapshot）。この表はストアに並べるための台帳で、権限の正は OpenFGA の側にある
-- （台帳の行があっても viewer が無ければ写しは読めない・OpenFGA のモデルは変えない）。
--
-- - 出せるのは元のファイルの owner だけ。同じファイルを出し直すと、前の写しを取り下げて新しい行にする
--   （公開中は元のファイル 1 つにつき 1 行・部分一意索引）。
-- - 取り下げは出した人か組織の管理者。取り下げた行は履歴として残す（写しの viewer は剥がす）。
-- - プレビューは出した時点の本文の抜き出し（索引済みの本文から・無ければ空）。

create table store_template (
    tenant_id         text        not null,
    org               text        not null,
    id                uuid        not null,
    status            text        not null default 'published'
        check (status in ('published', 'withdrawn')),
    -- 'document'（Word）・'spreadsheet'（Excel）・'presentation'（PowerPoint）。
    kind              text        not null
        check (kind in ('document', 'spreadsheet', 'presentation')),
    title             text        not null,
    description       text        not null default '',
    file_name         text        not null,
    content_type      text        not null,
    size_bytes        bigint      not null,
    -- システム領域に置いた写し（組織のメンバーが viewer）。
    snapshot_node_id  uuid        not null,
    -- 元のファイル（出し直しの判定と、出した人の画面の「元のファイル」に使う）。
    source_node_id    uuid        not null,
    preview_text      text        not null default '',
    publisher         text        not null,
    published_at      timestamptz not null default now(),
    withdrawn_by      text,
    withdrawn_at      timestamptz,
    primary key (tenant_id, id)
);

-- 公開中は元のファイル 1 つにつき 1 行。
create unique index store_template_published_source_uniq
    on store_template (tenant_id, org, source_node_id)
    where status = 'published';

-- ストアの一覧（組織の公開中を新しい順）。
create index store_template_list_idx
    on store_template (tenant_id, org, published_at desc)
    where status = 'published';

-- RLS（0114 と同じポリシー・移行モード）。新しいテナント表は、作る migration で付ける（docs/guides/db-maintenance.md §5）。
alter table store_template enable row level security;
alter table store_template force row level security;
create policy shiki_tenant_isolation on store_template
    using ((select shiki_rls_tenant()) is null or tenant_id = (select shiki_rls_tenant()))
    with check ((select shiki_rls_tenant()) is null or tenant_id = (select shiki_rls_tenant()));
