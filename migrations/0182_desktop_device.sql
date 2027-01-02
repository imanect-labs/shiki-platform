-- Shiki Desktop を動かす PC（端末）の台帳（契約: docs/auth/desktop-device-protocol.md）。
--
-- desktop_device        = 登録した PC。失効しても行を残す（一覧と監査の突合のため）。失効・再ログイン待ちでは、
--                         更新用の情報のハッシュと、封をした Keycloak のトークンを消す。
-- desktop_device_grant  = 1 回限りのもの（登録の確認待ち・登録のコード・Web のセッションの引換券）。使うときに
--                         1 文で消すか種類を替えるので、同時に来ても 1 回しか通らない。利用者を止めるときは、端末より
--                         先にこの行を消す（登録の途中の人が、止めた後に端末を作れない）。
-- desktop_device_policy = 組織の設定。行が無ければ登録を許す。
--
-- 平文の秘密は持たない。コード・引換券・更新用の情報は SHA-256、Keycloak の offline のトークンは行に束縛した封
-- （crates/secrets の RowSeal）で持つ。

create table desktop_device (
    tenant_id        text        not null,
    org              text        not null,
    device_id        uuid        not null,
    user_id          text        not null,
    name             text        not null check (char_length(name) between 1 and 80),
    platform         text        not null check (platform in ('windows', 'macos')),
    os_version       text        not null default '',
    app_version      text        not null default '',
    -- 端末の公開鍵の指紋（RFC 7638）。証明のたびに公開鍵が届くので、鍵そのものは持たない。
    thumbprint       text        not null,
    -- 登録し直すたび・再ログインが要る状態にするたびに上げる。前の世代のトークンとセッションは通らない。
    generation       bigint      not null default 1,
    -- 最後に Keycloak で確かめた本人の情報（所属・ロール）。
    principal        jsonb       not null,
    refresh_hash     bytea       check (length(refresh_hash) = 32),
    upstream_sealed  bytea,
    upstream_nonce   bytea,
    encrypted_dek    bytea,
    dek_nonce        bytea,
    key_provider     text,
    enc_version      smallint,
    registered_at    timestamptz not null default now(),
    last_used_at     timestamptz not null default now(),
    -- 最後に Keycloak で利用者が有効だと確かめた時刻。
    verified_at      timestamptz not null default now(),
    -- Keycloak へ確かめている間の札（同じ端末の確かめを 1 本にする。落ちても時刻で外れる）。
    renewing_until   timestamptz,
    revoked_at       timestamptz,
    revoked_by       text,
    revoked_reason   text        check (revoked_reason in ('user', 'admin', 'user_disabled', 'logout')),
    primary key (tenant_id, device_id),
    check ((upstream_sealed is null) = (upstream_nonce is null)
       and (upstream_sealed is null) = (encrypted_dek is null)
       and (upstream_sealed is null) = (dek_nonce is null)
       and (upstream_sealed is null) = (key_provider is null)
       and (upstream_sealed is null) = (enc_version is null)),
    check ((revoked_at is null) = (revoked_reason is null)),
    -- 失効した端末に、使える秘密を残さない。
    check (revoked_at is null or (refresh_hash is null and upstream_sealed is null))
);
-- 1 つの鍵は 1 台だけ（失効した行も数える。失効した鍵の再登録を断る）。
create unique index desktop_device_key_uniq on desktop_device (tenant_id, thumbprint);
create index desktop_device_user_idx on desktop_device (tenant_id, user_id, registered_at desc);
create index desktop_device_org_idx on desktop_device (tenant_id, org, registered_at desc, device_id desc);
-- 利用者の端末を、全テナントでまとめて止める。
create index desktop_device_subject_idx on desktop_device (user_id) where revoked_at is null;

create table desktop_device_grant (
    tenant_id        text        not null,
    org              text        not null,
    grant_id         uuid        not null,
    -- pending = 本人の確認待ち、code = 登録のコード、claimed = コードを使い切り、登録の途中、
    -- web = Web のセッションの引換券。
    kind             text        not null check (kind in ('pending', 'code', 'claimed', 'web')),
    user_id          text        not null,
    secret_hash      bytea       not null check (length(secret_hash) = 32),
    thumbprint       text        not null,
    created_at       timestamptz not null default now(),
    expires_at       timestamptz not null,
    -- web だけ。
    device_id        uuid,
    generation       bigint,
    -- web 以外（登録する PC と、ログインした本人）。
    registration     jsonb,
    upstream_sealed  bytea,
    upstream_nonce   bytea,
    encrypted_dek    bytea,
    dek_nonce        bytea,
    key_provider     text,
    enc_version      smallint,
    primary key (tenant_id, grant_id),
    check ((kind = 'web') = (device_id is not null)
       and (kind = 'web') = (generation is not null)
       and (kind = 'web') = (registration is null)
       and (kind = 'web') = (upstream_sealed is null))
);
create unique index desktop_device_grant_secret_uniq on desktop_device_grant (tenant_id, secret_hash);
create index desktop_device_grant_expiry_idx on desktop_device_grant (tenant_id, expires_at);
create index desktop_device_grant_subject_idx on desktop_device_grant (user_id);

create table desktop_device_policy (
    tenant_id             text        not null,
    org                   text        not null,
    registration_allowed  boolean     not null,
    updated_by            text        not null,
    updated_at            timestamptz not null default now(),
    primary key (tenant_id, org)
);

-- RLS（0114 と同じポリシー・移行モード）。新しいテナント表は、作る migration で付ける（docs/guides/db-maintenance.md §5）。
alter table desktop_device enable row level security;
alter table desktop_device force row level security;
create policy shiki_tenant_isolation on desktop_device
    using ((select shiki_rls_tenant()) is null or tenant_id = (select shiki_rls_tenant()))
    with check ((select shiki_rls_tenant()) is null or tenant_id = (select shiki_rls_tenant()));
alter table desktop_device_grant enable row level security;
alter table desktop_device_grant force row level security;
create policy shiki_tenant_isolation on desktop_device_grant
    using ((select shiki_rls_tenant()) is null or tenant_id = (select shiki_rls_tenant()))
    with check ((select shiki_rls_tenant()) is null or tenant_id = (select shiki_rls_tenant()));
alter table desktop_device_policy enable row level security;
alter table desktop_device_policy force row level security;
create policy shiki_tenant_isolation on desktop_device_policy
    using ((select shiki_rls_tenant()) is null or tenant_id = (select shiki_rls_tenant()))
    with check ((select shiki_rls_tenant()) is null or tenant_id = (select shiki_rls_tenant()));
