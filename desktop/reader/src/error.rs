use crate::blocked::BlockReason;

/// 読めなかった理由。部品の名前と画面の文は入れない。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    /// OS の許可（macOS の「アクセシビリティ」）が無い。許可を求める画面はここでは出さない。
    PermissionRequired,
    /// 窓が閉じている。
    WindowClosed,
    /// 最小化されているか隠れていて、読むものが見えていない。
    NotVisible,
    /// 相手が、このアプリより強い権限（管理者など）で動いている。
    Elevated,
    /// 読まない相手。
    Blocked(BlockReason),
    /// 番号が古いか、その部品がもう無い（別の物に変わった）。読み直す。
    Stale,
    /// 相手のアプリが応答せず、上限の時間までに何も読めなかった。
    NotResponding,
    /// 応答しないアプリを読む仕事がいくつも残っていて、新しく始められない。
    Busy,
    /// 同じ位置に同じ大きさの窓が重なっていて、どれか決められない（macOS）。
    Ambiguous,
    /// この OS では読めない。
    Unsupported,
    /// OS が返したそのほかの失敗（番号だけ）。
    Os(i32),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::PermissionRequired => {
                f.write_str("画面の部品を読むには、OS の「アクセシビリティ」の許可が要ります")
            }
            Self::WindowClosed => f.write_str("窓が閉じています"),
            Self::NotVisible => f.write_str("窓が最小化されているか、隠れています"),
            Self::Elevated => f.write_str("管理者などの強い権限で動くアプリの窓は読めません"),
            Self::Blocked(reason) => write!(f, "{reason}の窓は読みません"),
            Self::Stale => f.write_str("番号が古くなっています。読み直してください"),
            Self::NotResponding => f.write_str("アプリが応答しません"),
            Self::Busy => f.write_str("応答しないアプリの読み取りが残っていて、始められません"),
            Self::Ambiguous => f.write_str("同じ位置に窓が重なっていて、どれか決められません"),
            Self::Unsupported => f.write_str("この OS では画面の部品を読めません"),
            Self::Os(code) => write!(f, "OS の呼び出しに失敗しました（{code:#010x}）"),
        }
    }
}

impl std::error::Error for Error {}
