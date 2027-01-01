-- フォルダの中の変更の記録（`GET /folders/{id}/changes`・docs/shiki-desktop.md §5.2）。
--
-- 「範囲のフォルダ × その中のノード × 関わる相手」で 1 行。ノードが変わるたびに、祖先のうち差分を
-- 読まれているフォルダ（folder_change_scope）の数だけ書く。同じ
-- 組の変更は 1 行にまとめる（変わったことだけを残し、名前・操作した人・途中の版は持たない）。読む側は、ここで
-- 変わったノードを知り、今の状態を node から引く。
--
-- - 認可には使わない（正本は OpenFGA）。storage_event_outbox とは別の表で、outbox の消し方に依らない。
-- - `subject` が空の行は中身・場所の変化。空でない行は「相手の編集権限が変わった」印（`user:<id>`・
--   `role:<id>#member`・`org`・移動の途中を表す `!` と `*`。テナント名は入れない・node_direct_share と同じ形）。
-- - `seq` は書くときは NULL で、読むときに振る（crates/storage/src/service/folder_changes.rs）。書くときに番号を振ると、
--   番号の順とコミットの順が入れ替わり、後からコミットされた小さい番号を読み手が取りこぼす。
-- - node への外部キーは張らない（完全に削除したノードの「無くなった」を残す）。
-- - 期限を過ぎた行は storage::folder_change_gc が消す。
create table folder_change (
    tenant_id  text        not null,
    org        text        not null,
    folder_id  uuid        not null,
    node_id    uuid        not null,
    subject    text        not null default '',
    kind       text        not null check (kind in ('folder', 'file')),
    seq        bigint,
    changed_at timestamptz not null default clock_timestamp(),
    changed_on date        generated always as ((changed_at at time zone 'UTC')::date) stored,
    primary key (tenant_id, org, folder_id, node_id, subject)
);

-- 読まれているフォルダの行は、変わるたびに番号が消え、読まれるたびに振られる（索引の列なので HOT にならない）。死んだ行を
-- 溜めないよう、既定（2 割）より早く掃除する。
alter table folder_change set (autovacuum_vacuum_scale_factor = 0.05, autovacuum_analyze_scale_factor = 0.05);

-- 続きを番号の順に引く。
create index folder_change_seq_idx on folder_change (tenant_id, org, folder_id, seq) where seq is not null;
-- 番号の無い行を、そのフォルダの分だけ古い順に引く（1 つの行は、上とこれのどちらか一方にだけ入る）。
create index folder_change_pending_idx on folder_change (tenant_id, org, folder_id, changed_at) where seq is null;
-- 期限を過ぎた行の掃除（全テナント横断）だけに使う日付の索引。changed_at をそのまま索引にすると、上の「古い順」の問い合わせにも
-- 使えてしまい、当たる行が多いと見込んだプランナがこちらを選んで、ほかのフォルダの行を読み捨てる。
create index folder_change_expiry_idx on folder_change (changed_on);

-- 番号の払い出し。フォルダごとのロックの中で振るので、同じフォルダの番号の順は、見えるようになる順と一致する。
create sequence folder_change_seq as bigint;

-- RLS（0114 と同じポリシー・移行モード）。
alter table folder_change enable row level security;
alter table folder_change force row level security;
create policy shiki_tenant_isolation on folder_change
    using ((select shiki_rls_tenant()) is null or tenant_id = (select shiki_rls_tenant()))
    with check ((select shiki_rls_tenant()) is null or tenant_id = (select shiki_rls_tenant()));

-- 差分を読まれているフォルダ。ここにあるフォルダの分だけを記録する（誰も読んでいないフォルダのために、書き込みを重く
-- しない）。初めて読むときに行を作り、しばらく読まれなければ folder_change_gc が消す。
--
-- 行を作った時点で書き込み中だったトランザクションは、行を見ずに記録を省いているかもしれない。行のコミットの
-- 後に、node・node_closure・folder_change を書くロックを持っているトランザクションがすべて終わってから `ready` にし、
-- 一覧はその後で読む（CREATE INDEX CONCURRENTLY と同じ待ち方。ドライブに書いていないトランザクションは待たない）。
create table folder_change_scope (
    tenant_id text        not null,
    org       text        not null,
    folder_id uuid        not null,
    -- 消して作り直した行と区別する（前の行の続きの位置は使わせない）。
    id        uuid        not null default gen_random_uuid(),
    ready     boolean     not null default false,
    used_at   timestamptz not null default now(),
    primary key (tenant_id, org, folder_id)
);

alter table folder_change_scope enable row level security;
alter table folder_change_scope force row level security;
create policy shiki_tenant_isolation on folder_change_scope
    using ((select shiki_rls_tenant()) is null or tenant_id = (select shiki_rls_tenant()))
    with check ((select shiki_rls_tenant()) is null or tenant_id = (select shiki_rls_tenant()));

-- ---------------------------------------------------------------------------
-- 記録するトリガー。書き込みと必ず同じトランザクションになり、書く経路が増えても漏れない。
--
-- どれも先に、書き込んだテナント・組織に登録（folder_change_scope）があるかを見て、無ければ終える。
--
-- システム領域（node.system・祖先にシステム領域があるもの）の行は作らない。見えていたノードが入った・出たときは、
-- 祖先の付け替え（closure の削除・追加）と system の更新で拾う。
-- ゴミ箱にあるノードの移動・完全な削除も記録しない（入ったときに「ゴミ箱へ移された」を届けてある。はじめから見えて
-- いなかった人に、ゴミ箱の中身の数や消した時期を明かさない）。
--
-- まだ番号の無い行は、続きを読む側にとって「変わった」のままなので、書き直さない（読まれていないフォルダの分を軽く
-- する）。時刻だけは 1 分より古ければ進める（移動の直後か・期限の判定に使う）。書き直さないときも行ロックは取るので、
-- 同時に番号を振る処理とは入れ替わらない。
--
-- テナントの撤去は `shiki.folder_change = 'off'`（トランザクション限り）で止める（消した後に行を作り直さない）。
-- ---------------------------------------------------------------------------

