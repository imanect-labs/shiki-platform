//! Webhook の署名（`Shiki-Signature`）と冪等キー（`Shiki-Idempotency-Key`）の決まり（engine.md §5.7.3）。
//!
//! - ヘッダーは `t=<UNIX 秒>,v1=<HMAC-SHA256 の 16 進>`。`v1` は複数並べてよい（鍵の切り替えの間に新旧で署名する）。
//! - 署名する文字列は `<t>.<冪等キー（無ければ空）>.<本文のバイト列そのまま>`。`t` は数字だけ、キーは `.` を含まない
//!   （英数字・`-`・`_` だけ）ので、先頭から 2 つ目の `.` までが時刻とキーで、その後ろが本文と一意に決まる。
//! - HMAC の鍵は、`whsec_` で始まる鍵の文字列の UTF-8 のバイト列そのもの。
//! - 重複の判定の鍵（[`dedupe_key`]）は署名で守った値だけから作る（`v1` の並べ方や署名の外のヘッダーで変わらない）。

use hmac::{Hmac, Mac};
use sha2::{Digest, Sha256};

/// 署名のヘッダー（小文字）。
pub const SIGNATURE_HEADER: &str = "shiki-signature";
/// 冪等キーのヘッダー（小文字）。
pub const IDEMPOTENCY_HEADER: &str = "shiki-idempotency-key";
/// 受け口の時刻からのずれの許容（秒）。
pub const TIMESTAMP_TOLERANCE_SECS: i64 = 300;
/// 冪等キーの長さの上限。
pub const MAX_IDEMPOTENCY_KEY_LEN: usize = 200;
/// 1 つのヘッダーで確かめる `v1` の数の上限（CPU の消費を抑える。超えた要求は読めない要求として断る）。
const MAX_V1: usize = 8;
/// HMAC-SHA256 の長さ。
const MAC_LEN: usize = 32;

type HmacSha256 = Hmac<Sha256>;

/// 読んだ署名のヘッダー。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedSignature {
    /// 送り手の時刻（UNIX 秒）。
    pub t: i64,
    /// `v1` の値（小文字に揃えた 16 進をバイト列にしたもの）。
    pub v1: Vec<[u8; MAC_LEN]>,
}

/// 署名のヘッダーを読む。形の読めないもの（`t` が無い・2 つある・数字でない、`v1` が無い・多すぎる・16 進 64 字で
/// ない）は `None`。知らない名前（`v0` など）は読み飛ばす。
#[must_use]
pub fn parse_signature(header: &str) -> Option<ParsedSignature> {
    let mut t = None;
    let mut v1 = Vec::new();
    for part in header.split(',') {
        let (name, value) = part.trim().split_once('=')?;
        match name.trim() {
            "t" => {
                let value = value.trim();
                if t.is_some()
                    || value.is_empty()
                    || value.len() > 12
                    || !value.bytes().all(|b| b.is_ascii_digit())
                {
                    return None;
                }
                t = Some(value.parse::<i64>().ok()?);
            }
            "v1" => {
                if v1.len() == MAX_V1 {
                    return None;
                }
                let lower = value.trim().to_ascii_lowercase();
                if lower.len() != MAC_LEN * 2 {
                    return None;
                }
                let mut mac = [0u8; MAC_LEN];
                hex::decode_to_slice(&lower, &mut mac).ok()?;
                v1.push(mac);
            }
            _ => {}
        }
    }
    let t = t?;
    if v1.is_empty() {
        return None;
    }
    Some(ParsedSignature { t, v1 })
}

