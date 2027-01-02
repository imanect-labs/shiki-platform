-- 自分に共有された会話の一覧を、DB の候補から並びの順に引けるようにする（shiki-platform#649）。
--
-- 一覧（`ChatStore::list_shared_with_me`）は、OpenFGA の ListObjects の応答が上限（1,000 件）に届いたら、組織の生きている
-- 会話のうち自分が持ち主でないものを、更新の新しい順（`updated_at DESC, id DESC`）に 200 件ずつ引いて OpenFGA で絞る
-- （crates/chat/src/store/shared_with_me.rs・問うた数が 1,000 に届いたら止める）。これまでの索引（thread_owner_idx）は
-- 持ち主が先頭側にあるので、引くたびに組織の生きている会話をすべて読んで並べ直すことになる。
-- ドライブの node_shared_scan_idx（0154）と同じ形。大きな thread の表では、索引の作成に時間がかかる。

create index if not exists thread_shared_scan_idx
    on thread (tenant_id, org, updated_at, id)
    where deleted_at is null;
