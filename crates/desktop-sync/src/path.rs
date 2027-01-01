//! 同期するフォルダからの相対パス。

use std::fmt;

/// 同期するフォルダからの相対パス。区切りは `/`。空・`.`・`..`・空の要素を持たない。
///
/// PC や Drive で使えない名前（`a?.txt` など）も持てる。使えるかどうかは [`crate::name_problem`] で判断し、
/// 使えないものは「同期できない項目」として返す（ここで断ると、呼び出し側が一覧から落として、削除と区別できなくなる）。
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RelPath(Box<str>);

/// 相対パスとして読めない。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InvalidPath;

impl fmt::Display for InvalidPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("相対パスとして読めません")
    }
}

impl std::error::Error for InvalidPath {}

impl RelPath {
    pub fn parse(path: &str) -> Result<Self, InvalidPath> {
        let bad =
            |part: &str| part.is_empty() || part == "." || part == ".." || part.contains('\0');
        if path.split('/').any(bad) {
            return Err(InvalidPath);
        }
        Ok(Self(path.into()))
    }

    /// 要素を上から並べて作る。要素は、すでに [`RelPath`] から取り出したものか、検査した名前に限る。
    pub(crate) fn from_parts(parts: &[&str]) -> Self {
        Self(parts.join("/").into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// 最後の要素（ファイル名・フォルダ名）。
    pub fn name(&self) -> &str {
        self.0.rsplit_once('/').map_or(&self.0, |(_, name)| name)
    }

    /// 1 つ上のフォルダ。同期するフォルダの直下なら `None`。
    pub fn parent(&self) -> Option<&str> {
        self.0.rsplit_once('/').map(|(parent, _)| parent)
    }

    pub(crate) fn depth(&self) -> usize {
        self.0.matches('/').count()
    }

    /// この下にあるパスは、並べるとすべてこれ以降に続く（索引の範囲に使う。パスとしては使わない）。
    pub(crate) fn start_of_contents(&self) -> Self {
        Self(format!("{}/", self.0).into())
    }

    /// `from` の下にあるパスを、`to` の下に付け替える。`from` の下でなければ `None`。
    pub(crate) fn rebased(&self, from: &RelPath, to: &RelPath) -> Option<Self> {
        let rest = self.0.strip_prefix(from.as_str())?.strip_prefix('/')?;
        Some(Self(format!("{}/{rest}", to.0).into()))
    }
}

impl fmt::Display for RelPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 外へ出る形と空の要素を断る() {
        for bad in [
            "", "/", "/a", "a/", "a//b", ".", "..", "a/../b", "./a", "a\0b",
        ] {
            assert_eq!(RelPath::parse(bad), Err(InvalidPath), "{bad:?}");
        }
        assert_eq!(InvalidPath.to_string(), "相対パスとして読めません");
    }

    #[test]
    fn 名前と親を取り出し_付け替える() {
        let path = RelPath::parse("資料/見積/a.txt").unwrap();
        assert_eq!((path.name(), path.parent()), ("a.txt", Some("資料/見積")));
        assert_eq!(path.depth(), 2);
        let (from, to) = (
            RelPath::parse("資料").unwrap(),
            RelPath::parse("b").unwrap(),
        );
        assert_eq!(
            path.rebased(&from, &to).unwrap().to_string(),
            "b/見積/a.txt"
        );
        // 名前の先頭が同じだけのフォルダは、下ではない。
        let near = RelPath::parse("資料2/a.txt").unwrap();
        assert_eq!(near.rebased(&from, &to), None);
    }
}
