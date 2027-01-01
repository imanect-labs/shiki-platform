//! テナント境界を持つテーブルの**単一定義**（#420）。
//!
//! テナント撤去（[`crate::StorageService::purge_tenant`]）とテナント移行（`shiki-admin retenant`）は
//! 「`tenant_id` を持つ全テーブル」を対象にする必要がある。両者はこれまで**テーブル名を手で列挙**して
//! いたため、新しいテーブルが増えるたびに漏れ、`tenant_id` を持つ 51 テーブルに対して撤去は 13・
//! 移行は 11 しか触っていなかった。結果として:
//!
//! - **撤去**: チャット履歴（`thread`/`message`/`generation_run`）・RAG の本文（`rag_chunk`）・
//!   構造化データ（`data_table`/`data_record`）・ワークフロー実行履歴・利用量が**削除されず残った**。
//!   「テナントを削除した」という約束（SAAS.2）を満たしていなかった。
//! - **移行**: 同じテーブル群が旧 `tenant_id` に取り残され、移行後のテナントからは消えたように見えた。
//!
//! そこで**一覧を持つのをやめ**、`information_schema` から実行時に導出する。持つのは
//! 「**対象外にするものとその理由**」だけ（[`PURGE_RETAINED`]）。新テーブルは自動的に対象に入る。
//! 導出結果が期待集合と一致することは結合テストが検査する（新テーブル追加時に CI が落ちる）。

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use sqlx::{PgPool, Postgres, Transaction};

use crate::error::StorageError;

/// テナント撤去で**削除しない**テーブルと、その理由。
///
/// ここに挙がっていない `tenant_id` 持ちテーブルはすべて削除対象になる（fail-closed 方向の既定）。
pub const PURGE_RETAINED: &[(&str, &str)] = &[
    (
        "audit_log",
        "削除の証跡として保持する（SAAS.2）。撤去そのものを記録する tenant.purge エントリもここに残る",
    ),
    (
        "tenant",
        "テナント台帳。行は tombstone（deleted）として残し、同名での再作成を検知する",
    ),
    (
        "audit_cited_chunk",
        "audit_log の引用チャンクの索引（#1074）。audit_log の行に従属するので、残す audit_log と一緒に残す",
    ),
    (
        "audit_chain_anchor",
        "保持期間で消した監査ログのチェーンの境目（#831）。残した audit_log を検証する起点なので一緒に残す",
    ),
    (
        "tenant_placement",
        "内部整数キー tenant_int の台帳（data-platform §3.2）。採番は不変・再利用しないため台帳と同じく残す",
    ),
];

