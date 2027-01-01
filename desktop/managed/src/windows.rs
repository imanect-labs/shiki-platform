//! グループポリシー（`HKLM` と `HKCU` の `Software\Policies`）。コンピューターの設定がユーザーの設定に勝つ。

use windows_registry::{Key, Type, Value, CURRENT_USER, LOCAL_MACHINE};

use crate::key::POLICY_PATH;
use crate::layer::{Layer, Managed, NameMatch, RawValue};

/// `HRESULT_FROM_WIN32(ERROR_FILE_NOT_FOUND)`。ポリシーを 1 つも配っていなければ、キーが無い。
const NOT_FOUND: i32 = 0x8007_0002_u32 as i32;

pub(crate) fn read() -> Managed {
    let layers = [layer(LOCAL_MACHINE), layer(CURRENT_USER)];
    Managed::from_layers(&layers, NameMatch::IgnoreCase)
}

fn layer(root: &Key) -> Layer {
    let key = match root.open(POLICY_PATH) {
        Ok(key) => key,
        Err(error) if error.code().0 == NOT_FOUND => return Layer::Values(Vec::new()),
        Err(_) => return Layer::Unreadable,
    };
    // 一覧をなぞる口は、途中で読めなくなると黙って終わる。項目は名前で 1 つずつ読む。
    let Ok(listed) = key.values() else {
        return Layer::Unreadable;
    };
    let lookup = |name: &str| match key.get_value(name) {
        Ok(value) => Ok(Some(raw(value))),
        Err(error) if error.code().0 == NOT_FOUND => Ok(None),
        Err(error) => Err(error),
    };
    Layer::from_lookup(lookup, listed.map(|(name, _)| name))
}

fn raw(value: Value) -> RawValue {
    match value.ty() {
        Type::U32 => match u32::try_from(value) {
            Ok(0) => RawValue::Bool(false),
            Ok(1) => RawValue::Bool(true),
            _ => RawValue::Other,
        },
        Type::String => String::try_from(value).map_or(RawValue::Other, RawValue::Text),
        _ => RawValue::Other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registry_types() {
        assert_eq!(raw(Value::from(0_u32)), RawValue::Bool(false));
        assert_eq!(raw(Value::from(1_u32)), RawValue::Bool(true));
        assert_eq!(raw(Value::from(2_u32)), RawValue::Other);
        assert_eq!(raw(Value::from(1_u64)), RawValue::Other);
        assert_eq!(
            raw(Value::from("https://shiki.example.com")),
            RawValue::Text("https://shiki.example.com".to_owned())
        );
    }

    /// 実物のレジストリを読むだけ。書き込まない。
    #[test]
    fn a_missing_policy_key_is_empty() {
        let missing = CURRENT_USER.open(r"SOFTWARE\Policies\Imanect\no-such-key");
        assert_eq!(missing.map_err(|e| e.code().0).err(), Some(NOT_FOUND));
    }
}
