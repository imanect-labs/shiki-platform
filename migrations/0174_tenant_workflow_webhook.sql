-- テナントの Webhook の停止スイッチを、tenant の列から専用の表へ移す（engine.md §5.7.1・#1474）。
--
-- 0173 は tenant.workflow_webhook_enabled に持ったが、tenant の行はマルチテナントでテナントを登録したときだけ
-- できる（POST /admin/tenants）。single テナンシー（auth.tenancy=single・オンプレの既定）と開発のシードでは行が
-- 無く、管理画面でオンにしても UPDATE が 0 行で終わり、受信の引き当て（tenant と JOIN）も必ず 404 になっていた。
--
-- 行が無いテナントはオフ（既定 false）。管理者が切り替えたときに upsert する。tenant の行の状態（撤去中・
-- 削除済み）は、受信の引き当てで tenant の行があるときだけ見る（行の無い single テナンシーは active とみなす）。

create table tenant_workflow_webhook (
    tenant_id   text        not null primary key,
    enabled     boolean     not null default false,
    updated_by  text,
    updated_at  timestamptz not null default now()
);

-- RLS（0114 と同じポリシー・移行モード）。新しいテナント表は、作る migration で付ける（docs/guides/db-maintenance.md §5）。
alter table tenant_workflow_webhook enable row level security;
alter table tenant_workflow_webhook force row level security;
create policy shiki_tenant_isolation on tenant_workflow_webhook
    using ((select shiki_rls_tenant()) is null or tenant_id = (select shiki_rls_tenant()))
    with check ((select shiki_rls_tenant()) is null or tenant_id = (select shiki_rls_tenant()));

-- 0173 の列でオンにしていたテナントを移す（行のあったテナントだけ）。
insert into tenant_workflow_webhook (tenant_id, enabled)
select tenant_id, true from tenant where workflow_webhook_enabled
on conflict (tenant_id) do nothing;

alter table tenant drop column if exists workflow_webhook_enabled;
