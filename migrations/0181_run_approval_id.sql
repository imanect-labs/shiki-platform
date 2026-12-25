-- 承認の決定を、承認要求ごとに固有の ID（approval_id）で結び付ける。
--
-- approval_id は承認を求めるたびにサーバが発行し、generation_run.pending_approval・SSE の承認要求・
-- 承認 API・この台帳・待機中のワーカーの照合で同じ値を使う。tool_call_id は画面の行との対応と監査のために残す。
-- input_sha256 は承認を求めた入力のハッシュ（決定を使う前に、実行する操作と突き合わせる）。

-- 既存の決定は監査に使うので消さない。行ごとに ID を振って残す（この ID はどの承認要求とも一致しない）。
alter table run_approval add column approval_id uuid not null default gen_random_uuid();
alter table run_approval alter column approval_id drop default;
-- 既存の行は入力のハッシュを持たない（null）。
alter table run_approval add column input_sha256 text;

-- 1 つの承認要求につき高々 1 決定（二重承認/却下の競合を拒否）。
alter table run_approval drop constraint run_approval_pkey;
alter table run_approval add primary key (run_id, approval_id);
