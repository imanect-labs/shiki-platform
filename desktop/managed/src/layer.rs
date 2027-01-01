//! 置き場所ごとに読んだ生の値を、項目に直す。

use std::fmt;

use shiki_desktop_policy::ServerAddress;

use crate::key::{Feature, Key};

/// OS から読んだままの値。
///
/// `Debug` は中身の文字列を出さない（アドレスに資格情報が書かれていても、記録に残らないように）。
#[derive(Clone, PartialEq, Eq)]
pub enum RawValue {
    Bool(bool),
    Text(String),
    /// どちらでもない型。
    Other,
}

impl fmt::Debug for RawValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Bool(value) => write!(f, "Bool({value})"),
            Self::Text(_) => f.write_str("Text(…)"),
            Self::Other => f.write_str("Other"),
        }
    }
}

/// 1 つの置き場所（`HKLM`、`HKCU`、管理環境設定）の中身。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Layer {
    Values(Vec<(String, RawValue)>),
    /// 置き場所があるのに読めなかった。何が書いてあるか分からないので、制限する側に倒す。
    Unreadable,
}

impl Layer {
    /// 項目を名前で 1 つずつ読んで組み立てる。`listed` は置き場所にある名前の一覧で、知らない名前を
    /// 知らせるためだけに使う（一覧が途中で切れても、読む項目は欠けない）。
    #[cfg(any(windows, test))]
    pub(crate) fn from_lookup<E>(
        lookup: impl Fn(&str) -> Result<Option<RawValue>, E>,
        listed: impl IntoIterator<Item = String>,
    ) -> Self {
        let mut values = Vec::new();
        for key in Key::ALL {
            match lookup(key.name()) {
                Ok(Some(value)) => values.push((key.name().to_owned(), value)),
                Ok(None) => {}
                Err(_) => return Self::Unreadable,
            }
        }
        let unknown = listed.into_iter().filter(|name| {
            !Key::ALL
                .iter()
                .any(|key| key.name().eq_ignore_ascii_case(name))
        });
        values.extend(unknown.map(|name| (name, RawValue::Other)));
        Self::Values(values)
    }
}

/// 名前の比べ方。レジストリは大文字と小文字を区別せず、管理環境設定は区別する。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NameMatch {
    Exact,
    IgnoreCase,
}

/// 組織の設定を読んだときに見つかった問題。画面と診断に出す。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Problem {
    /// 知らない名前。無視する。英字と `_` だけの短い名前のほかは `None`。
    UnknownName(Option<String>),
    /// 型が違う。制限する側に倒した。
    WrongType(Key),
    /// 接続先のアドレスが使えない形。接続しない。
    BadAddress,
    /// 読めない置き場所があった。読めなかった項目は制限する側に倒した。
    Unreadable,
}

impl fmt::Display for Problem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownName(Some(name)) => {
                write!(f, "組織の設定に知らない名前があります: {name}")
            }
            Self::UnknownName(None) => f.write_str("組織の設定に知らない名前があります。"),
            Self::WrongType(key) => write!(
                f,
                "組織の設定 {} の型が違うため、制限する側にしました。",
                key.name()
            ),
            Self::BadAddress => f.write_str("組織が指定した接続先のアドレスが使えない形です。"),
            Self::Unreadable => f.write_str("組織の設定を読めなかったため、制限する側にしました。"),
        }
    }
}

/// 組織が決めた値。書かれていない項目は `None`。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Managed {
    /// `Some(None)` は、指定はあるが使えない。
    server: Option<Option<ServerAddress>>,
    features: [Option<bool>; Feature::ALL.len()],
    closed_network: Option<bool>,
    problems: Vec<Problem>,
}

