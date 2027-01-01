-- GET /me/notifications が差分を引く部分索引。大規模な既存 DB では、デプロイ前に手で先に作る
-- （docs/guides/db-maintenance.md §1）。
--
-- `create index if not exists` は、索引が既にあって何もしないときも、対象表の SHARE ロックをコミットまで持ち、書き込みを
-- 止める。そこで、有効な索引があるときは文そのものを実行しない。無効な索引（CONCURRENTLY の失敗の残り）は作り直す。
--
-- * run_event_failed_idx: 実行の失敗を、失敗のたびに 1 行だけ積まれる run.failed から、起きた順に引く（積むだけの表・
--   失敗の分だけの部分索引）。
-- * generation_run_pending_actor_idx: 承認待ちの記録がある run を本人ごとに引く（ワーカーの待ち直しで状態が running に
--   戻っている間も拾う）。
-- * generation_run_finished_actor_idx: 本人が頼んだ回答のうち、終わったものを終わった順に引く（止めた回答は知らせない
--   ので載せない）。updated_at を索引に入れるので、run のステップごとの保存（checkpoint）は HOT 更新でなくなる。
--   ハートビートは索引のある lease_until を書くのでもともと HOT ではなく、増える分はステップの数だけなので受け入れる。
set local lock_timeout = '5s';

do $$
declare
    i record;
    valid boolean;
begin
    for i in
        select * from (values
            ('run_event_failed_idx',
             'on run_event (tenant_id, created_at, run_id) where kind = ''run.failed'''),
            ('generation_run_pending_actor_idx',
             'on generation_run (tenant_id, actor) where pending_approval is not null'),
            ('generation_run_finished_actor_idx',
             'on generation_run (tenant_id, actor, updated_at) where status in (''done'', ''failed'')')
        ) as t (name, body)
    loop
        select x.indisvalid into valid from pg_index x where x.indexrelid = to_regclass(i.name);
        continue when valid;
        if valid is not null then
            execute format('drop index %I', i.name);
        end if;
        execute format('create index %I %s', i.name, i.body);
    end loop;
end
$$;
