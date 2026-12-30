-- GET /me/notifications の差分取得に使う関数と部分索引。
--
-- 時刻で続きを引くと、先に始まって後から確定した Tx の行（時刻は Tx の開始）を取りこぼす。そこで続きの位置を
-- DB のスナップショット（pg_current_snapshot）で持ち、「前の位置では見えず、今の位置では見える」行だけを返す。

-- 行の xmin（32 ビット）を、基準の xid（まだ払い出していない xid）から遡って 64 ビットに直す。
-- 基準以後の xid は 1 周前として扱う（どのスナップショットからも見える古い行になり、範囲に入らない）。
create function shiki_full_xid(row_xid xid, upto pg_snapshot) returns xid8
    language sql immutable parallel safe
    return greatest(
        pg_snapshot_xmax(upto)::text::bigint
            - ((pg_snapshot_xmax(upto)::text::bigint - row_xid::text::bigint) & 4294967295),
        3
    )::text::xid8;

-- 行を最後に書いた Tx が、`after` では見えず `upto` では見えるか（渡すのは行の xmin）。
-- xid の並びはトップレベルの Tx だけを持つので、対象の行を SAVEPOINT の中で書かないこと。
create function shiki_committed_between(row_xid xid, after pg_snapshot, upto pg_snapshot) returns boolean
    language sql immutable parallel safe
    return pg_visible_in_snapshot(shiki_full_xid(row_xid, upto), upto)
        and not pg_visible_in_snapshot(shiki_full_xid(row_xid, upto), after);

-- 実行の失敗を、失敗のたびに 1 行だけ積まれる run.failed から、起きた順に引く（積むだけの表・失敗の分だけの部分索引）。
create index if not exists run_event_failed_idx
    on run_event (tenant_id, created_at, run_id)
    where kind = 'run.failed';

-- 承認待ちの記録がある run を本人ごとに引く（ワーカーの待ち直しで状態が running に戻っている間も拾う）。
create index if not exists generation_run_pending_actor_idx
    on generation_run (tenant_id, actor)
    where pending_approval is not null;

-- 本人が頼んだ回答のうち、終わったものを終わった順に引く（止めた回答は知らせないので載せない）。
-- updated_at を索引に入れるので、run のステップごとの保存（checkpoint）は HOT 更新でなくなる。ハートビートは索引の
-- ある lease_until を書くのでもともと HOT ではなく、増える分はステップの数だけなので受け入れる。
-- 大規模な既存 DB では、デプロイ前に手で先に作る（docs/guides/db-maintenance.md §1）。
create index if not exists generation_run_finished_actor_idx
    on generation_run (tenant_id, actor, updated_at)
    where status in ('done', 'failed');

-- 業務の承認の、その回の待ち始め。担当者の行は待つたびに入れ直すので、行の作成時刻がそのまま待ち始めになる
-- （台帳の created_at は、再実行で待ち直しても最初の回のまま）。
alter table workflow_approval_assignee add column created_at timestamptz not null default now();

-- チャットの承認の決定が、どの承認要求へのものか（generation_run.pending_approval の request_id）。tool_call_id は
-- 使い回されることがあり、取り直した run が別のツールの承認を求めたときに、前の決定を当ててしまう。NULL は
-- request_id を持たない要求への決定か、ローリング更新中に前の版の API が受けた決定。
alter table run_approval add column request_id uuid;
