//! 組織の設定、本人の設定、サーバーの禁止を合わせる。

use std::collections::{BTreeMap, BTreeSet};

use shiki_desktop_policy::ServerAddress;

use crate::key::Feature;
use crate::layer::{Managed, Problem};

/// 本人がこの PC で選んだ値。選んでいない機能は [`Feature::default_enabled`]。
#[derive(Debug, Clone, Default)]
pub struct Person {
    pub server: Option<ServerAddress>,
    pub choices: BTreeMap<Feature, bool>,
}

/// サーバーが禁じている機能と、許した機能。最後に受け取ったものを渡し、受け取っていなければ空にする。
#[derive(Debug, Clone, Default)]
pub struct ServerPolicy {
    pub forbidden: BTreeSet<Feature>,
    /// [`Feature::needs_permission`] の機能のうち、組織が許したもの。ほかの機能には使わない。
    pub permitted: BTreeSet<Feature>,
}

/// その値を誰が決めたか。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    Default,
    Person,
    Organization,
    Server,
}

impl Source {
    /// 本人が変えられない値の横に出す文。
    pub fn notice(self) -> Option<&'static str> {
        match self {
            Self::Organization | Self::Server => Some("組織が設定しています"),
            Self::Default | Self::Person => None,
        }
    }
}

/// 機能 1 つの、従う値。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Setting {
    pub enabled: bool,
    pub source: Source,
}

impl Setting {
    /// 本人が変えられないか。
    pub fn locked(self) -> bool {
        self.source.notice().is_some()
    }
}

/// 接続先。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServerChoice {
    Organization(ServerAddress),
    Person(ServerAddress),
    Unset,
    /// 組織の指定が使えない。本人の入れた先へは回さず、どこにもつながない。
    OrganizationInvalid,
}

impl ServerChoice {
    pub fn address(&self) -> Option<&ServerAddress> {
        match self {
            Self::Organization(address) | Self::Person(address) => Some(address),
            Self::Unset | Self::OrganizationInvalid => None,
        }
    }

    pub fn source(&self) -> Source {
        match self {
            Self::Organization(_) | Self::OrganizationInvalid => Source::Organization,
            Self::Person(_) => Source::Person,
            Self::Unset => Source::Default,
        }
    }
}

/// 更新の通信をしてはいけない理由。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpdateBlock {
    ClosedNetwork,
    AutoUpdateOff(Source),
}

/// アプリが従う値。
#[derive(Debug, Clone)]
pub struct Effective {
    server: ServerChoice,
    features: [Setting; Feature::ALL.len()],
    closed_network: bool,
    problems: Vec<Problem>,
}

impl Effective {
    pub fn merge(managed: &Managed, person: &Person, server: &ServerPolicy) -> Self {
        let address = match managed.server() {
            Some(Some(address)) => ServerChoice::Organization(address.clone()),
            Some(None) => ServerChoice::OrganizationInvalid,
            None => person
                .server
                .clone()
                .map_or(ServerChoice::Unset, ServerChoice::Person),
        };
        Self {
            server: address,
            features: Feature::ALL.map(|feature| decide(feature, managed, person, server)),
            closed_network: managed.closed_network().unwrap_or(false),
            problems: managed.problems().to_vec(),
        }
    }

    pub fn server(&self) -> &ServerChoice {
        &self.server
    }

    pub fn setting(&self, feature: Feature) -> Setting {
        self.features[feature.index()]
    }

    pub fn closed_network(&self) -> bool {
        self.closed_network
    }

    pub fn problems(&self) -> &[Problem] {
        &self.problems
    }

    /// 更新の確認とダウンロードをしてよいか。
    pub fn update_network(&self) -> Result<(), UpdateBlock> {
        if self.closed_network {
            return Err(UpdateBlock::ClosedNetwork);
        }
        let auto = self.setting(Feature::AutoUpdate);
        if auto.enabled {
            Ok(())
        } else {
            Err(UpdateBlock::AutoUpdateOff(auto.source))
        }
    }
}

