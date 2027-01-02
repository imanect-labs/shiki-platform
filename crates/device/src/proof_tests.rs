use super::*;
use ring::{
    rand::SystemRandom,
    signature::{EcdsaKeyPair, KeyPair, ECDSA_P256_SHA256_FIXED_SIGNING},
};
use serde_json::{json, Value};

const NOW: i64 = 1_800_000_000;
const JTI: &str = "test-jti-0123456789-0123";

/// 端末の役。契約の文書のとおりに証明を作る。
struct Device(EcdsaKeyPair);

impl Device {
    fn new() -> Self {
        let rng = SystemRandom::new();
        let alg = &ECDSA_P256_SHA256_FIXED_SIGNING;
        let der = EcdsaKeyPair::generate_pkcs8(alg, &rng).unwrap();
        Device(EcdsaKeyPair::from_pkcs8(alg, der.as_ref(), &rng).unwrap())
    }

    fn header(&self) -> Value {
        // 0x04 || x || y
        let point = self.0.public_key().as_ref();
        json!({"typ": "dpop+jwt", "alg": "ES256", "jwk": {
            "kty": "EC", "crv": "P-256",
            "x": URL_SAFE_NO_PAD.encode(&point[1..33]),
            "y": URL_SAFE_NO_PAD.encode(&point[33..]),
        }})
    }

    fn sign(&self, header: &Value, payload: &Value) -> String {
        let part = |v: &Value| URL_SAFE_NO_PAD.encode(v.to_string());
        let message = format!("{}.{}", part(header), part(payload));
        let sig = self
            .0
            .sign(&SystemRandom::new(), message.as_bytes())
            .unwrap();
        format!("{message}.{}", URL_SAFE_NO_PAD.encode(sig.as_ref()))
    }

    fn proof(&self, payload: &Value) -> String {
        self.sign(&self.header(), payload)
    }
}

fn target() -> Url {
    Url::parse("https://shiki.example.com/api/device/token").unwrap()
}

fn payload() -> Value {
    json!({"htm": "POST", "htu": target().as_str(), "iat": NOW, "jti": JTI})
}

/// 正しい中身の 1 項目だけを差し替える（`Null` なら消す）。
fn payload_with(field: &str, value: Value) -> Value {
    let mut p = payload();
    if value.is_null() {
        p.as_object_mut().unwrap().remove(field);
    } else {
        p[field] = value;
    }
    p
}

fn check(proof: &str, access_token: Option<&str>) -> Result<VerifiedProof, ProofError> {
    verify_proof(
        proof,
        &ProofExpectation {
            method: "POST",
            url: &target(),
            access_token,
            now: NOW,
        },
    )
}

#[test]
fn accepts_a_proof_made_as_the_contract_says() {
    let device = Device::new();
    let first = check(&device.proof(&payload()), None).unwrap();
    assert_eq!(first.jti, JTI);
    assert_eq!(
        KeyThumbprint::parse(first.thumbprint.as_str()),
        Some(first.thumbprint.clone())
    );
    // 同じ鍵なら同じ指紋、別の鍵なら別の指紋。
    let again = check(&device.proof(&payload()), None).unwrap();
    assert_eq!(again.thumbprint, first.thumbprint);
    let other = check(&Device::new().proof(&payload()), None).unwrap();
    assert_ne!(other.thumbprint, first.thumbprint);
}

/// RFC 9449 の例の公開鍵と指紋（§4.2 の `jwk` と §6.1 の `jkt`）。
#[test]
fn thumbprint_matches_the_rfc_example() {
    let got = KeyThumbprint::of_p256(
        "l8tFrhx-34tV3hRICRDY9zCkDlpBhF42UQUfWVAWBFs",
        "9VE4jf_Ok_o64zbTTlcuNJajHmt6v9TDVrU0CdvGRDA",
    );
    assert_eq!(got.as_str(), "0ZcOCORZNYy-DWpqq30jZyJGHTN0d2HglBV3uiguA4I");
}

#[test]
fn rejects_a_signature_by_another_key() {
    let (owner, thief) = (Device::new(), Device::new());
    // 盗んだ側が、持ち主の公開鍵を名乗って自分の鍵で署名する。
    let proof = thief.sign(&owner.header(), &payload());
    assert_eq!(check(&proof, None), Err(ProofError::BadSignature));
}

#[test]
fn rejects_a_changed_payload() {
    let device = Device::new();
    let proof = device.proof(&payload());
    let mut parts: Vec<&str> = proof.split('.').collect();
    let changed =
        URL_SAFE_NO_PAD.encode(payload_with("jti", json!("another-jti-0123456789")).to_string());
    parts[1] = &changed;
    assert_eq!(check(&parts.join("."), None), Err(ProofError::BadSignature));
}

