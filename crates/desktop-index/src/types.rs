use std::fmt;
use std::time::Duration;

use uuid::Uuid;

use crate::error::{IndexError, Result};

/// 相対パスの長さの上限（UTF-8 のバイト数）。Tantivy の 1 語の上限（64KiB 弱）より小さくする。
pub const MAX_PATH_BYTES: usize = 32 * 1024;
/// 1 つのまとまりの長さの上限（UTF-8 のバイト数）。
pub const MAX_PASSAGE_BYTES: usize = 64 * 1024;
/// 1 ファイルの合計の上限（文章の UTF-8 のバイト数に、まとまりごとの付帯データの見積もりを足したもの）。
pub const MAX_FILE_BYTES: usize = 64 * 1024 * 1024;
/// 検索語の長さの上限（文字数）。
pub const MAX_QUERY_CHARS: usize = 1000;
/// 1 回の検索で返す件数の上限。
pub const MAX_HITS: usize = 100;

/// 許可したフォルダの id。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct FolderId(pub Uuid);

impl fmt::Display for FolderId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

/// 原本の digest。計算の仕方は呼ぶ側が決める（ここでは一致だけを見る）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Digest(pub [u8; 32]);

/// 許可したフォルダからの相対パス。区切りは、どの OS でも `/`。
///
/// 索引の中の名札としてだけ使い、ファイルは開かない。絶対パスを索引に入れないために形を確かめる。
#[derive(Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct RelPath(String);

impl RelPath {
    /// # Errors
    /// 空、絶対パス（`/`・`\`・ドライブ名で始まる）、`.`・`..`・空の要素、NUL を含む、長すぎる。
    pub fn parse(path: &str) -> Result<Self> {
        if path.len() > MAX_PATH_BYTES {
            return Err(IndexError::TooLarge {
                what: "相対パス",
                limit: MAX_PATH_BYTES,
            });
        }
        let bytes = path.as_bytes();
        let drive =
            bytes.first().is_some_and(u8::is_ascii_alphabetic) && bytes.get(1) == Some(&b':');
        let bad_component = path.split('/').any(|c| matches!(c, "" | "." | ".."));
        if bad_component || drive || path.starts_with('\\') || path.contains('\0') {
            return Err(IndexError::InvalidPath);
        }
        Ok(Self(path.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub(crate) fn file_name(&self) -> &str {
        self.0.rsplit('/').next().unwrap_or(&self.0)
    }
}

// 中身を持つ型の Debug は、ログに出しても本文・名前が漏れないように伏せる。
impl fmt::Debug for RelPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RelPath").finish_non_exhaustive()
    }
}

/// 原本の中の位置。意味は呼ぶ側が決め、入れた値をそのまま返す。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Location {
    /// ページ・シートなどの番号。
    pub page: Option<u64>,
    pub start: u64,
    pub end: u64,
}

/// 文章のまとまり。検索はこの単位で当たる。
#[derive(Clone, PartialEq, Eq)]
pub struct Passage {
    pub location: Location,
    pub text: String,
}

impl fmt::Debug for Passage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Passage")
            .field("location", &self.location)
            .finish_non_exhaustive()
    }
}

/// 索引に入れる 1 ファイル。文章が無くても（画像など）、ファイル名では見つかる。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceFile {
    pub path: RelPath,
    /// `passages` を取り出したときの原本の digest。
    pub digest: Digest,
    pub passages: Vec<Passage>,
}

/// まとまりごとに付けて保存するもの（パスを除く）の見積もり。中身の無いまとまりを大量に入れても、上限が効くようにする。
const PASSAGE_OVERHEAD: usize = 64;

impl SourceFile {
    /// 索引に入る量の見積もり。上限を超えていれば断る。
    pub(crate) fn weight(&self) -> Result<usize> {
        let mut total = 0;
        for p in &self.passages {
            if p.text.len() > MAX_PASSAGE_BYTES {
                return Err(IndexError::TooLarge {
                    what: "文章のまとまり",
                    limit: MAX_PASSAGE_BYTES,
                });
            }
            total += p.text.len() + PASSAGE_OVERHEAD + self.path.0.len();
        }
        if total > MAX_FILE_BYTES {
            return Err(IndexError::TooLarge {
                what: "ファイルの文章",
                limit: MAX_FILE_BYTES,
            });
        }
        Ok(total)
    }
}

/// 結果を返してよいかを、返す直前に確かめる口。呼ぶ側が実装する。
///
/// 索引のロックを持たずに呼ぶので、時間がかかってもほかの操作を止めない。同じファイルについて聞くのは、
/// 1 回の検索で 2 度まで（候補を選ぶときと、返す直前）。直前の答えを使い回さず、毎回いまの状態を答える。
pub trait SourceCheck {
    /// このフォルダは今も許可されているか。確かめられないときは `false`。
    fn folder_allowed(&self, folder: FolderId) -> bool;
    /// 原本の今の digest。ファイルが無い・読めない・確かめられないときは `None`（結果に出さない）。
    fn current_digest(&self, folder: FolderId, path: &RelPath) -> Option<Digest>;
}

/// 何を探すか。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SearchTarget {
    /// 本文。サーバーの検索と同じく、区切った語のどれかを含むものを点数の順に返す。
    Text,
    /// ファイル名（フォルダ名は見ない）。空白で区切った語をすべて含むもの。大文字と小文字、全角と半角を区別しない。
    FileName,
}

#[derive(Clone)]
pub struct SearchRequest<'a> {
    pub folders: &'a [FolderId],
    pub query: &'a str,
    pub target: SearchTarget,
    /// 返す件数（[`MAX_HITS`] まで）。
    pub limit: usize,
}

