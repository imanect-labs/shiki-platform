-- 表示名でワークフローを引く（会話の図のボタンの `-> workflow 名前` が表示名のとき・shiki-test#110）照合のための
-- 列と索引（意思決定シート #121 で「索引を足す」と決まった）。
--
-- 照合は版の本文の display_name の前後から Unicode の空白（Rust の `char::is_whitespace` と同じ集合・
-- crates/artifact/src/search.rs の単体テストが照らし合わせる）を除いて完全一致で比べる。その値を生成列 display_key に
-- 持ち、(tenant_id, display_key) の btree 索引で引く。式（`->>`・`btrim`）の索引にしないのは、leakproof でない関数を
-- 含む式の索引はテナントの RLS（shiki_tenant_isolation・FORCE）の下で索引の条件に使えないため
-- （crates/storage/tests/rls_it.rs の rls_tables_have_no_index_that_rls_would_disable）。生成列の等号は RLS の下でも使える。
--
-- 生成列の追加は artifact_version の書き換えになる（作る間は読み書きが待たされる）。0139・0159・0172 と同じく
-- CONCURRENTLY は使わない。大きな表に当てるときはメンテナンスの時間に当てる。
alter table artifact_version
    add column if not exists display_key text
        generated always as (btrim(body ->> 'display_name', E'\u0009\u000a\u000b\u000c\u000d\u0020\u0085\u00a0\u1680\u2000\u2001\u2002\u2003\u2004\u2005\u2006\u2007\u2008\u2009\u200a\u2028\u2029\u202f\u205f\u3000')) stored;

create index if not exists artifact_version_display_key_idx
    on artifact_version (tenant_id, display_key)
    where display_key is not null;
