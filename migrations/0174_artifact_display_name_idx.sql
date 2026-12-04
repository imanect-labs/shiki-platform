-- 表示名でワークフローを引く（会話の図のボタンの `-> workflow 名前` が表示名のとき・shiki-test#110）照合の索引。
--
-- 照合は現行版の本文の display_name の前後から Unicode の空白（Rust の `char::is_whitespace` と同じ集合）を除いて
-- 完全一致で比べる（crates/artifact/src/search.rs の `display_key!`）。この式は索引と**同じ式・同じ定数**で書く
-- （定数を変えると索引が使われなくなる。search.rs の単体テストが空白の集合を確かめる）。版の表の全件（全種類・全版）
-- を tenant で絞って式を評価していたのを、索引から引く形にする（意思決定シート #121）。
--
-- 0139・0159・0172 と同じく CONCURRENTLY は使わない（作る間は artifact_version への書き込みが待たされる）。大きな表に
-- 当てるときはメンテナンスの時間に当てるか、事前に同じ名前の索引を CONCURRENTLY で作っておく（if not exists で飛ばす）。
create index if not exists artifact_version_display_name_idx
    on artifact_version (tenant_id, btrim(body ->> 'display_name', E'\u0009\u000a\u000b\u000c\u000d\u0020\u0085\u00a0\u1680\u2000\u2001\u2002\u2003\u2004\u2005\u2006\u2007\u2008\u2009\u200a\u2028\u2029\u202f\u205f\u3000'))
    where body ? 'display_name';
