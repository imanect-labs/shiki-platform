//! 組織が設定できる項目。名前は ADMX と構成プロファイルの見本（`templates/`）にも書く。
//! 増やすときは 3 か所を揃える（`tests/templates.rs` が落とす）。

/// Windows のグループポリシーの置き場所（`HKLM` と `HKCU` の下）。
pub const POLICY_PATH: &str = r"SOFTWARE\Policies\Imanect\Shiki Desktop";

/// macOS の管理環境設定のドメイン。配布の版（preview など）に依らず同じ名前を読む。
pub const PREFERENCE_DOMAIN: &str = "app.imanect.shiki.desktop";

/// 組織が禁止できる機能（§9 の一覧）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Feature {
    Connect,
    Sync,
    Import,
    OnDemand,
    ExternalLaunchers,
    BrowserOperation,
    CodeExecution,
    AutoUpdate,
}

impl Feature {
    pub const ALL: [Self; 8] = [
        Self::Connect,
        Self::Sync,
        Self::Import,
        Self::OnDemand,
        Self::ExternalLaunchers,
        Self::BrowserOperation,
        Self::CodeExecution,
        Self::AutoUpdate,
    ];

    /// 組織の許可（端末管理ツールの指定か、サーバーの許可）が無ければ使えないか（§7）。
    pub fn needs_permission(self) -> bool {
        matches!(self, Self::CodeExecution)
    }

    /// 本人が何も選んでいないときの値。コード実行は本人が有効にするまで切っておく（§7）。
    pub fn default_enabled(self) -> bool {
        !matches!(self, Self::CodeExecution)
    }

    pub(crate) fn index(self) -> usize {
        self as usize
    }
}

/// 値の型。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// Windows は `REG_DWORD` の 0 / 1、macOS は真偽値。
    Bool,
    /// Windows は `REG_SZ`、macOS は文字列。
    Text,
}

/// 組織の設定の 1 項目。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Key {
    /// 接続先のサーバー。
    ServerAddress,
    /// 機能を許すか。`false` は禁止。`true` は許すだけで、使うかは本人が選ぶ。
    /// 自動更新だけは例外で、`true` も `false` も本人は変えられない。
    /// コード実行は、指定が無いときはサーバーの許可が要る。
    Feature(Feature),
    /// 閉域。`true` なら更新の確認を含め、外への通信をしない（NFR-2）。
    ClosedNetwork,
}

impl Key {
    pub const ALL: [Self; 10] = [
        Self::ServerAddress,
        Self::Feature(Feature::Connect),
        Self::Feature(Feature::Sync),
        Self::Feature(Feature::Import),
        Self::Feature(Feature::OnDemand),
        Self::Feature(Feature::ExternalLaunchers),
        Self::Feature(Feature::BrowserOperation),
        Self::Feature(Feature::CodeExecution),
        Self::Feature(Feature::AutoUpdate),
        Self::ClosedNetwork,
    ];

    /// レジストリの値の名前と、管理環境設定のキー。
    pub fn name(self) -> &'static str {
        match self {
            Self::ServerAddress => "ServerAddress",
            Self::Feature(Feature::Connect) => "AllowConnect",
            Self::Feature(Feature::Sync) => "AllowSync",
            Self::Feature(Feature::Import) => "AllowImport",
            Self::Feature(Feature::OnDemand) => "AllowOnDemand",
            Self::Feature(Feature::ExternalLaunchers) => "AllowExternalLaunchers",
            Self::Feature(Feature::BrowserOperation) => "AllowBrowserOperation",
            Self::Feature(Feature::CodeExecution) => "AllowCodeExecution",
            Self::Feature(Feature::AutoUpdate) => "AutoUpdate",
            Self::ClosedNetwork => "ClosedNetwork",
        }
    }

    pub fn kind(self) -> Kind {
        match self {
            Self::ServerAddress => Kind::Text,
            Self::Feature(_) | Self::ClosedNetwork => Kind::Bool,
        }
    }
}
