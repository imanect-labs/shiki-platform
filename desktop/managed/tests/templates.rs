//! 管理者へ配るひな形が、コードの読む項目とちょうど同じ名前を書いていること。

use std::collections::BTreeSet;

use plist::Value;
use roxmltree::{Document, Node};
use shiki_desktop_managed::{
    Key, Kind, Layer, Managed, NameMatch, RawValue, POLICY_PATH, PREFERENCE_DOMAIN,
};

const ADMX: &str = include_str!("../templates/ShikiDesktop.admx");
const ADML_JA: &str = include_str!("../templates/ja-JP/ShikiDesktop.adml");
const ADML_EN: &str = include_str!("../templates/en-US/ShikiDesktop.adml");
const PROFILE: &str = include_str!("../templates/shiki-desktop.mobileconfig");

fn code_names() -> BTreeSet<String> {
    Key::ALL.iter().map(|key| key.name().to_owned()).collect()
}

fn elements<'a>(document: &'a Document<'a>, name: &'a str) -> impl Iterator<Item = Node<'a, 'a>> {
    document
        .descendants()
        .filter(move |node| node.tag_name().name() == name)
}

#[test]
fn admx_names_exactly_the_keys_the_code_reads() {
    let document = Document::parse(ADMX).unwrap();
    let mut names = BTreeSet::new();
    for policy in elements(&document, "policy") {
        assert_eq!(policy.attribute("key"), Some(POLICY_PATH));
        // HKLM と HKCU の両方に配れる。
        assert_eq!(policy.attribute("class"), Some("Both"));
        let texts: Vec<_> = policy
            .descendants()
            .filter(|node| node.tag_name().name() == "text")
            .collect();
        let (name, kind) = match texts.as_slice() {
            [] => (policy.attribute("valueName").unwrap(), Kind::Bool),
            [text] => (text.attribute("valueName").unwrap(), Kind::Text),
            _ => panic!("1 つのポリシーに値が 2 つある"),
        };
        let key = Key::ALL.into_iter().find(|key| key.name() == name).unwrap();
        assert_eq!(key.kind(), kind, "{name}");
        if kind == Kind::Bool {
            for (element, value) in [("enabledValue", "1"), ("disabledValue", "0")] {
                let decimal = policy
                    .children()
                    .find(|node| node.tag_name().name() == element)
                    .and_then(|node| node.first_element_child())
                    .unwrap();
                assert_eq!(decimal.tag_name().name(), "decimal", "{name}");
                assert_eq!(decimal.attribute("value"), Some(value), "{name}");
            }
        }
        assert!(names.insert(name.to_owned()), "{name} が 2 回ある");
    }
    assert_eq!(names, code_names());
}

#[test]
fn both_languages_have_every_text_the_admx_refers_to() {
    let admx = Document::parse(ADMX).unwrap();
    let referenced = |prefix: &str| -> BTreeSet<String> {
        admx.descendants()
            .flat_map(|node| node.attributes())
            .filter_map(|attribute| attribute.value().strip_prefix(prefix)?.strip_suffix(')'))
            .map(str::to_owned)
            .collect()
    };
    let strings = referenced("$(string.");
    let presentations = referenced("$(presentation.");
    assert!(strings.len() > Key::ALL.len());
    for (language, source) in [("ja-JP", ADML_JA), ("en-US", ADML_EN)] {
        let adml = Document::parse(source).unwrap();
        let ids = |element: &str| -> BTreeSet<String> {
            adml.descendants()
                .filter(|node| node.tag_name().name() == element)
                .filter_map(|node| node.attribute("id"))
                .map(str::to_owned)
                .collect()
        };
        assert_eq!(ids("string"), strings, "{language}");
        assert_eq!(ids("presentation"), presentations, "{language}");
    }
}

#[test]
fn the_profile_names_exactly_the_keys_and_reads_without_problems() {
    let profile = Value::from_reader_xml(PROFILE.as_bytes()).unwrap();
    let content = profile
        .as_dictionary()
        .and_then(|root| root.get("PayloadContent"))
        .and_then(Value::as_array)
        .unwrap();
    assert_eq!(content.len(), 1);
    let settings = content[0].as_dictionary().unwrap();
    assert_eq!(
        settings.get("PayloadType").and_then(Value::as_string),
        Some(PREFERENCE_DOMAIN)
    );
    let values: Vec<(String, RawValue)> = settings
        .iter()
        .filter(|(name, _)| !name.starts_with("Payload"))
        .map(|(name, value)| {
            let raw = match value {
                Value::Boolean(flag) => RawValue::Bool(*flag),
                Value::String(text) => RawValue::Text(text.clone()),
                _ => RawValue::Other,
            };
            (name.clone(), raw)
        })
        .collect();
    let names: BTreeSet<String> = values.iter().map(|(name, _)| name.clone()).collect();
    assert_eq!(names, code_names());
    let managed = Managed::from_layers(&[Layer::Values(values)], NameMatch::Exact);
    assert_eq!(managed.problems(), []);
}
