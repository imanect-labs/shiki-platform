//! キーワード検索（空白で区切った語がすべて、どれかの欄に含まれる）。

/// 検索語に合うか。語は空白（全角も）で区切り、すべての語がどれかの欄に含まれれば合う（英字は大小を区別しない）。
/// 空の検索語はすべてに合う。
pub fn matches_query(fields: &[&str], q: &str) -> bool {
    let haystack: Vec<String> = fields.iter().map(|f| f.to_lowercase()).collect();
    q.split(|c: char| c.is_whitespace() || c == '\u{3000}')
        .filter(|t| !t.is_empty())
        .map(str::to_lowercase)
        .all(|term| haystack.iter().any(|h| h.contains(&term)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_terms_must_match_some_field() {
        let fields = ["議事録", "会議のメモを要点にまとめる", "Meeting"];
        assert!(matches_query(&fields, ""));
        assert!(matches_query(&fields, "  "));
        assert!(matches_query(&fields, "議事録"));
        assert!(matches_query(&fields, "議事録　要点"));
        assert!(matches_query(&fields, "meeting"));
        assert!(!matches_query(&fields, "議事録 予算"));
    }
}