/// retenant が **副産物（sidecar）まで含めて**移行できるテーブル。
///
/// テナント移行は DB 行を動かすだけでは完結しない。各サブシステムは行の外に状態を持つ:
///
/// | 移せない副産物 | 持ち主 |
/// |---|---|
/// | FGA タプル `artifact:<tenant>\|<id>` / `secret:` / `data_table:` / workflow の委譲 | authz |
/// | `rag_chunk.authz_tags` の `file:<tenant>\|...`・Qdrant payload・Tantivy の索引 | RAG |
/// | ミニアプリのバンドル実体 `miniapp-bundle/{tenant}/{sha}` | app-platform |
/// | 構造化データの部分インデックス（述語に tenant_id が焼き込まれている） | data |
///
/// retenant の FGA 移送は node / role / organization しか列挙しないため、上記を持つテナントを
/// 移行すると **行だけ新テナントへ移り副産物が旧テナントに残る**（認可が通らない・検索から消える・
/// バンドルが見つからない）。行を動かさない旧実装は「不完全だが一貫」だったが、全テーブルを
/// 動かす以上この不整合は許容できない。
///
/// そこで**ここに挙げたテーブル以外に行があれば移行を拒否する**（fail-closed・#420）。
/// サブシステムごとの副産物移行を実装したら、そのテーブルをここへ移す。
pub const RETENANT_SIDECAR_COMPLETE: &[&str] = &[
    // node/folder の FGA タプルとオブジェクトキーは retenant 本体が移送する。
    "node",
    "node_closure",
    "node_version",
    "pending_upload",
    "blob",
    // 物理キーも tenant prefix 配下なので retenant の prefix コピーで移送される。
    "blob_storage_object",
    "blob_storage_ref",
    "blob_storage_hold",
    "blob_storage_scope",
    // 共有リンク台帳は node タプルに従属し、独自の FGA オブジェクトを持たない。
    "node_share_link",
    "node_share_link_grant",
    // 直接の共有の写しも node タプルに従属する。subject はテナント名を含まないので、行の付け替えだけで足りる。
    "node_direct_share",
    // outbox は配送先が tenant_id を参照するだけで外部状態を持たない。
    "storage_event_outbox",
    "outbox_delivery",
    // directory は role タプルを retenant が移送する。
    "directory_user",
    "directory_role",
    // カスタム指示（#900）は本人の行だけで、FGA オブジェクトも索引も持たない。
    "user_custom_instruction",
    // 監査チェーンとテナント台帳は retenant 本体が扱う（監査は旧 tenant_id で検証・docs 参照）。
    "audit_log",
    "audit_cited_chunk",
    "audit_chain_anchor",
    "tenant",
    // 配置レジストリ（tenant_int / pool）は外部状態を持たない。tenant_id ごと付け替えれば
    // 内部整数キーが新 tenant_id へ移り、data_record 等の tenant_int と整合したままになる。
    "tenant_placement",
];

/// 副産物を移送できないサブシステムに行があれば、拒否理由を返す（`None` なら移行してよい）。
///
/// 行だけ動かすと「認可が通らない・検索から消える・バンドルが見つからない」不整合になるため、
/// 黙って進めずここで止める（fail-closed）。
pub fn sidecar_migration_blocker(counts: &[(String, i64)]) -> Option<String> {
    let blocked: Vec<String> = counts
        .iter()
        .filter(|(t, n)| *n > 0 && !RETENANT_SIDECAR_COMPLETE.contains(&t.as_str()))
        .map(|(t, n)| format!("{t}({n} 行)"))
        .collect();
    if blocked.is_empty() {
        return None;
    }
    Some(format!(
        "副産物を移送できないサブシステムに行があるため移行できません（#420）: {}\n\
         これらは FGA タプル・RAG 索引（authz_tags/Qdrant/Tantivy）・ミニアプリのバンドル実体・\n\
         構造化データの部分インデックスを旧テナントに残すため、行だけ移すと不整合になります。\n\
         該当サブシステムの副産物移行を実装するまで、このテナントは移行できません。",
        blocked.join(", ")
    ))
}

/// `tenant_id` 列を持つ実テーブルを、FK 依存の **子 → 親** 順で返す。
///
/// この順で `DELETE` すれば FK 違反を起こさない（子を先に消す）。`UPDATE`（移行）では
/// [`rename_tenant_rows`] が制約を commit 時検査へ遅延させるため順序は問わない。
pub async fn tenant_scoped_tables(pool: &PgPool) -> Result<Vec<String>, StorageError> {
    // ⚠️ `information_schema` は使わない（fable5 レビュー）。あちらは**現在ロールに権限がある列
    // しか返さない**（`has_column_privilege` で絞られる）ため、テーブル所有者以外の制限ロールで
    // 動かすと導出集合が黙って縮み、purge/retenant がそのテーブルを無言でスキップする
    // ——本モジュールが潰したはずの「消し忘れ」が無音で再発する。pg_catalog は権限で絞られない。
    // 辺の取得も pg_catalog なので、取得元がこれで揃う。
    let tables = tables_with_column(pool, "tenant_id").await?;
    child_first(pool, tables).await
}

