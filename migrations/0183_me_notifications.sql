-- GET /me/notifications の差分取得に使う関数と、業務の承認の待ち始めの列（索引は 0184）。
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

-- 列の追加は ACCESS EXCLUSIVE ロックを取る。バックアップなどの長い読み取りの後ろで待ち続けないよう、5 秒で打ち切る
-- （起動時の migration が失敗するだけで、再起動で再試行される）。索引と同じトランザクションにしないのは、この待ちの間、
-- 索引の対象表（run_event・generation_run）への書き込みまで止めないため。
set local lock_timeout = '5s';

-- 業務の承認の、その回の待ち始め。担当者の行は待つたびに入れ直すので、行の作成時刻がそのまま待ち始めになる
-- （台帳の created_at は、再実行で待ち直しても最初の回のまま）。
alter table workflow_approval_assignee add column created_at timestamptz not null default now();