impl Managed {
    /// `layers` は強い順。同じ項目は、先の置き場所が勝つ。型が違っても後ろの値には戻らない。
    pub fn from_layers(layers: &[Layer], names: NameMatch) -> Self {
        let mut managed = Self::default();
        let mut decided: Vec<Key> = Vec::new();
        for layer in layers {
            let Layer::Values(values) = layer else {
                managed.problems.push(Problem::Unreadable);
                for key in Key::ALL {
                    if !decided.contains(&key) {
                        managed.restrict(key);
                        decided.push(key);
                    }
                }
                continue;
            };
            for (name, value) in values {
                let found = Key::ALL.into_iter().find(|key| match names {
                    NameMatch::Exact => key.name() == name,
                    NameMatch::IgnoreCase => key.name().eq_ignore_ascii_case(name),
                });
                let Some(key) = found else {
                    managed.problems.push(Problem::UnknownName(printable(name)));
                    continue;
                };
                if decided.contains(&key) {
                    continue;
                }
                decided.push(key);
                managed.set(key, value);
            }
        }
        managed
    }

    fn set(&mut self, key: Key, value: &RawValue) {
        match (key, value) {
            (Key::ServerAddress, RawValue::Text(text)) => {
                let address = ServerAddress::parse(text).ok();
                if address.is_none() {
                    self.problems.push(Problem::BadAddress);
                }
                self.server = Some(address);
            }
            (Key::Feature(feature), RawValue::Bool(value)) => {
                self.features[feature.index()] = Some(*value);
            }
            (Key::ClosedNetwork, RawValue::Bool(value)) => self.closed_network = Some(*value),
            _ => {
                self.problems.push(Problem::WrongType(key));
                self.restrict(key);
            }
        }
    }

    fn restrict(&mut self, key: Key) {
        match key {
            Key::ServerAddress => self.server = Some(None),
            Key::Feature(feature) => self.features[feature.index()] = Some(false),
            Key::ClosedNetwork => self.closed_network = Some(true),
        }
    }

    /// 組織が指定した接続先。`Some(None)` は、指定が使えないので接続しない。
    pub fn server(&self) -> Option<Option<&ServerAddress>> {
        self.server.as_ref().map(Option::as_ref)
    }

    pub fn feature(&self, feature: Feature) -> Option<bool> {
        self.features[feature.index()]
    }

    pub fn closed_network(&self) -> Option<bool> {
        self.closed_network
    }

    pub fn problems(&self) -> &[Problem] {
        &self.problems
    }
}

