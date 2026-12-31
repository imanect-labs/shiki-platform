-- 共有リンクの解錠の台帳を、人から引けるようにする（#395・PIT-53）。
--
-- 組織の member から外れた人がリンクで得た権限の片付けは、1 人の有効な行を引き、定期の掃除は有効な行を持つ人を
-- (tenant_id, user_id) の順に少しずつ読む。これまでの索引は link_id・node_id が先頭で、どちらも台帳の全行を読んでいた。
create index node_share_link_grant_holder_idx
    on node_share_link_grant (tenant_id, user_id)
    where revoked_at is null;