/// `tenant_id` を持たず、内部整数キー `tenant_int` だけでテナント境界を持つテーブル（子 → 親順）。
///
/// 構造化データの索引テーブル（`data_index_*` / `data_link*` / `data_unique` と台帳・Task 15.2）は
/// 1 レコードにつき複数行を持つためキー幅を詰めており、`tenant_id`（text）を持たない
/// （docs/data-platform.md §3.2）。テナント撤去は `tenant_placement` で `tenant_int` を引いて消す。
/// テナント移行（rename）では `tenant_placement` の行ごと `tenant_int` が新 `tenant_id` へ移るので、
/// これらの行は書き換え不要。
pub async fn tenant_int_scoped_tables(pool: &PgPool) -> Result<Vec<String>, StorageError> {
    let with_id = tables_with_column(pool, "tenant_id").await?;
    let tables: Vec<String> = tables_with_column(pool, "tenant_int")
        .await?
        .into_iter()
        .filter(|t| !with_id.contains(t))
        .collect();
    child_first(pool, tables).await
}

/// 指定の列を持つ実テーブル（パーティション表は親だけ・leaf は親経由で扱う）。
async fn tables_with_column(pool: &PgPool, column: &str) -> Result<Vec<String>, StorageError> {
    // パーティション表（relkind 'p'）は親に対する DELETE/UPDATE が全パーティションへ及ぶので親だけを
    // 対象にし、leaf（relispartition）は除く（leaf を個別に並べると FK の辺が親とずれる）。
    let tables: Vec<String> = sqlx::query_scalar(
        "SELECT c.relname::text FROM pg_class c \
         JOIN pg_namespace n ON n.oid = c.relnamespace \
         JOIN pg_attribute a ON a.attrelid = c.oid \
         WHERE n.nspname = 'public' AND c.relkind IN ('r', 'p') AND NOT c.relispartition \
           AND a.attname = $1 AND a.attnum > 0 AND NOT a.attisdropped \
         ORDER BY c.relname",
    )
    .bind(column)
    .fetch_all(pool)
    .await?;
    Ok(tables)
}

/// FK の子 → 親順へ並べる（導出したテーブル名の識別子検査込み）。
async fn child_first(pool: &PgPool, tables: Vec<String>) -> Result<Vec<String>, StorageError> {
    for t in &tables {
        // 導出したテーブル名は SQL へ直接埋め込むため、識別子として安全な形だけを通す
        // （information_schema 由来なので通常は安全だが、埋め込み側で担保しない設計にしない）。
        if !is_plain_ident(t) {
            return Err(StorageError::Integrity(format!(
                "テナント境界テーブル名が識別子として不正: {t}"
            )));
        }
    }
    // ⚠️ `regclass::text` は使わない（CodeRabbit）。出力が search_path と引用規則に依存し、
    // public が search_path に無ければ `public.node`、要引用名なら `"Node"` になる。どちらでも
    // 下の集合照合が全て外れ、**辺が黙って捨てられて順序制約が消える**（DELETE が FK 違反で落ちる）。
    // pg_class.relname は裸名を返すので information_schema.table_name と必ず一致する。
    let edges: Vec<(String, String)> = sqlx::query_as(
        "SELECT child.relname::text, parent.relname::text \
         FROM pg_constraint c \
         JOIN pg_class child ON child.oid = c.conrelid \
         JOIN pg_class parent ON parent.oid = c.confrelid \
         WHERE c.contype = 'f' AND c.conrelid <> c.confrelid \
           AND c.connamespace = 'public'::regnamespace",
    )
    .fetch_all(pool)
    .await?;
    topo_child_first(&tables, &edges)
}