/// 診断に出してよい名前か。OS から来た自由な文字列なので、短い英字だけを通す
/// （項目の名前の打ち間違いは分かり、トークンのような数字の混じる文字列は出ない）。
fn printable(name: &str) -> Option<String> {
    let plain = !name.is_empty()
        && name.len() <= 32
        && name.bytes().all(|b| b.is_ascii_alphabetic() || b == b'_');
    plain.then(|| name.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn values(list: &[(&str, RawValue)]) -> Layer {
        Layer::Values(
            list.iter()
                .map(|(name, value)| ((*name).to_owned(), value.clone()))
                .collect(),
        )
    }

    fn text(value: &str) -> RawValue {
        RawValue::Text(value.to_owned())
    }

    const SYNC: Feature = Feature::Sync;

    #[test]
    fn nothing_written_means_nothing_decided() {
        let managed = Managed::from_layers(&[values(&[]), values(&[])], NameMatch::IgnoreCase);
        assert_eq!(managed, Managed::default());
    }

    #[test]
    fn the_first_layer_wins() {
        let machine = values(&[
            ("AllowSync", RawValue::Bool(false)),
            ("ServerAddress", text("https://one.example.com/path")),
        ]);
        let user = values(&[
            ("AllowSync", RawValue::Bool(true)),
            ("AllowImport", RawValue::Bool(false)),
            ("ServerAddress", text("https://two.example.com")),
        ]);
        let managed = Managed::from_layers(&[machine, user], NameMatch::IgnoreCase);
        assert_eq!(managed.feature(SYNC), Some(false));
        assert_eq!(managed.feature(Feature::Import), Some(false));
        let machine_address = ServerAddress::parse("https://one.example.com").unwrap();
        assert_eq!(managed.server(), Some(Some(&machine_address)));
        assert!(managed.problems().is_empty());
    }

    #[test]
    fn a_wrong_type_restricts_and_does_not_fall_back() {
        let machine = values(&[
            ("AllowSync", text("1")),
            ("AutoUpdate", RawValue::Other),
            ("ClosedNetwork", text("false")),
            ("ServerAddress", RawValue::Bool(true)),
        ]);
        let user = values(&[
            ("AllowSync", RawValue::Bool(true)),
            ("ServerAddress", text("https://two.example.com")),
        ]);
        let managed = Managed::from_layers(&[machine, user], NameMatch::IgnoreCase);
        assert_eq!(managed.feature(SYNC), Some(false));
        assert_eq!(managed.feature(Feature::AutoUpdate), Some(false));
        assert_eq!(managed.closed_network(), Some(true));
        assert_eq!(managed.server(), Some(None));
        assert_eq!(managed.problems().len(), 4);
    }

    #[test]
    fn an_unusable_address_blocks_the_connection() {
        for bad in [
            "",
            "http://shiki.example.com",
            "https://user:pw@shiki.example.com",
        ] {
            let layer = values(&[("ServerAddress", text(bad))]);
            let managed = Managed::from_layers(&[layer], NameMatch::Exact);
            assert_eq!(managed.server(), Some(None), "{bad}");
            assert_eq!(managed.problems(), [Problem::BadAddress]);
        }
    }

    #[test]
    fn names_follow_the_rules_of_each_os() {
        let layer = values(&[("allowsync", RawValue::Bool(false))]);
        let windows = Managed::from_layers(std::slice::from_ref(&layer), NameMatch::IgnoreCase);
        assert_eq!(windows.feature(SYNC), Some(false));
        let mac = Managed::from_layers(&[layer], NameMatch::Exact);
        assert_eq!(mac.feature(SYNC), None);
        assert_eq!(
            mac.problems(),
            [Problem::UnknownName(Some("allowsync".to_owned()))]
        );
    }

    #[test]
    fn an_unknown_name_that_looks_like_a_path_is_not_repeated() {
        let layer = values(&[(r"C:\Users\someone\secret", RawValue::Bool(true))]);
        let managed = Managed::from_layers(&[layer], NameMatch::Exact);
        assert_eq!(managed.problems(), [Problem::UnknownName(None)]);
        let shown = format!("{} {managed:?}", managed.problems()[0]);
        assert!(!shown.contains("someone"), "{shown}");
    }

    #[test]
    fn a_token_written_as_a_name_is_not_repeated() {
        let token = format!("ghp_{}", "Ab3".repeat(12));
        let layer = values(&[(token.as_str(), RawValue::Bool(true))]);
        let managed = Managed::from_layers(&[layer], NameMatch::Exact);
        assert_eq!(managed.problems(), [Problem::UnknownName(None)]);
    }

    #[test]
    fn an_unreadable_layer_restricts_what_stronger_layers_did_not_decide() {
        let machine = values(&[("AllowSync", RawValue::Bool(true))]);
        let managed = Managed::from_layers(&[machine, Layer::Unreadable], NameMatch::IgnoreCase);
        assert_eq!(managed.feature(SYNC), Some(true));
        assert_eq!(managed.feature(Feature::Connect), Some(false));
        assert_eq!(managed.closed_network(), Some(true));
        assert_eq!(managed.server(), Some(None));
        assert_eq!(managed.problems(), [Problem::Unreadable]);
    }

    #[test]
    fn a_short_list_of_names_does_not_lose_a_restriction() {
        let lookup =
            |name: &str| Ok::<_, ()>((name == "AllowSync").then_some(RawValue::Bool(false)));
        // 一覧が空でも（読んでいる間に書き換わると切れる）、禁止は読める。
        for listed in [vec![], vec!["allowsync".to_owned(), "Typo".to_owned()]] {
            let typo = !listed.is_empty();
            let managed =
                Managed::from_layers(&[Layer::from_lookup(lookup, listed)], NameMatch::IgnoreCase);
            assert_eq!(managed.feature(SYNC), Some(false));
            assert_eq!(managed.problems().len(), usize::from(typo));
        }
        let failing = |name: &str| {
            if name == "AllowImport" {
                Err(())
            } else {
                Ok(None)
            }
        };
        assert_eq!(Layer::from_lookup(failing, []), Layer::Unreadable);
    }

    #[test]
    fn debug_does_not_show_the_text() {
        let layer = values(&[("ServerAddress", text("https://user:token@example.com"))]);
        assert!(!format!("{layer:?}").contains("token"));
    }
}
