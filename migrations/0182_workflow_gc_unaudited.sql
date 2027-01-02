-- 実行履歴の保持期間の掃除（engine.md §12.2）で、消したがまだ監査に残していない件数の控え。
--
-- 掃除は行ロックを短くするため、バッチごとにコミットする。監査は掃除の終わりにテナントごとに 1 行へまとめるので、
-- その前に落ちると件数が失われる。削除と同じトランザクションでここに件数を足し、監査を書くトランザクションで消す。
-- 残っていれば、次の掃除が拾って監査に残す（テナントを撤去した後でも。撤去では消さない）。
--
-- 消したときの組織と保持日数をキーに持つ（監査の前に設定が変わっても、消したときの条件で残す）。
create table workflow_gc_unaudited (
    tenant_id          text    not null,
    org                text    not null,
    retention_days     integer not null,
    runs               bigint  not null default 0,
    journal            bigint  not null default 0,
    decision_cache     bigint  not null default 0,
    webhook_deliveries bigint  not null default 0,
    primary key (tenant_id, org, retention_days)
);

-- RLS（0114 と同じポリシー・移行モード）。新しいテナント表は、作る migration で付ける（docs/guides/db-maintenance.md §5）。
alter table workflow_gc_unaudited enable row level security;
alter table workflow_gc_unaudited force row level security;
create policy shiki_tenant_isolation on workflow_gc_unaudited
    using ((select shiki_rls_tenant()) is null or tenant_id = (select shiki_rls_tenant()))
    with check ((select shiki_rls_tenant()) is null or tenant_id = (select shiki_rls_tenant()));