/// テナント移行（rename）: `tenant_id` を持つ全テーブルの行を `from` → `to` へ付け替える。
///
/// **すべての遅延可能な制約を commit 時検査へ倒す**。参照列に `tenant_id` を含む FK は、親を先に
/// 更新しても子を先に更新しても途中状態で必ず違反するため（migration 0061 のコメント参照）、
/// 遅延が唯一の解。テーブル順は任意でよい。
///
/// 返すのは (テーブル名, 更新行数)。`ON UPDATE CASCADE` の子は親の更新で先に移るため、
/// 自身の `UPDATE` が 0 行になることがある（正常）。
pub async fn rename_tenant_rows(
    tx: &mut Transaction<'_, Postgres>,
    tables: &[String],
    from: &str,
    to: &str,
) -> Result<Vec<(String, u64)>, StorageError> {
    sqlx::query("SET CONSTRAINTS ALL DEFERRED")
        .execute(&mut **tx)
        .await?;
    let mut moved = Vec::with_capacity(tables.len());
    for table in tables {
        let n = sqlx::query(&format!(
            "UPDATE public.{table} SET tenant_id = $2 WHERE tenant_id = $1"
        ))
        .bind(from)
        .bind(to)
        .execute(&mut **tx)
        .await?
        .rows_affected();
        moved.push((table.clone(), n));
    }
    Ok(moved)
}

/// `tenant_int` だけで境界を持つテーブル（[`tenant_int_scoped_tables`]・子 → 親順）から
/// テナントの行を消す。消した行数の合計を返す（配置が無いテナントは 0）。
pub async fn delete_tenant_int_rows(
    tx: &mut Transaction<'_, Postgres>,
    tables: &[String],
    tenant_id: &str,
) -> Result<u64, StorageError> {
    let mut n = 0;
    for table in tables {
        n += sqlx::query(&format!(
            "DELETE FROM public.{table} WHERE tenant_int = \
               (SELECT tenant_int FROM tenant_placement WHERE tenant_id = $1)"
        ))
        .bind(tenant_id)
        .execute(&mut **tx)
        .await?
        .rows_affected();
    }
    Ok(n)
}

/// `tenant_int` で境界を持つ各テーブルの当該テナント行数（撤去の検査・レポート用）。
pub async fn count_tenant_int_rows(
    pool: &PgPool,
    tables: &[String],
    tenant_id: &str,
) -> Result<Vec<(String, i64)>, StorageError> {
    let mut counts = Vec::with_capacity(tables.len());
    for table in tables {
        let n: i64 = sqlx::query_scalar(&format!(
            "SELECT COUNT(*) FROM public.{table} WHERE tenant_int = \
               (SELECT tenant_int FROM tenant_placement WHERE tenant_id = $1)"
        ))
        .bind(tenant_id)
        .fetch_one(pool)
        .await?;
        counts.push((table.clone(), n));
    }
    Ok(counts)
}

/// 撤去後に残るテナントの行（撤去の確認用）。
#[derive(Debug, Default)]
pub struct TenantRows {
    /// 消すはずの表に残る行（表名 → 件数。0 件の表は載せない）。
    pub residue: BTreeMap<String, u64>,
    /// 残してよい表（[`PURGE_RETAINED`]）の行（表名・理由・件数）。
    pub retained: Vec<(&'static str, &'static str, u64)>,
}

/// テナントの行を、消すはずの表と残してよい表に分けて数える。
///
/// テナント文脈つきで読む。文脈が無いと 0 行に見える表（RLS の厳格なポリシー）があり、
/// 残っているのに「0 件」と答えてしまうため。
pub async fn tenant_rows(
    pool: &PgPool,
    tenant: &authz::TenantId,
) -> Result<TenantRows, StorageError> {
    let tables = tenant_scoped_tables(pool).await?;
    let int_tables = tenant_int_scoped_tables(pool).await?;
    let mut tx = crate::db_tenant::begin_tenant_tx(pool, tenant).await?;
    let mut rows = TenantRows::default();
    let by_id = tables.iter().map(|t| {
        // querylint: allow(injection/format-sql) 表名は pg_catalog から導出し is_plain_ident を通したもの
        let sql = format!("SELECT COUNT(*) FROM public.{t} WHERE tenant_id = $1");
        (t, sql)
    });
    let by_int = int_tables.iter().map(|t| {
        // querylint: allow(injection/format-sql) 表名は pg_catalog から導出し is_plain_ident を通したもの
        let sql = format!(
            "SELECT COUNT(*) FROM public.{t} WHERE tenant_int = \
               (SELECT tenant_int FROM tenant_placement WHERE tenant_id = $1)"
        );
        (t, sql)
    });
    for (table, sql) in by_id.chain(by_int) {
        let n: i64 = sqlx::query_scalar(&sql)
            .bind(tenant.as_str())
            .fetch_one(&mut *tx)
            .await?;
        let n = n.unsigned_abs();
        if let Some((name, reason)) = PURGE_RETAINED.iter().find(|(name, _)| name == table) {
            rows.retained.push((name, reason, n));
        } else if n > 0 {
            rows.residue.insert(table.clone(), n);
        }
    }
    Ok(rows)
}

