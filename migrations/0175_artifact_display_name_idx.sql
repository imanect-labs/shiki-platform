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
--   代わりに次の 4 段にする（1 列 → 2 トリガー → 3 現行版の埋め戻し → 4 部分索引）。過去の版は照合に使わないので
--   NULL のまま。
--
-- ## 大規模な既存 DB への適用（事前に流せば起動時は何もしない）
--
-- 大きな DB では docs/guides/db-maintenance.md の §8 の手順で、デプロイ前に 1〜4 を手で流す（3 は分割して、
-- 4 は CONCURRENTLY で、**4 を最後に**）。この migration は表に触る前に**カタログだけを見て**、済んでいる段を
-- 飛ばす:
-- - 1・2: 列・トリガーがあれば何もしない（`ALTER TABLE`・`CREATE TRIGGER` の表のロックを取らない）。
-- - 3・4: 索引 `artifact_version_display_key_idx` があれば、埋め戻しは済んでいる（§8 は索引を最後に作る）とみなして
--   何もしない（表を読まない）。
-- 0062 と同じ理由で CONCURRENTLY はここに書かない（並列に起動した sqlx の migrator と deadlock する）。新規 DB・
-- 小さい DB・テストでは、この migration がそのまま 1〜4 を作る。

-- 列を埋める関数（表のロックを取らない）
create or replace function artifact_version_display_key() returns trigger
language plpgsql as $$
begin
    new.display_key := btrim(new.body ->> 'display_name', E'\u0009\u000a\u000b\u000c\u000d\u0020\u0085\u00a0\u1680\u2000\u2001\u2002\u2003\u2004\u2005\u2006\u2007\u2008\u2009\u200a\u2028\u2029\u202f\u205f\u3000');
    return new;
end
$$;

do $$
begin
    -- 1. 列（既定値の無い nullable・表は書き換えない）
    if not exists (
        select from pg_attribute
         where attrelid = 'artifact_version'::regclass and attname = 'display_key' and not attisdropped
    ) then
        alter table artifact_version add column display_key text;
    end if;

    -- 2. 新しい行・本文の更新を埋めるトリガー
    if not exists (
        select from pg_trigger
         where tgrelid = 'artifact_version'::regclass and tgname = 'artifact_version_display_key'
    ) then
        create trigger artifact_version_display_key
            before insert or update of body on artifact_version
            for each row execute function artifact_version_display_key();
    end if;

    -- 3・4. 索引がまだ無いとき（＝事前に流していない DB）だけ、現行版を埋めて索引を作る
    if to_regclass('artifact_version_display_key_idx') is null then
        update artifact_version v
           set display_key = btrim(v.body ->> 'display_name', E'\u0009\u000a\u000b\u000c\u000d\u0020\u0085\u00a0\u1680\u2000\u2001\u2002\u2003\u2004\u2005\u2006\u2007\u2008\u2009\u200a\u2028\u2029\u202f\u205f\u3000')
          from artifact a
         where a.tenant_id = v.tenant_id
           and a.id = v.artifact_id
           and a.current_version = v.version
           and v.display_key is null
           and v.body ? 'display_name';

        create index artifact_version_display_key_idx
            on artifact_version (tenant_id, display_key)
            where display_key is not null;
    end if;
end
$$;
