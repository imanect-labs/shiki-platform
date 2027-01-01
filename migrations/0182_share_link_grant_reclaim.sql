-- 組織の member から外れた人がリンクで得た権限を片付けるための、解錠の台帳の列と索引（#395・PIT-53）。
--
-- 索引: 片付けは 1 人の有効な行を引き、定期の掃除は有効な行を持つ人を (tenant_id, user_id) の順に少しずつ読む。
-- これまでの索引は link_id・node_id が先頭で、どちらも台帳の全行を読んでいた。
create index node_share_link_grant_holder_idx
    on node_share_link_grant (tenant_id, user_id)
    where revoked_at is null;

alter table node_share_link_grant
    -- 片付けると決めた時刻。組織へ戻った人の、前の在籍のときの行に立てる（member に戻った後でも片付ける）。
    add column reclaim_at timestamptz,
    -- 行が指すタプルがつないでいるストアにあると確かめ、外し始めた時刻。外した後に中断しても、次の回に行を消して
    -- 監査を書ける（無ければ、タプルの無い行がストアの取り違えなのか外し終えた行なのかを見分けられない）。外せなければ
    -- NULL に戻す。
    add column release_started_at timestamptz;
-- どちらも、解錠し直すと NULL に戻る（新しい付与なので片付けない）。