/// 各テーブルの当該テナント行数を数える（dry-run レポート用）。0 件のテーブルも返す
/// ——「触れないテーブルがある」ことを運用者が確認できるようにするため。
pub async fn count_tenant_rows(
    pool: &PgPool,
    tables: &[String],
    tenant_id: &str,
) -> Result<Vec<(String, i64)>, StorageError> {
    let mut counts = Vec::with_capacity(tables.len());
    for table in tables {
        let n: i64 = sqlx::query_scalar(&format!(
            "SELECT COUNT(*) FROM public.{table} WHERE tenant_id = $1"
        ))
        .bind(tenant_id)
        .fetch_one(pool)
        .await?;
        counts.push((table.clone(), n));
    }
    Ok(counts)
}

/// dry-run 用の行数レポートを整形する。**行のあるテーブルは全て列挙**し、0 件は件数だけ示す
/// ——旧実装は列挙したテーブルの件数しか出さず、触れていないテーブルの存在が運用者に見えなかった。
pub fn format_row_report(counts: &[(String, i64)], label: &str) -> String {
    let nonempty: Vec<&(String, i64)> = counts.iter().filter(|(_, n)| *n > 0).collect();
    let total: i64 = counts.iter().map(|(_, n)| *n).sum();
    let mut out = format!(
        "DB[{label}]: {} テーブル中 {} テーブルに行あり（計 {total} 行）",
        counts.len(),
        nonempty.len()
    );
    for (table, n) in nonempty {
        use std::fmt::Write as _;
        let _ = write!(out, "\n  {table}: {n}");
    }
    out
}

/// テナント配下の**全 org** を、`tenant_id` と `org` の両列を持つテーブルの行から導出する（#816）。
///
/// 1 テナントが複数 org を持つ構成（部署ごとの org 等）では、org ごとに
/// `organization:<tenant>|<org>` の FGA タプルがある。撤去が「登録簿の org 1 つ」しか剥がさないと、
/// 残りの org のタプルが列挙元（行）を失った孤児として共有ストアに残る（墓標化した名前空間の中
/// なので漏れはしないが、撤去の約束に反する）。一覧を手で持たず pg_catalog から導出するのは
/// [`tenant_scoped_tables`] と同じ理由（新テーブルが自動で対象に入る）。
///
/// **[`PURGE_RETAINED`] のテーブルは走査しない**: `audit_log` は追記のみで全テナント最大の表で、
/// `(tenant_id, org, …)` の索引を使っても、そのテナントの**監査履歴を全件**なめないと org の一覧が
/// 出ない（org ごとの先頭だけを拾うスキップ走査に頼れない）。撤去 1 回のために履歴全体を読む価値は無く、
/// org のタプルはその org の行（`directory_user` 等）と併存するので、保持対象を除いても取りこぼさない。
/// `tenant` 台帳の org は呼び出し側が引数で渡す（[`crate::StorageService::purge_tenant`]）。
pub async fn tenant_orgs(pool: &PgPool, tenant_id: &str) -> Result<Vec<String>, StorageError> {
    let tables: Vec<String> = sqlx::query_scalar(
        "SELECT c.relname::text FROM pg_class c \
         JOIN pg_namespace n ON n.oid = c.relnamespace \
         JOIN pg_attribute t ON t.attrelid = c.oid AND t.attname = 'tenant_id' \
              AND t.attnum > 0 AND NOT t.attisdropped \
         JOIN pg_attribute o ON o.attrelid = c.oid AND o.attname = 'org' \
              AND o.attnum > 0 AND NOT o.attisdropped \
         WHERE n.nspname = 'public' AND c.relkind = 'r' \
         ORDER BY c.relname",
    )
    .fetch_all(pool)
    .await?;
    let Some(sql) = tenant_orgs_sql(&tables)? else {
        return Ok(Vec::new());
    };
    let orgs: Vec<String> = sqlx::query_scalar(&sql)
        .bind(tenant_id)
        .fetch_all(pool)
        .await?;
    Ok(orgs)
}