#[test]
fn rejects_another_method_or_url() {
    let device = Device::new();
    for (field, value) in [
        ("htm", "GET"),
        ("htm", "post"),
        ("htu", "https://shiki.example.com/api/device/register"),
        ("htu", "https://other.example.com/api/device/token"),
        ("htu", "http://shiki.example.com/api/device/token"),
        ("htu", "https://shiki.example.com:8443/api/device/token"),
        ("htu", "https://shiki.example.com/api/device/token?x=1"),
        ("htu", "https://shiki.example.com/api/device/token#x"),
        ("htu", "https://user@shiki.example.com/api/device/token"),
        ("htu", "/api/device/token"),
    ] {
        let proof = device.proof(&payload_with(field, json!(value)));
        assert_eq!(
            check(&proof, None),
            Err(ProofError::WrongTarget),
            "{field}={value}"
        );
    }
}

#[test]
fn accepts_the_same_url_in_another_spelling() {
    let htu = json!("https://SHIKI.example.com:443/api/device/token");
    let proof = Device::new().proof(&payload_with("htu", htu));
    assert!(check(&proof, None).is_ok());
}

#[test]
fn rejects_a_proof_too_far_from_the_server_clock() {
    let device = Device::new();
    for (offset, ok) in [(-61, false), (-60, true), (60, true), (61, false)] {
        let got = check(
            &device.proof(&payload_with("iat", json!(NOW + offset))),
            None,
        );
        if ok {
            assert!(got.is_ok(), "{offset}");
        } else {
            assert_eq!(got, Err(ProofError::ClockSkew), "{offset}");
        }
    }
    // 端の値でも桁あふれしない。
    for iat in [i64::MIN, i64::MAX] {
        let proof = device.proof(&payload_with("iat", json!(iat)));
        assert_eq!(check(&proof, None), Err(ProofError::ClockSkew));
    }
}

#[test]
fn binds_the_proof_to_the_access_token() {
    let device = Device::new();
    let bound = device.proof(&payload_with("ath", json!(token_hash("token-a"))));
    let unbound = device.proof(&payload());
    assert!(check(&bound, Some("token-a")).is_ok());
    assert_eq!(check(&bound, Some("token-b")), Err(ProofError::WrongToken));
    assert_eq!(check(&bound, None), Err(ProofError::WrongToken));
    assert_eq!(
        check(&unbound, Some("token-a")),
        Err(ProofError::WrongToken)
    );
}

#[test]
fn rejects_other_types_and_algorithms() {
    let device = Device::new();
    for (field, value) in [
        ("typ", json!("JWT")),
        ("alg", json!("none")),
        ("alg", json!("HS256")),
        ("alg", json!("ES384")),
        ("crit", json!(["x"])),
    ] {
        let mut header = device.header();
        header[field] = value;
        let proof = device.sign(&header, &payload());
        assert_eq!(
            check(&proof, None),
            Err(ProofError::UnsupportedType),
            "{field}"
        );
    }
}

#[test]
fn rejects_unusable_keys() {
    let device = Device::new();
    for (field, value) in [
        ("d", "private"),
        ("kty", "RSA"),
        ("crv", "P-384"),
        ("x", "AA"),
        ("y", "\"},{\""),
    ] {
        let mut header = device.header();
        header["jwk"][field] = json!(value);
        let proof = device.sign(&header, &payload());
        assert_eq!(check(&proof, None), Err(ProofError::InvalidKey), "{field}");
    }
}

#[test]
fn rejects_malformed_proofs() {
    let device = Device::new();
    let mut proofs = vec![
        String::new(),
        "a".into(),
        "a.b".into(),
        "a.b.c".into(),
        "x".repeat(MAX_PROOF_LEN + 1),
    ];
    for bad in [
        payload_with("jti", Value::Null),
        payload_with("jti", json!("x".repeat(21))),
        payload_with("jti", json!("x".repeat(129))),
        payload_with("jti", json!("has a space 0123456789")),
        payload_with("iat", Value::Null),
        payload_with("htu", Value::Null),
    ] {
        proofs.push(device.proof(&bad));
    }
    for proof in proofs {
        assert_eq!(
            check(&proof, None),
            Err(ProofError::Malformed),
            "{proof:.40}"
        );
    }
}

#[test]
fn thumbprint_parse_accepts_only_sha256_values() {
    assert!(KeyThumbprint::parse(&URL_SAFE_NO_PAD.encode([1u8; 32])).is_some());
    for bad in ["", "AA", "not base64!"] {
        assert!(KeyThumbprint::parse(bad).is_none(), "{bad}");
    }
}
