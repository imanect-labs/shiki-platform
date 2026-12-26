-- 承認の決定を、承認要求ごとに固有の ID（approval_id）で結び付ける台帳。
--
-- approval_id は承認を求めるたびにサーバが発行し、generation_run.pending_approval・SSE の承認要求・
-- 承認 API・この台帳・待機中のワーカーの照合で同じ値を使う。tool_call_id は画面の行との対応と監査のために残す。
--
-- 以前の台帳（run_approval）は変えない。記録は監査のためにそのまま残し、新しい版は読み書きしない。
-- 稼働中の旧版は、入れ替えが終わるまで以前の台帳を使い続けられる。入れ替えと切り戻しの手順は
-- docs/guides/db-maintenance.md §9。

-- 外部キーを足すとき generation_run に短いロックを取る。長いトランザクションの後ろで待ち続けて
-- 書き込みを止めないよう、待ち時間を区切る（失敗したら起動時の migration がやり直す）。
set local lock_timeout = '5s';

create table run_approval_decision (
    tenant_id    text        not null,
    org          text        not null,
    run_id       uuid        not null,
    approval_id  uuid        not null,
    tool_call_id text        not null,
    tool_name    text        not null,
    -- 承認を求めた入力の SHA-256（16 進）。決定を使う前に、実行する操作と突き合わせる。
    input_sha256 text        not null,
    decision     text        not null check (decision in ('approved', 'rejected')),
    -- 決定したユーザー（principal.id）。
    decided_by   text        not null,
    decided_at   timestamptz not null default now(),
    -- 1 つの承認要求につき高々 1 決定。
    primary key (tenant_id, run_id, approval_id),
    -- tenant_id を含む FK は DEFERRABLE にする（テナントのリネームが同じ txn で全表を書き換えるため・0061）。
    foreign key (tenant_id, run_id) references generation_run (tenant_id, run_id)
        on delete cascade deferrable initially immediate
);

-- RLS（0114 と同じポリシー・移行モード。docs/guides/db-maintenance.md §5）。
alter table run_approval_decision enable row level security;
alter table run_approval_decision force row level security;
create policy shiki_tenant_isolation on run_approval_decision
    using ((select shiki_rls_tenant()) is null or tenant_id = (select shiki_rls_tenant()))
    with check ((select shiki_rls_tenant()) is null or tenant_id = (select shiki_rls_tenant()));