/// 冪等キーの形（1〜200 字の英数字・`-`・`_` だけ）か。
#[must_use]
pub fn valid_idempotency_key(key: &str) -> bool {
    (1..=MAX_IDEMPOTENCY_KEY_LEN).contains(&key.len())
        && key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// 署名する文字列（`<t>.<冪等キー>.<本文>`）。
fn signed_bytes(t: i64, idempotency_key: Option<&str>, body: &[u8]) -> Vec<u8> {
    let head = format!("{t}.{}.", idempotency_key.unwrap_or(""));
    let mut out = Vec::with_capacity(head.len() + body.len());
    out.extend_from_slice(head.as_bytes());
    out.extend_from_slice(body);
    out
}

fn mac_of(secret: &str, message: &[u8]) -> [u8; MAC_LEN] {
    // HMAC はどの長さの鍵も受け付ける（new_from_slice は失敗しない）。
    let mut mac = <HmacSha256 as Mac>::new_from_slice(secret.as_bytes())
        .unwrap_or_else(|_| unreachable!("HMAC は任意長の鍵を受け付ける"));
    mac.update(message);
    mac.finalize().into_bytes().into()
}

/// 署名の `v1` の値（小文字の 16 進）を作る（送り手の例・テスト用）。
#[must_use]
pub fn sign(secret: &str, t: i64, idempotency_key: Option<&str>, body: &[u8]) -> String {
    hex::encode(mac_of(secret, &signed_bytes(t, idempotency_key, body)))
}

/// 定数時間の比較（長さは固定）。
fn ct_eq(a: &[u8; MAC_LEN], b: &[u8; MAC_LEN]) -> bool {
    let diff = a
        .iter()
        .zip(b.iter())
        .fold(0u8, |acc, (x, y)| acc | (x ^ y));
    std::hint::black_box(diff) == 0
}

/// 署名を確かめる: 時刻が `now` から ±[`TIMESTAMP_TOLERANCE_SECS`] の内で、`secrets`（今の鍵と猶予中の前の鍵）の
/// どれかで、`v1` のどれかが合えば true。冪等キーの形は呼び出し側が先に確かめる。
#[must_use]
pub fn verify(
    sig: &ParsedSignature,
    secrets: &[&str],
    idempotency_key: Option<&str>,
    body: &[u8],
    now_unix: i64,
) -> bool {
    if (now_unix - sig.t).abs() > TIMESTAMP_TOLERANCE_SECS {
        return false;
    }
    let message = signed_bytes(sig.t, idempotency_key, body);
    let mut ok = false;
    for secret in secrets {
        let expected = mac_of(secret, &message);
        for v in &sig.v1 {
            // 早く抜けない（どの鍵・どの v1 が合ったかを時間で明かさない）。
            ok |= ct_eq(&expected, v);
        }
    }
    ok
}

/// 重複の判定の鍵: 冪等キーがあれば `idem:<キー>`、無ければ `body:<sha256(<t>.<本文>) の 16 進>`。
#[must_use]
pub fn dedupe_key(t: i64, idempotency_key: Option<&str>, body: &[u8]) -> String {
    if let Some(k) = idempotency_key {
        return format!("idem:{k}");
    }
    let mut h = Sha256::new();
    h.update(format!("{t}.").as_bytes());
    h.update(body);
    format!("body:{}", hex::encode(h.finalize()))
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY: &str = "whsec_test-key";
    const NOW: i64 = 1_764_000_000;

    fn header(t: i64, macs: &[String]) -> String {
        let mut h = format!("t={t}");
        for m in macs {
            h.push_str(",v1=");
            h.push_str(m);
        }
        h
    }

    #[test]
    fn a_correct_signature_passes() {
        let body = br#"{"a":1}"#;
        let mac = sign(KEY, NOW, Some("k-1"), body);
        let sig = parse_signature(&header(NOW, std::slice::from_ref(&mac))).unwrap();
        assert!(verify(&sig, &[KEY], Some("k-1"), body, NOW));
        // 16 進の大文字・空白・知らない名前は読める。
        let loose = format!(" t={NOW} , v0=abc, v1={} ", mac.to_uppercase());
        let sig = parse_signature(&loose).unwrap();
        assert!(verify(&sig, &[KEY], Some("k-1"), body, NOW));
    }

    #[test]
    fn any_listed_v1_with_any_live_key_passes() {
        let body = b"{}";
        let old = "whsec_old";
        let other = sign("whsec_other", NOW, None, body);
        let good = sign(old, NOW, None, body);
        let sig = parse_signature(&header(NOW, &[other, good])).unwrap();
        assert!(verify(&sig, &[KEY, old], None, body, NOW));
        assert!(
            !verify(&sig, &[KEY], None, body, NOW),
            "前の鍵が無ければ通らない"
        );
    }

    #[test]
    fn tampering_is_refused() {
        let body = br#"{"a":1}"#;
        let mac = sign(KEY, NOW, Some("k"), body);
        let sig = parse_signature(&header(NOW, &[mac])).unwrap();
        assert!(!verify(&sig, &[KEY], Some("k"), br#"{"a":2}"#, NOW), "本文");
        assert!(!verify(&sig, &[KEY], Some("j"), body, NOW), "冪等キー");
        assert!(!verify(&sig, &[KEY], None, body, NOW), "冪等キーを外す");
        assert!(
            !verify(&sig, &["whsec_other"], Some("k"), body, NOW),
            "別の鍵"
        );
        // 時刻を書き換えると合わない。
        let shifted =
            parse_signature(&header(NOW + 1, &[sign(KEY, NOW, Some("k"), body)])).unwrap();
        assert!(!verify(&shifted, &[KEY], Some("k"), body, NOW));
    }

    /// キーと本文の境目をずらした要求は、同じ署名では通らない（キーに `.` を許さないので一意に決まる）。
    #[test]
    fn moving_the_key_body_boundary_is_refused() {
        let mac = sign(KEY, NOW, Some("k"), b"1.2");
        let sig = parse_signature(&header(NOW, &[mac])).unwrap();
        assert!(verify(&sig, &[KEY], Some("k"), b"1.2", NOW));
        assert!(!valid_idempotency_key("k.1"));
        // 仮にキーの形を確かめなくても、ずらした組は別の文字列にならない限り通らない: `k.1` は形で断る。
        assert!(!verify(&sig, &[KEY], Some("k-1"), b"2", NOW));
    }

    #[test]
    fn timestamps_outside_the_window_are_refused() {
        let body = b"{}";
        for t in [
            NOW - TIMESTAMP_TOLERANCE_SECS - 1,
            NOW + TIMESTAMP_TOLERANCE_SECS + 1,
        ] {
            let sig = parse_signature(&header(t, &[sign(KEY, t, None, body)])).unwrap();
            assert!(!verify(&sig, &[KEY], None, body, NOW), "{t}");
        }
        for t in [
            NOW - TIMESTAMP_TOLERANCE_SECS,
            NOW + TIMESTAMP_TOLERANCE_SECS,
        ] {
            let sig = parse_signature(&header(t, &[sign(KEY, t, None, body)])).unwrap();
            assert!(verify(&sig, &[KEY], None, body, NOW), "{t}");
        }
    }

    #[test]
    fn unreadable_headers_are_none() {
        let mac = sign(KEY, NOW, None, b"{}");
        for h in [
            String::new(),
            format!("v1={mac}"),
            format!("t={NOW}"),
            format!("t={NOW},t={NOW},v1={mac}"),
            format!("t=-1,v1={mac}"),
            format!("t=1e9,v1={mac}"),
            format!("t=1234567890123,v1={mac}"),
            format!("t={NOW},v1={}", &mac[..62]),
            format!("t={NOW},v1={}zz", &mac[..62]),
            format!("t={NOW},v1"),
            format!("t={NOW};v1={mac}"),
            header(NOW, &vec![mac.clone(); MAX_V1 + 1]),
        ] {
            assert_eq!(parse_signature(&h), None, "{h}");
        }
        assert!(parse_signature(&header(NOW, &vec![mac; MAX_V1])).is_some());
    }

    #[test]
    fn idempotency_key_shape() {
        assert!(valid_idempotency_key("a"));
        assert!(valid_idempotency_key("evt_01H-xyz"));
        assert!(valid_idempotency_key(&"a".repeat(MAX_IDEMPOTENCY_KEY_LEN)));
        for bad in ["", "a.b", "a b", "あ", "a/b", "a:b"] {
            assert!(!valid_idempotency_key(bad), "{bad}");
        }
        assert!(!valid_idempotency_key(
            &"a".repeat(MAX_IDEMPOTENCY_KEY_LEN + 1)
        ));
    }

    #[test]
    fn dedupe_keys_use_only_signed_values() {
        assert_eq!(dedupe_key(NOW, Some("k"), b"x"), "idem:k");
        assert_eq!(dedupe_key(NOW + 5, Some("k"), b"y"), "idem:k");
        let a = dedupe_key(NOW, None, b"x");
        assert!(a.starts_with("body:") && a.len() == 5 + 64);
        assert_eq!(a, dedupe_key(NOW, None, b"x"));
        assert_ne!(
            a,
            dedupe_key(NOW + 1, None, b"x"),
            "時刻を変えた送り直しは別の受信"
        );
        assert_ne!(a, dedupe_key(NOW, None, b"y"));
    }
}