fn decide(feature: Feature, managed: &Managed, person: &Person, server: &ServerPolicy) -> Setting {
    let fixed = |enabled, source| Setting { enabled, source };
    if server.forbidden.contains(&feature) {
        return fixed(false, Source::Server);
    }
    // 閉域では、更新の確認も起動しない。
    if feature == Feature::AutoUpdate && managed.closed_network() == Some(true) {
        return fixed(false, Source::Organization);
    }
    match managed.feature(feature) {
        Some(false) => return fixed(false, Source::Organization),
        // 自動更新は組織の値がそのまま従う値になる。ほかは「許す」だけで、使うかは本人が選ぶ。
        Some(true) if feature == Feature::AutoUpdate => return fixed(true, Source::Organization),
        None if feature.needs_permission() && !server.permitted.contains(&feature) => {
            return fixed(false, Source::Organization);
        }
        _ => {}
    }
    match person.choices.get(&feature) {
        Some(&enabled) => fixed(enabled, Source::Person),
        None => fixed(feature.default_enabled(), Source::Default),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layer::{Layer, NameMatch, RawValue};

    fn managed(list: &[(&str, RawValue)]) -> Managed {
        let values = list
            .iter()
            .map(|(name, value)| ((*name).to_owned(), value.clone()))
            .collect();
        Managed::from_layers(&[Layer::Values(values)], NameMatch::Exact)
    }

    fn address(text: &str) -> ServerAddress {
        ServerAddress::parse(text).unwrap()
    }

    #[test]
    fn server_beats_organization_beats_person() {
        for organization in [None, Some(false), Some(true)] {
            for choice in [None, Some(false), Some(true)] {
                for (forbidden, permitted) in
                    [(false, false), (false, true), (true, false), (true, true)]
                {
                    for feature in Feature::ALL {
                        let managed = organization.map_or_else(Managed::default, |value| {
                            managed(&[(crate::Key::Feature(feature).name(), RawValue::Bool(value))])
                        });
                        let mut person = Person::default();
                        if let Some(value) = choice {
                            person.choices.insert(feature, value);
                        }
                        let mut server = ServerPolicy::default();
                        if forbidden {
                            server.forbidden.insert(feature);
                        }
                        if permitted {
                            server.permitted.insert(feature);
                        }
                        let got = Effective::merge(&managed, &person, &server).setting(feature);
                        let own = choice.unwrap_or(feature.default_enabled());
                        let auto = feature == Feature::AutoUpdate;
                        // コード実行は、組織の指定かサーバーの許可が要る。
                        let unpermitted = feature == Feature::CodeExecution
                            && organization.is_none()
                            && !permitted;
                        let want = match (forbidden || unpermitted, organization) {
                            (true, _) | (false, Some(false)) => false,
                            (false, Some(true)) if auto => true,
                            _ => own,
                        };
                        assert_eq!(got.enabled, want, "{feature:?} {organization:?} {choice:?}");
                        let locked = forbidden
                            || unpermitted
                            || organization == Some(false)
                            || (auto && organization == Some(true));
                        assert_eq!(got.locked(), locked);
                    }
                }
            }
        }
    }

    #[test]
    fn code_execution_starts_off() {
        let effective = Effective::merge(
            &Managed::default(),
            &Person::default(),
            &ServerPolicy::default(),
        );
        assert!(!effective.setting(Feature::CodeExecution).enabled);
        assert!(effective.setting(Feature::AutoUpdate).enabled);
        assert_eq!(effective.update_network(), Ok(()));
        assert_eq!(effective.server(), &ServerChoice::Unset);
    }

    #[test]
    fn the_organization_address_replaces_the_persons() {
        let person = Person {
            server: Some(address("https://mine.example.com")),
            ..Person::default()
        };
        let none = ServerPolicy::default();
        let own = Effective::merge(&Managed::default(), &person, &none);
        assert_eq!(own.server().source(), Source::Person);

        let set = managed(&[(
            "ServerAddress",
            RawValue::Text("https://org.example.com".to_owned()),
        )]);
        let organization = Effective::merge(&set, &person, &none);
        assert_eq!(
            organization.server(),
            &ServerChoice::Organization(address("https://org.example.com"))
        );
        assert_eq!(
            organization.server().source().notice(),
            Some("組織が設定しています")
        );

        let broken = managed(&[(
            "ServerAddress",
            RawValue::Text("ftp://example.com".to_owned()),
        )]);
        let invalid = Effective::merge(&broken, &person, &none);
        assert_eq!(invalid.server().address(), None);
        assert_eq!(invalid.server().source(), Source::Organization);
    }

    #[test]
    fn a_closed_network_stops_updates_even_when_auto_update_is_on() {
        let set = managed(&[
            ("ClosedNetwork", RawValue::Bool(true)),
            ("AutoUpdate", RawValue::Bool(true)),
        ]);
        let effective = Effective::merge(&set, &Person::default(), &ServerPolicy::default());
        assert_eq!(effective.update_network(), Err(UpdateBlock::ClosedNetwork));
        assert!(!effective.setting(Feature::AutoUpdate).enabled);
    }
}
