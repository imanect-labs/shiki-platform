-- 表示名でワークフローを引く（会話の図のボタンの `-> workflow 名前` が表示名のとき・shiki-test#110）照合のための
-- 列と索引（意思決定シート #121 で「索引を足す」と決まった）。
--
-- 照合は**現行版**の本文の display_name の前後から Unicode の空白（Rust の `char::is_whitespace` と同じ集合・
-- crates/artifact/src/search.rs の単体テストが照らし合わせる）を除いて完全一致で比べる。その値を列 display_key に
-- 持ち、(tenant_id, display_key) の btree 索引で引く（crates/artifact/src/search.rs の `get_by_display_name`）。
--
-- ## 形の理由
--
-- - 式（`->>`・`btrim`）の索引にしない: leakproof でない関数を含む式の索引は、テナントの RLS
--   （shiki_tenant_isolation・FORCE）の下で索引の条件に使えない（crates/storage/tests/rls_it.rs）。列の等号は使える。
-- - STORED の生成列にしない: 追加すると artifact_version の全履歴の行を書き換え、その間は読み書きが止まる。
--   代わりに、
--   1. 既定値の無い nullable の列を足す（表は書き換えない・メタデータだけ）
--   2. 新しい版・本文の更新はトリガーが埋める
--   3. 既存の行は**現行版だけ**埋める（照合は現行版しか見ないので、過去の版は NULL のまま）
--   4. 埋まった行だけの部分索引を張る
--   の 4 段にする。どれも何度流しても同じ結果になる（IF NOT EXISTS・CREATE OR REPLACE・NULL の行だけ埋める）。
--
-- ## 大規模な既存 DB への適用
--
-- 3 の UPDATE（現行版の数だけ）と 4 の CREATE INDEX（表を 1 回読む・その間は書き込みが待たされる）は起動時
-- migration の中で走る。大きな DB では **デプロイ前に手で先に流す**（docs/guides/db-maintenance.md の §8・
-- 3 は分割して、4 は CONCURRENTLY で）。そうすれば、この migration の 3・4 はほぼ何もしない。
-- 0062 と同じ理由で CONCURRENTLY はここに書かない（並列に起動した sqlx の migrator と deadlock する）。

-- 1. 列（書き換えなし）
alter table artifact_version add column if not exists display_key text;

-- 2. 新しい行・本文の更新を埋める
create or replace function artifact_version_display_key() returns trigger
language plpgsql as $$
begin
    new.display_key := btrim(new.body ->> 'display_name', E'\u0009\u000a\u000b\u000c\u000d\u0020\u0085\u00a0\u1680\u2000\u2001\u2002\u2003\u2004\u2005\u2006\u2007\u2008\u2009\u200a\u2028\u2029\u202f\u205f\u3000');
    return new;
end
$$;

drop trigger if exists artifact_version_display_key on artifact_version;
create trigger artifact_version_display_key
    before insert or update of body on artifact_version
    for each row execute function artifact_version_display_key();

-- 3. 既存の現行版だけ埋める（まだ埋まっていない行だけ）
update artifact_version v
   set display_key = btrim(v.body ->> 'display_name', E'\u0009\u000a\u000b\u000c\u000d\u0020\u0085\u00a0\u1680\u2000\u2001\u2002\u2003\u2004\u2005\u2006\u2007\u2008\u2009\u200a\u2028\u2029\u202f\u205f\u3000')
  from artifact a
 where a.tenant_id = v.tenant_id
   and a.id = v.artifact_id
   and a.current_version = v.version
   and v.display_key is null
   and v.body ? 'display_name';

-- 4. 埋まった行だけの索引
create index if not exists artifact_version_display_key_idx
    on artifact_version (tenant_id, display_key)
    where display_key is not null;
