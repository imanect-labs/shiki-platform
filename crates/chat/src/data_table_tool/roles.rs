//! 状態の進め方の「部署」を、本人のテナントのディレクトリで部署の id へ引く（`data_table_create` / `_update`）。
//!
//! 引くのは API の共有ダイアログの部署の候補と同じ範囲（[`storage::DirectoryStore::search_roles`]・テナント＋組織）。
//! 名前の完全一致（表示名か id）が 1 つに決まるときだけ採る。部分一致しか無い・同じ名前が複数あるときは、
//! 候補を返して選び直させる（似た名前の部署へ黙って権限を付けない）。

use authz::AuthContext;

use super::spec::ResolvedRoles;

/// 候補として返す数の上限。
const MAX_CANDIDATES: usize = 5;
/// 1 回の検索で引く数（ディレクトリの上限）。
const SEARCH_LIMIT: usize = 50;
/// 読むページの上限（部分一致の数の上限 = SEARCH_LIMIT × MAX_PAGES）。
const MAX_PAGES: usize = 10;

/// 部署の 1 件（id・表示名）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoleEntry {
    pub id: String,
    pub display_name: String,
}

/// 部署のディレクトリ（本人のテナント・組織の範囲で、id か表示名の部分一致で引く）。
#[async_trait::async_trait]
pub trait RoleDirectory: Send + Sync {
    async fn search_roles(&self, ctx: &AuthContext, query: &str) -> Result<Vec<RoleEntry>, String>;
}

#[async_trait::async_trait]
impl RoleDirectory for storage::DirectoryStore {
    /// 部分一致を**続きのページまで**読む（先頭のページだけで「完全一致が 1 つ」と決めない）。上限のページを
    /// 読んでも続きがあれば、一つに決められないとして断る（似た名前の部署へ黙って付けない）。
    async fn search_roles(&self, ctx: &AuthContext, query: &str) -> Result<Vec<RoleEntry>, String> {
        let mut out = Vec::new();
        let mut cursor: Option<String> = None;
        for _ in 0..MAX_PAGES {
            let page = storage::DirectoryStore::search_roles(
                self,
                ctx,
                query,
                cursor.as_deref(),
                SEARCH_LIMIT,
            )
            .await
            .map_err(|e| {
                tracing::warn!(error = %e, "部署の検索に失敗");
                "部署を引けませんでした。".to_string()
            })?;
            out.extend(page.items.into_iter().map(|r| RoleEntry {
                id: r.id,
                display_name: r.display_name,
            }));
            match page.next_cursor {
                Some(c) => cursor = Some(c),
                None => return Ok(out),
            }
        }
        Err(format!(
            "「{query}」に当たる部署が多すぎて一つに決められません。部署の id で指定してください。"
        ))
    }
}

/// 部署の名前（か id）を部署の id へ引く。1 つでも決まらなければ、理由（候補つき）を返す。
pub async fn resolve_roles(
    dir: Option<&dyn RoleDirectory>,
    ctx: &AuthContext,
    names: &[String],
) -> Result<ResolvedRoles, String> {
    let mut out = ResolvedRoles::new();
    if names.is_empty() {
        return Ok(out);
    }
    let Some(dir) = dir else {
        return Err(
            "この環境では部署を名前で引けません。部署の列（type: role）を作り、who に {\"field\": 列} を指定してください。"
                .into(),
        );
    };
    for name in names {
        let found = dir.search_roles(ctx, name).await?;
        out.insert(name.clone(), pick(name, &found)?);
    }
    Ok(out)
}

/// 検索の結果から 1 つに決める（id の完全一致 → 表示名の完全一致が 1 件）。
fn pick(name: &str, found: &[RoleEntry]) -> Result<String, String> {
    if let Some(r) = found.iter().find(|r| r.id == name) {
        return Ok(r.id.clone());
    }
    let exact: Vec<&RoleEntry> = found.iter().filter(|r| r.display_name == name).collect();
    if let [one] = exact.as_slice() {
        return Ok(one.id.clone());
    }
    let list = |rs: &mut dyn Iterator<Item = &RoleEntry>| {
        rs.take(MAX_CANDIDATES)
            .map(|r| format!("{}（id: {}）", r.display_name, r.id))
            .collect::<Vec<_>>()
            .join("、")
    };
    if exact.len() > 1 {
        return Err(format!(
            "部署「{name}」が複数あります。id で指定してください: {}",
            list(&mut exact.into_iter())
        ));
    }
    if found.is_empty() {
        return Err(format!(
            "部署「{name}」が見つかりません。部署の正しい名前をユーザーに確かめてください。"
        ));
    }
    Err(format!(
        "部署「{name}」に完全に一致する部署がありません。近い部署: {}。どれか（名前か id）を指定し直してください。",
        list(&mut found.iter())
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(id: &str, name: &str) -> RoleEntry {
        RoleEntry {
            id: id.into(),
            display_name: name.into(),
        }
    }

    #[test]
    fn picks_only_an_exact_and_unique_match() {
        let found = [entry("sales", "営業部"), entry("sales-1", "営業部第一課")];
        assert_eq!(pick("営業部", &found).unwrap(), "sales");
        assert_eq!(pick("sales-1", &found).unwrap(), "sales-1");
        // 部分一致しか無ければ候補を返す（似た部署へ黙って付けない）。
        let err = pick("営業", &found).unwrap_err();
        assert!(err.contains("営業部第一課（id: sales-1）"), "{err}");
        // 同じ表示名が 2 つなら id で選ばせる。
        let dup = [entry("a", "営業部"), entry("b", "営業部")];
        assert!(pick("営業部", &dup).unwrap_err().contains("複数"));
        assert!(pick("人事部", &[]).unwrap_err().contains("見つかりません"));
    }
}