/// [`tenant_orgs`] の UNION クエリを組む（対象が無ければ `None`）。保持対象は走査しない。
fn tenant_orgs_sql(tables: &[String]) -> Result<Option<String>, StorageError> {
    let mut selects = Vec::new();
    for t in tables {
        if PURGE_RETAINED.iter().any(|(retained, _)| retained == t) {
            continue;
        }
        // 導出したテーブル名は SQL へ直接埋め込むため、識別子として安全な形だけを通す。
        if !is_plain_ident(t) {
            return Err(StorageError::Integrity(format!(
                "テナント境界テーブル名が識別子として不正: {t}"
            )));
        }
        selects.push(format!(
            "SELECT org::text FROM public.{t} WHERE tenant_id = $1 AND org <> ''"
        ));
    }
    if selects.is_empty() {
        return Ok(None);
    }
    // UNION（ALL ではない）で重複を DB 側で畳む。順序は決定的にしておく（ログ・テスト用）。
    Ok(Some(format!(
        "SELECT org FROM ({}) o ORDER BY org",
        selects.join(" UNION ")
    )))
}

/// 識別子として安全か（小文字英数と `_` のみ）。
fn is_plain_ident(s: &str) -> bool {
    !s.is_empty()
        && s.chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

/// FK を辺（子 → 親）とみなし、子が親より先に来る順（＝削除順）へ並べる。
///
/// 対象集合の外を指す辺は無視する（例: `tenant_id` を持たないテーブルへの FK は、
/// テナント単位の削除では親が消えないので順序制約にならない）。
fn topo_child_first(
    tables: &[String],
    edges: &[(String, String)],
) -> Result<Vec<String>, StorageError> {
    let set: BTreeSet<&str> = tables.iter().map(String::as_str).collect();
    // parent → その親を消す前に消すべき子の数（indegree）。
    let mut indegree: BTreeMap<&str, usize> = tables.iter().map(|t| (t.as_str(), 0)).collect();
    let mut children_of: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for (child, parent) in edges {
        let (c, p) = (child.as_str(), parent.as_str());
        if !set.contains(c) || !set.contains(p) {
            continue;
        }
        children_of.entry(c).or_default().push(p);
        *indegree.entry(p).or_insert(0) += 1;
    }
    // 誰からも参照されていないテーブル＝先に消してよい。BTreeMap 由来で順序は決定的。
    let mut queue: VecDeque<&str> = indegree
        .iter()
        .filter(|(_, d)| **d == 0)
        .map(|(t, _)| *t)
        .collect();
    let mut order: Vec<String> = Vec::with_capacity(tables.len());
    while let Some(t) = queue.pop_front() {
        order.push(t.to_string());
        for p in children_of.get(t).into_iter().flatten() {
            let d = indegree.entry(p).or_insert(0);
            *d -= 1;
            if *d == 0 {
                queue.push_back(p);
            }
        }
    }
    if order.len() != tables.len() {
        // FK の循環。テナント単位の一括削除では解けないので、黙って部分削除せず落とす。
        let stuck: Vec<&str> = tables
            .iter()
            .map(String::as_str)
            .filter(|t| !order.iter().any(|o| o == t))
            .collect();
        return Err(StorageError::Integrity(format!(
            "テナント境界テーブルの FK に循環があり削除順を決められません: {stuck:?}"
        )));
    }
    Ok(order)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| (*x).to_string()).collect()
    }
    fn e(v: &[(&str, &str)]) -> Vec<(String, String)> {
        v.iter()
            .map(|(a, b)| ((*a).to_string(), (*b).to_string()))
            .collect()
    }
    fn pos(order: &[String], name: &str) -> usize {
        order.iter().position(|t| t == name).expect("含まれる")
    }

    #[test]
    fn child_comes_before_parent() {
        let order = topo_child_first(
            &s(&["a", "b", "c"]),
            &e(&[("b", "a"), ("c", "b")]), // c → b → a
        )
        .expect("順序");
        assert!(pos(&order, "c") < pos(&order, "b"));
        assert!(pos(&order, "b") < pos(&order, "a"));
    }

    #[test]
    fn edges_outside_the_set_are_ignored() {
        // 親が対象外（tenant_id を持たない）なら順序制約にならず、全テーブルが並ぶ。
        let order = topo_child_first(&s(&["a"]), &e(&[("a", "outside")])).expect("順序");
        assert_eq!(order, s(&["a"]));
    }

    #[test]
    fn cycle_is_rejected_instead_of_partial_order() {
        // 循環を黙って無視して部分削除すると FK 違反か削除漏れになる。明示的に落とす。
        let err = topo_child_first(&s(&["a", "b"]), &e(&[("a", "b"), ("b", "a")]))
            .expect_err("循環は拒否される");
        assert!(matches!(err, StorageError::Integrity(_)));
    }

    #[test]
    fn sidecar_guard_blocks_subsystems_it_cannot_migrate() {
        // 副産物を移送できるテーブルだけなら通す。
        let ok = [("node".to_string(), 5i64), ("blob".to_string(), 3)];
        assert!(sidecar_migration_blocker(&ok).is_none());
        // 0 件なら副産物も無いので通す（テーブルの存在自体は妨げにならない）。
        let empty = [("artifact".to_string(), 0i64)];
        assert!(sidecar_migration_blocker(&empty).is_none());
        // 行があるなら止める（黙って行だけ動かさない）。
        let blocked = [("node".to_string(), 5i64), ("artifact".to_string(), 2)];
        let msg = sidecar_migration_blocker(&blocked).expect("拒否される");
        assert!(
            msg.contains("artifact(2 行)"),
            "止めた理由が具体的であること: {msg}"
        );
        assert!(
            !msg.contains("node("),
            "移送できるテーブルは理由に挙げない: {msg}"
        );
    }

    #[test]
    fn tenant_orgs_sql_skips_retained_and_unions_the_rest() {
        let sql = tenant_orgs_sql(&s(&["audit_log", "directory_user", "node", "tenant"]))
            .expect("組める")
            .expect("対象あり");
        assert!(sql.contains("FROM public.directory_user WHERE tenant_id = $1"));
        assert!(sql.contains("FROM public.node WHERE tenant_id = $1"));
        assert!(sql.contains(" UNION "), "{sql}");
        // 保持対象（巨大な audit_log・台帳 tenant）は走査しない。
        assert!(!sql.contains("audit_log"), "{sql}");
        assert!(!sql.contains("public.tenant "), "{sql}");
        // 保持対象しか無ければクエリ自体を出さない。
        assert!(tenant_orgs_sql(&s(&["audit_log", "tenant"]))
            .expect("組める")
            .is_none());
        // 不正な識別子は埋め込まずに落とす。
        assert!(matches!(
            tenant_orgs_sql(&s(&["node; drop table x"])),
            Err(StorageError::Integrity(_))
        ));
    }

    #[test]
    fn rejects_unsafe_identifier() {
        assert!(is_plain_ident("node_share_link_grant"));
        assert!(!is_plain_ident("node; drop table x"));
        assert!(!is_plain_ident("Node"));
        assert!(!is_plain_ident(""));
    }
}