impl fmt::Debug for SearchRequest<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SearchRequest")
            .field("folders", &self.folders)
            .field("target", &self.target)
            .field("limit", &self.limit)
            .finish_non_exhaustive()
    }
}

/// 本文に当たったときの、位置と短い抜粋。
#[derive(Clone, PartialEq, Eq)]
pub struct Excerpt {
    pub location: Location,
    pub snippet: String,
}

impl fmt::Debug for Excerpt {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Excerpt")
            .field("location", &self.location)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Hit {
    pub folder: FolderId,
    pub path: RelPath,
    pub digest: Digest,
    /// 大きいほど合っている。比べられるのは、同じ検索の結果どうしだけ。
    pub score: f32,
    /// ファイル名の検索では `None`。
    pub excerpt: Option<Excerpt>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct SearchOutcome {
    pub hits: Vec<Hit>,
    /// ほかにも当たるものがあるかもしれない（確かめを通らない候補が多くて途中でやめた、または、検索の途中で許可が
    /// 外れた・原本が変わった分を除いた）。
    ///
    /// 確かめられないファイルにも当たったことが、ここから推測できる。呼ぶ側の中だけで使い、AI やサーバーに渡さない。
    pub truncated: bool,
    /// 許可されているが、索引を使えなかったフォルダ。ほかのフォルダの結果は返す。
    pub unavailable: Vec<(FolderId, IndexError)>,
}

/// 書き込みがどこまで進んだか。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WriteState {
    /// まとめて書くために溜めている。プロセスが落ちると失われ、検索にもまだ出ない。
    Pending,
    /// このフォルダにここまで渡した分は、すべてディスクに書いた。
    Committed,
}

/// 負荷の調整。範囲の外の値は、動く範囲に丸める。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Config {
    /// 書き込みに使うメモリの上限（全スレッドの合計・最小 15MB）。
    pub writer_memory_bytes: usize,
    /// 索引を作るスレッドの数（1〜4。1 本に 15MB 要るので、メモリの上限が先に効く）。ほかに、書き込み中だけ、
    /// 区分の管理とマージのスレッドが 1 本ずつ動く。
    pub writer_threads: usize,
    /// この数のファイルを溜めたら書く。
    pub batch_files: usize,
    /// この量の文章を溜めたら書く。
    pub batch_bytes: usize,
    /// 溜め始めてからこの時間が過ぎたら書く。
    pub batch_delay: Duration,
    /// 消した・入れ替えた内容を、この時間が過ぎた後の `maintain` でファイルからも消す。短いほど索引を書き直す回数が増える。
    pub erase_delay: Duration,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            writer_memory_bytes: 20_000_000,
            writer_threads: 1,
            batch_files: 200,
            batch_bytes: 8 * 1024 * 1024,
            batch_delay: Duration::from_secs(5),
            erase_delay: Duration::from_mins(10),
        }
    }
}

/// 1 スレッドが使うメモリの下限（Tantivy の決まり）。
const MIN_THREAD_MEMORY: usize = 15_000_000;

impl Config {
    /// （スレッドの数, 1 本あたりのメモリ）。
    pub(crate) fn writer_shape(&self) -> (usize, usize) {
        let memory = self.writer_memory_bytes.clamp(MIN_THREAD_MEMORY, 1 << 30);
        let threads = self
            .writer_threads
            .clamp(1, 4)
            .min(memory / MIN_THREAD_MEMORY);
        (threads, memory / threads)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn rel_path_rejects_absolute_and_parent() {
        for bad in [
            "",
            "/etc/x",
            "a//b",
            "a/",
            "../x",
            "a/../b",
            "./a",
            "C:/x",
            "c:x",
            "\\\\srv\\s",
            "a\0b",
        ] {
            assert_eq!(RelPath::parse(bad), Err(IndexError::InvalidPath), "{bad:?}");
        }
        let long = "a".repeat(MAX_PATH_BYTES + 1);
        assert!(matches!(
            RelPath::parse(&long),
            Err(IndexError::TooLarge { .. })
        ));
        let ok = RelPath::parse("営業/2026/見積..xlsx").unwrap();
        assert_eq!(ok.file_name(), "見積..xlsx");
    }

    #[test]
    fn debug_output_hides_content() {
        let path = RelPath::parse("秘密/名前.txt").unwrap();
        let location = Location {
            page: None,
            start: 0,
            end: 2,
        };
        let file = SourceFile {
            path: path.clone(),
            digest: Digest([0; 32]),
            passages: vec![Passage {
                location,
                text: "本文の秘密".into(),
            }],
        };
        let hit = Hit {
            folder: FolderId(Uuid::nil()),
            path,
            digest: Digest([0; 32]),
            score: 1.0,
            excerpt: Some(Excerpt {
                location,
                snippet: "本文の秘密".into(),
            }),
        };
        let request = SearchRequest {
            folders: &[],
            query: "秘密の語",
            target: SearchTarget::Text,
            limit: 1,
        };
        let out = format!("{file:?} {hit:?} {request:?}");
        assert!(!out.contains("秘密") && !out.contains("名前"), "{out}");
    }

    #[test]
    fn writer_shape_never_exceeds_memory() {
        let shape = |writer_memory_bytes, writer_threads| {
            Config {
                writer_memory_bytes,
                writer_threads,
                ..Config::default()
            }
            .writer_shape()
        };
        assert_eq!(shape(20_000_000, 4), (1, 20_000_000));
        assert_eq!(shape(60_000_000, 9), (4, 15_000_000));
        assert_eq!(shape(0, 0), (1, 15_000_000));
    }
}
