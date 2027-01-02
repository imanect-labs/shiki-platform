//! macOS の管理環境設定。**管理者が強制した値だけ**を読む。本人が `defaults write` した値は見ない。

// CoreFoundation の環境設定の口は C の API しか無い。
#![allow(unsafe_code)]

use std::path::PathBuf;

use core_foundation::base::{CFType, TCFType};
use core_foundation::boolean::CFBoolean;
use core_foundation::string::CFString;
use core_foundation_sys::preferences::{CFPreferencesAppValueIsForced, CFPreferencesCopyAppValue};

use crate::key::Key;
use crate::layer::{Layer, Managed, NameMatch, RawValue};

pub(crate) fn read(domain: &str) -> Managed {
    let mut names: Vec<String> = Key::ALL.iter().map(|key| key.name().to_owned()).collect();
    // 知らない名前を知らせるために、配られたファイルに書かれた名前も確かめる。値はここからは取らない。
    for name in written_names(domain) {
        if !names.contains(&name) {
            names.push(name);
        }
    }
    Managed::from_layers(&[forced_values(domain, &names)], NameMatch::Exact)
}

fn forced_values(domain: &str, names: &[String]) -> Layer {
    let domain = CFString::new(domain);
    let values = names
        .iter()
        .filter_map(|name| {
            let key = CFString::new(name);
            // SAFETY: 2 つとも、この呼び出しの間生きている CFString。
            let forced = unsafe {
                CFPreferencesAppValueIsForced(
                    key.as_concrete_TypeRef(),
                    domain.as_concrete_TypeRef(),
                )
            };
            if forced == 0 {
                return None;
            }
            let value = copy_value(&key, &domain).map_or(RawValue::Other, raw);
            Some((name.clone(), value))
        })
        .collect();
    Layer::Values(values)
}

fn copy_value(key: &CFString, domain: &CFString) -> Option<CFType> {
    // SAFETY: 2 つとも生きている CFString。返り値は Copy の規則なので、受け取った側が解放する。
    unsafe {
        let value =
            CFPreferencesCopyAppValue(key.as_concrete_TypeRef(), domain.as_concrete_TypeRef());
        (!value.is_null()).then(|| CFType::wrap_under_create_rule(value))
    }
}

fn raw(value: CFType) -> RawValue {
    if let Some(flag) = value.downcast::<CFBoolean>() {
        RawValue::Bool(flag.into())
    } else if let Some(text) = value.downcast::<CFString>() {
        RawValue::Text(text.to_string())
    } else {
        RawValue::Other
    }
}

fn written_names(domain: &str) -> Vec<String> {
    let base = PathBuf::from("/Library/Managed Preferences");
    let file = format!("{domain}.plist");
    let mut files = vec![base.join(&file)];
    if let Some(user) = std::env::var_os("USER") {
        files.push(base.join(user).join(&file));
    }
    files
        .iter()
        .filter_map(|path| plist::Value::from_file(path).ok())
        .filter_map(plist::Value::into_dictionary)
        .flat_map(|dictionary| dictionary.into_iter().map(|(name, _)| name))
        // 構成プロファイル自体の項目は、設定ではない。
        .filter(|name| !name.starts_with("Payload"))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// どの Mac にもある、強制されていない値（利用者の言語）を使う。読むだけで、何も書かない。
    #[test]
    fn a_value_the_administrator_did_not_force_is_ignored() {
        let domain = "app.imanect.shiki.desktop.unit-test-without-profile";
        let name = "AppleLanguages".to_owned();
        let present = copy_value(&CFString::new(&name), &CFString::new(domain));
        assert!(present.is_some(), "比べる値が無い");
        assert_eq!(forced_values(domain, &[name]), Layer::Values(Vec::new()));
        assert_eq!(read(domain), Managed::default());
    }

    #[test]
    fn preference_types() {
        assert_eq!(
            raw(CFBoolean::true_value().as_CFType()),
            RawValue::Bool(true)
        );
        assert_eq!(
            raw(CFString::new("x").as_CFType()),
            RawValue::Text("x".to_owned())
        );
        let number = core_foundation::number::CFNumber::from(1_i32);
        assert_eq!(raw(number.as_CFType()), RawValue::Other);
    }
}
