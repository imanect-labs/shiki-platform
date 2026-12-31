use std::fmt;
use std::time::Duration;

use sha2::{Digest as _, Sha256};

use crate::error::{Error, Invalid, Result};

const MAX_NAME: usize = 64;

/// 本文やパスを紛れ込ませないよう、短い印に使う文字だけを受け取る。
fn is_name(s: &str) -> bool {
    (1..=MAX_NAME).contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':'))
}

/// 操作 ID。64 文字までの英数字と `-` `_` `.` `:`。
#[derive(Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct OperationId(String);

impl OperationId {
    pub fn new(id: &str) -> Result<Self> {
        if is_name(id) {
            Ok(Self(id.to_owned()))
        } else {
            Err(Error::Invalid(Invalid::OperationId))
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for OperationId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("OperationId(..)")
    }
}

/// 操作の種類（`file.replace` など）。使える文字は操作 ID と同じ。語彙は呼ぶ側の製品が決める。
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct Kind(String);

impl Kind {
    pub fn new(kind: &str) -> Result<Self> {
        if is_name(kind) {
            Ok(Self(kind.to_owned()))
        } else {
            Err(Error::Invalid(Invalid::Kind))
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Kind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Kind(..)")
    }
}

/// 内容の SHA-256。台帳は内容そのものを受け取らない。
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct Digest([u8; 32]);

impl Digest {
    pub fn new(sha256: [u8; 32]) -> Self {
        Self(sha256)
    }

    /// 手元にある小さな内容から作る。
    pub fn of(content: &[u8]) -> Self {
        Self(Sha256::digest(content).into())
    }

    pub fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }
}

impl fmt::Debug for Digest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Digest(..)")
    }
}

/// 台帳を束ねる相手。違うものを開こうとしたら断る。ファイルにはハッシュだけを残す。
#[derive(Clone, PartialEq, Eq)]
pub struct Binding {
    pub(crate) fields: [(BindingField, [u8; 32]); 4],
}

impl Binding {
    /// - `product`: 製品（`desktop` など）
    /// - `environment`: 接続先。同じサーバーに複数のテナントがあるなら、それも区別できる値にする
    /// - `device`: 登録した端末。利用者を切り替えたら変わる値にする
    /// - `root`: 対象のフォルダを表す値。フォルダを扱わない製品は `None`
    pub fn new(product: &str, environment: &str, device: &str, root: Option<&str>) -> Result<Self> {
        if [Some(product), Some(environment), Some(device), root].contains(&Some("")) {
            return Err(Error::Invalid(Invalid::Binding));
        }
        let hash = |field: BindingField, value: Option<&str>| {
            let mut h = Sha256::new();
            h.update(b"outpost-ledger/binding/");
            h.update(field.key());
            h.update([0, u8::from(value.is_some())]);
            h.update(value.unwrap_or_default());
            (field, h.finalize().into())
        };
        Ok(Self {
            fields: [
                hash(BindingField::Product, Some(product)),
                hash(BindingField::Environment, Some(environment)),
                hash(BindingField::Device, Some(device)),
                hash(BindingField::Root, root),
            ],
        })
    }
}

impl fmt::Debug for Binding {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Binding(..)")
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum BindingField {
    #[error("製品")]
    Product,
    #[error("接続先")]
    Environment,
    #[error("端末")]
    Device,
    #[error("対象のフォルダ")]
    Root,
}

impl BindingField {
    pub(crate) fn key(self) -> &'static str {
        match self {
            Self::Product => "product",
            Self::Environment => "environment",
            Self::Device => "device",
            Self::Root => "root",
        }
    }
}

/// 台帳の上限。達したら新しい操作・記録を断る。終わりの記録は、達していても受け付ける。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// 決着した記録を残す期間。過ぎたものは、次に開いたとき・操作を足したとき・大きさの上限に当たったときに消える。消えた操作 ID は、
    /// もう一度来ると「新しい」になる。
    pub keep_settled: Duration,
    /// 操作の件数（決着したものも含む）。
    pub max_operations: u64,
    /// 決着していない操作の件数（送る待ち行列は含まない）。
    pub max_unsettled: u64,
    /// 送る待ち行列の件数。
    pub max_queued: u64,
    /// 製品ごとの記録の件数。
    pub max_records: u64,
    /// 残した内容の大きさの合計（見積もり）。ファイルの大きさは、これより大きくなる。
    pub max_bytes: u64,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            keep_settled: Duration::from_hours(30 * 24),
            max_operations: 200_000,
            max_unsettled: 10_000,
            max_queued: 50_000,
            max_records: 500_000,
            max_bytes: 256 * 1024 * 1024,
        }
    }
}

/// 製品ごとの記録 1 件。`Debug` には鍵も値も出さない。
#[derive(Clone, PartialEq, Eq)]
pub struct Record {
    pub key: Vec<u8>,
    pub value: Vec<u8>,
}

impl fmt::Debug for Record {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Record(..)")
    }
}

/// 操作の終わり方。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// 済んだ。
    Done,
    /// しなかった。効果が無いと確かめられたときだけ使う。
    NotDone,
    /// 済んだかどうか分からない。決着とはみなさず、後で `Done` か `NotDone` にできる。
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    /// 今の起動の中で始めて、まだ終わっていない。
    Running,
    /// 前の起動で始めて、終わりの記録が無い。
    Interrupted,
    /// 済んだかどうか分からないと記録された。
    Unknown,
    /// 送る待ち行列にある。
    Queued,
    Done,
    NotDone,
}

impl State {
    /// 決着したか（済んだ・しなかった）。
    pub fn is_settled(self) -> bool {
        matches!(self, Self::Done | Self::NotDone)
    }
}

/// 台帳に残っている操作。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Operation {
    pub id: OperationId,
    pub kind: Kind,
    pub digest: Digest,
    pub state: State,
    /// 結果の digest。終わりの記録で渡されたときだけある。
    pub result: Option<Digest>,
    /// 始めた時刻（UNIX 時刻のミリ秒・端末の時計）。
    pub started_ms: u64,
    /// 送ろうとした回数。1 以上なら、相手に届いているかもしれない。
    pub attempts: u32,
}

/// 「始める」の結果。[`Begin::New`] のときだけ、操作をしてよい。
#[must_use = "New のときだけ操作をしてよい"]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Begin {
    /// 初めての操作。記録した。
    New,
    /// 決着済み。前の結果がついている。
    Settled(Operation),
    /// 始めた記録があり、決着していない。途中で止まったのか、今動いているのかは `state` で分かる。
    Unsettled(Operation),
    /// 同じ ID で、種類か内容が違う。何も記録していない。
    Conflict,
}
