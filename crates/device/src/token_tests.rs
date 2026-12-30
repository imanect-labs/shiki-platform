use super::*;
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use serde_json::{json, Value};

const NOW: i64 = 1_800_000_000;
const ISSUER: &str = "https://shiki.example.com";

fn key(master: u8) -> TokenKey {
    TokenKey::derive_from_master(&[master; 32]).unwrap()
}

fn claims() -> AccessClaims {
    AccessClaims {
        device_id: Uuid::from_u128(1),
        user_id: "user-1".into(),
        tenant_id: "acme".into(),
        generation: 3,
        thumbprint: KeyThumbprint::parse(&URL_SAFE_NO_PAD.encode([7u8; 32])).unwrap(),
    }
}

/// 正しい中身の 1 項目を変え、正しい鍵で署名する（鍵は合うが中身が違うトークン）。
fn signed_with(typ: &str, change: impl FnOnce(&mut Value)) -> String {
    let mut body = json!({
        "iss": ISSUER, "aud": AUDIENCE, "sub": "user-1", "tenant": "acme",
        "device": Uuid::from_u128(1), "gen": 3,
        "cnf": {"jkt": claims().thumbprint.as_str()},
        "iat": NOW, "exp": NOW + ACCESS_TOKEN_TTL_SECS,
    });
    change(&mut body);
    let header = Header {
        typ: Some(typ.into()),
        ..Header::new(Algorithm::HS256)
    };
    let key = key(1);
    jsonwebtoken::encode(&header, &body, &EncodingKey::from_secret(key.0.as_slice())).unwrap()
}

#[test]
fn round_trips_the_claims() {
    let token = key(1).issue(ISSUER, &claims(), NOW).unwrap();
    assert_eq!(key(1).verify(ISSUER, &token, NOW), Ok(claims()));
    // 下の試験の土台（signed_with）が、変えなければ通ることも確かめる。
    let token = signed_with(TOKEN_TYPE, |_| {});
    assert_eq!(key(1).verify(ISSUER, &token, NOW), Ok(claims()));
}

#[test]
fn expires_after_five_minutes() {
    let token = key(1).issue(ISSUER, &claims(), NOW).unwrap();
    assert!(key(1).verify(ISSUER, &token, NOW + 299).is_ok());
    assert_eq!(
        key(1).verify(ISSUER, &token, NOW + 300),
        Err(TokenError::Expired)
    );
}

#[test]
fn rejects_tokens_for_other_products_and_servers() {
    for aud in ["shiki-connect", "shiki-ops", "shiki-llm", "shiki-api"] {
        let token = signed_with(TOKEN_TYPE, |b| b["aud"] = json!(aud));
        assert_eq!(
            key(1).verify(ISSUER, &token, NOW),
            Err(TokenError::Invalid),
            "{aud}"
        );
    }
    let token = signed_with(TOKEN_TYPE, |b| {
        b["iss"] = json!("https://other.example.com");
    });
    assert_eq!(key(1).verify(ISSUER, &token, NOW), Err(TokenError::Invalid));
    let token = signed_with("JWT", |_| {});
    assert_eq!(key(1).verify(ISSUER, &token, NOW), Err(TokenError::Invalid));
}

#[test]
fn rejects_missing_claims() {
    for field in [
        "iss", "aud", "sub", "tenant", "device", "gen", "cnf", "iat", "exp",
    ] {
        let token = signed_with(TOKEN_TYPE, |b| {
            b.as_object_mut().unwrap().remove(field);
        });
        assert_eq!(
            key(1).verify(ISSUER, &token, NOW),
            Err(TokenError::Invalid),
            "{field}"
        );
    }
    let token = signed_with(TOKEN_TYPE, |b| b["cnf"]["jkt"] = json!("short"));
    assert_eq!(key(1).verify(ISSUER, &token, NOW), Err(TokenError::Invalid));
}

#[test]
fn rejects_other_keys_and_changed_tokens() {
    let token = key(1).issue(ISSUER, &claims(), NOW).unwrap();
    assert_eq!(key(2).verify(ISSUER, &token, NOW), Err(TokenError::Invalid));

    let parts: Vec<&str> = token.split('.').collect();
    let mut body: Value =
        serde_json::from_slice(&URL_SAFE_NO_PAD.decode(parts[1]).unwrap()).unwrap();
    body["sub"] = json!("user-2");
    let body = URL_SAFE_NO_PAD.encode(body.to_string());
    let changed = format!("{}.{body}.{}", parts[0], parts[2]);
    assert_eq!(
        key(1).verify(ISSUER, &changed, NOW),
        Err(TokenError::Invalid)
    );

    let none = URL_SAFE_NO_PAD.encode(json!({"alg": "none", "typ": TOKEN_TYPE}).to_string());
    let unsigned = format!("{none}.{}.", parts[1]);
    assert_eq!(
        key(1).verify(ISSUER, &unsigned, NOW),
        Err(TokenError::Invalid)
    );
}

#[test]
fn the_signing_key_is_not_the_master_key_and_is_not_printed() {
    assert_ne!(*key(1).0, [1u8; 32]);
    assert_eq!(format!("{:?}", key(1)), "TokenKey(<redacted>)");
}