-- 祖先の下に入った（作成・移動）。
create function shiki_folder_change_closure_insert() returns trigger
language plpgsql set search_path = pg_catalog, public, pg_temp as $$
declare
    system_ancestors uuid[];
    hidden uuid[] := '{}';
begin
    if not exists (
        select 1 from (select distinct tenant_id, org from new_rows) t
          join public.folder_change_scope w on w.tenant_id = t.tenant_id and w.org = t.org)
    then
        return null;
    end if;
    -- 新しい祖先は 1 文でまとめて入るので、祖先にシステム領域があるかは入った行だけで分かる（移る木の中にあれば、
    -- その下のノード自身が system）。ふつうは無いので、先に祖先だけを引いて済ませる。
    system_ancestors := array(
        select s.id from public.node s
          join (select distinct ancestor from new_rows where depth > 0) a on a.ancestor = s.id
         where s.system);
    if cardinality(system_ancestors) > 0 then
        hidden := array(
            select distinct descendant from new_rows
             where depth > 0 and ancestor = any (system_ancestors));
    end if;
    insert into public.folder_change (tenant_id, org, folder_id, node_id, kind)
    select c.tenant_id, c.org, c.ancestor, c.descendant, n.kind
      from new_rows c
      join public.folder_change_scope w
        on w.tenant_id = c.tenant_id and w.org = c.org and w.folder_id = c.ancestor
      join public.node n on n.tenant_id = c.tenant_id and n.id = c.descendant
     where c.depth > 0
       and not n.system
       and n.deleted_at is null
       and not (c.descendant = any (hidden))
    on conflict (tenant_id, org, folder_id, node_id, subject)
        do update set seq = null, changed_at = excluded.changed_at
        where folder_change.seq is not null or folder_change.changed_at < excluded.changed_at - interval '1 minute';
    return null;
end $$;

-- 祖先の下から出た（移動・完全な削除）。
create function shiki_folder_change_closure_delete() returns trigger
language plpgsql set search_path = pg_catalog, public, pg_temp as $$
begin
    if current_setting('shiki.folder_change', true) = 'off' then
        return null;
    end if;
    if not exists (
        select 1 from (select distinct tenant_id, org from old_rows) t
          join public.folder_change_scope w on w.tenant_id = t.tenant_id and w.org = t.org)
    then
        return null;
    end if;
    insert into public.folder_change (tenant_id, org, folder_id, node_id, kind)
    select c.tenant_id, c.org, c.ancestor, c.descendant, n.kind
      from old_rows c
      join public.folder_change_scope w
        on w.tenant_id = c.tenant_id and w.org = c.org and w.folder_id = c.ancestor
      join public.node n on n.tenant_id = c.tenant_id and n.id = c.descendant
     where c.depth > 0 and not n.system and n.deleted_at is null
    on conflict (tenant_id, org, folder_id, node_id, subject)
        do update set seq = null, changed_at = excluded.changed_at
        where folder_change.seq is not null or folder_change.changed_at < excluded.changed_at - interval '1 minute';
    return null;
end $$;

-- 中身・名前・ゴミ箱の出入りが変わった。
--
-- 変更前後の行の突き合わせは EXECUTE で書く。plpgsql が使い回す実行計画は 1 行向けのままになり、まとめて更新した件数の
-- 2 乗で遅くなる。EXECUTE なら、そのときの件数で計画が立つ。
create function shiki_folder_change_node_update() returns trigger
language plpgsql set search_path = pg_catalog, public, pg_temp as $$
begin
    if not exists (
        select 1 from (select distinct tenant_id, org from new_rows) t
          join public.folder_change_scope w on w.tenant_id = t.tenant_id and w.org = t.org)
    then
        return null;
    end if;
    execute $q$
        insert into public.folder_change (tenant_id, org, folder_id, node_id, kind)
        select c.tenant_id, c.org, c.ancestor, c.descendant, n.kind
          from new_rows n
          join old_rows o on o.id = n.id
          join public.node_closure c on c.tenant_id = n.tenant_id and c.descendant = n.id
          join public.folder_change_scope w
            on w.tenant_id = c.tenant_id and w.org = c.org and w.folder_id = c.ancestor
         where c.depth > 0
           and not n.system
           and (n.deleted_at is null or o.deleted_at is null)
           and (n.name, n.parent_id, n.blob_sha256, n.size_bytes, n.content_type, n.version, n.deleted_at,
                n.updated_at, n.system)
               is distinct from
               (o.name, o.parent_id, o.blob_sha256, o.size_bytes, o.content_type, o.version, o.deleted_at,
                o.updated_at, o.system)
        on conflict (tenant_id, org, folder_id, node_id, subject)
            do update set seq = null, changed_at = excluded.changed_at
            where folder_change.seq is not null
               or folder_change.changed_at < excluded.changed_at - interval '1 minute'
    $q$;
    return null;
end $$;

create trigger folder_change_closure_insert after insert on node_closure
    referencing new table as new_rows
    for each statement execute function shiki_folder_change_closure_insert();
create trigger folder_change_closure_delete after delete on node_closure
    referencing old table as old_rows
    for each statement execute function shiki_folder_change_closure_delete();
create trigger folder_change_node_update after update on node
    referencing old table as old_rows new table as new_rows
    for each statement execute function shiki_folder_change_node_update();
