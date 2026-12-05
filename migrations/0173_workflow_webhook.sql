-- Webhook の受信（webhook.received・GAP-21・#1474）の土台。設計の正は docs/workflow/engine.md §2.2・§5.7。
--
-- workflow_webhook        = ワークフローの受け口（URL のトークンと署名の鍵の暗号文）。エディタの「URL を発行」で作り、
--                           IR のトリガが scope.webhook で指す（ir.md §6.5）。ワークフローの論理削除では残し（ゴミ箱から
--                           戻せば同じ URL で受ける）、artifact の行が消えたときだけ消える。
-- workflow_webhook_route  = URL のトークンの sha256 からテナントと受け口を引く経路の表。テナントの分からない要求から
--                           引くので RLS の対象外（crates/storage/tests/rls_it.rs の EXCLUDED に理由つきで載せる）。
--                           トークンの sha256 と行の在りかだけを持ち、鍵も URL の平文も持たない。
-- webhook_delivery        = 受信の冪等記録（7 日で GC）。発火の行（trigger_firing・pending）と同じ Tx で入れ、
--                           trigger_firing.event_id と workflow_run.trigger_event_id には -id（負の数）を渡す。
-- workflow_trigger.scope_webhook = トリガの受け口の束縛（spec の scope.webhook）を写した生成列（scope_table と同じ理由）。
-- tenant.workflow_webhook_enabled = テナントの停止スイッチ（既定 false・human 確定・#1479）。

create table workflow_webhook (
    tenant_id              text        not null,
    org                    text        not null,
    webhook_id             uuid        not null,
    workflow_id            uuid        not null,
    token_hash             bytea       not null check (length(token_hash) = 32),
    token_sealed           bytea       not null,
    token_nonce            bytea       not null,
    secret_sealed          bytea       not null,
    secret_nonce           bytea       not null,
    prev_secret_sealed     bytea,
    prev_secret_nonce      bytea,
    prev_secret_expires_at timestamptz,
    encrypted_dek          bytea       not null,
    dek_nonce              bytea       not null,
    key_provider           text        not null,
    enc_version            smallint    not null,
    created_by             text        not null,
    created_at             timestamptz not null default now(),
    rotated_at             timestamptz,
    primary key (tenant_id, webhook_id),
    -- 前の鍵は 3 つの列をそろえて持つか、そろえて持たない。
    check ((prev_secret_sealed is null) = (prev_secret_nonce is null)
       and (prev_secret_sealed is null) = (prev_secret_expires_at is null)),
    -- ワークフロー（artifact）の行が消えたら受け口も消す（論理削除では消えない）。
    foreign key (tenant_id, workflow_id) references artifact (tenant_id, id)
        on delete cascade
        deferrable initially immediate
);
create index workflow_webhook_workflow_idx on workflow_webhook (tenant_id, workflow_id);

-- RLS（0114 と同じポリシー・移行モード）。新しいテナント表は、作る migration で付ける（docs/guides/db-maintenance.md §5）。
alter table workflow_webhook enable row level security;
alter table workflow_webhook force row level security;
create policy shiki_tenant_isolation on workflow_webhook
    using ((select shiki_rls_tenant()) is null or tenant_id = (select shiki_rls_tenant()))
    with check ((select shiki_rls_tenant()) is null or tenant_id = (select shiki_rls_tenant()));

-- URL の引き当て（RLS の対象外）。受け口の行と同じ Tx で書き換える。受け口が消えたら経路も消える。
create table workflow_webhook_route (
    token_hash bytea not null check (length(token_hash) = 32),
    tenant_id  text  not null,
    webhook_id uuid  not null,
    primary key (token_hash),
    foreign key (tenant_id, webhook_id) references workflow_webhook (tenant_id, webhook_id)
        on delete cascade
        deferrable initially immediate
);
-- 受け口ごとに経路は 1 つ（URL の作り直しは同じ Tx で入れ替える）。外部キーのカスケードの検索にも効く。
create unique index workflow_webhook_route_webhook_uq on workflow_webhook_route (tenant_id, webhook_id);

-- 受信の冪等記録。本文は持たない（発火の材料は trigger_firing.payload が持ち、起動したら消す）。
create table webhook_delivery (
    tenant_id   text        not null,
    id          bigint      generated always as identity,
    delivery_id uuid        not null,
    webhook_id  uuid        not null,
    trigger_id  text        not null,
    dedupe_key  text        not null,
    body_bytes  int         not null check (body_bytes >= 0),
    filtered    boolean     not null default false,
    received_at timestamptz not null default now(),
    primary key (tenant_id, id),
    unique (tenant_id, webhook_id, dedupe_key),
    foreign key (tenant_id, webhook_id) references workflow_webhook (tenant_id, webhook_id)
        on delete cascade
        deferrable initially immediate
);
-- 最近の受信（受け口ごとの新しい順）。外部キーのカスケードの検索にも効く。
create index webhook_delivery_recent_idx on webhook_delivery (tenant_id, webhook_id, id desc);
-- 保持の GC（テナントごとに古い順）。
create index webhook_delivery_gc_idx on webhook_delivery (tenant_id, received_at);

alter table webhook_delivery enable row level security;
alter table webhook_delivery force row level security;
create policy shiki_tenant_isolation on webhook_delivery
    using ((select shiki_rls_tenant()) is null or tenant_id = (select shiki_rls_tenant()))
    with check ((select shiki_rls_tenant()) is null or tenant_id = (select shiki_rls_tenant()));

-- Webhook のトリガの受け口の束縛。workflow_trigger は RLS の対象で、jsonb の取り出しは leakproof でないので、
-- 生成列にして普通の列の比較で引く（0134 の scope_table と同じ・docs/guides/db-maintenance.md §6）。
alter table workflow_trigger
    add column scope_webhook text generated always as (spec->'scope'->>'webhook') stored;
create index workflow_trigger_webhook_idx
    on workflow_trigger (tenant_id, scope_webhook)
    where enabled and kind = 'event' and source = 'webhook.received';

-- テナントの停止スイッチ（既定 false。オフの間は URL の発行・有効化・受信を断る・engine.md §5.7.1）。
alter table tenant
    add column if not exists workflow_webhook_enabled boolean not null default false;
