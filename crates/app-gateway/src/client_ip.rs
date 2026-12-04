//! クライアントの IP の信頼境界（engine.md §5.7.5・roadmap Task 13.6）。
//!
//! 匿名の面（hooks リスナ・後の sites リスナ）は ingress の背後に置かれる。ソケットの相手の番地だけを見ると全員が
//! ingress の 1 つの番地に潰れ、`X-Forwarded-For` を無条件に信じると送り手が好きな番地を名乗れる。そこで次の契約に
//! する:
//!
//! - ingress は `X-Forwarded-For` を**上書き**するか、自分が見た相手の番地を**右端に足す**（どちらでもよい）。
//! - 設定した proxy の段（[`TrustedProxies`]）から来た要求だけ、`X-Forwarded-For` を右から読む。信頼する段の番地を
//!   読み飛ばし、最初に出会った信頼しない番地をクライアントとする。
//! - 信頼する段から来ていない要求は、ヘッダーを読まずにソケットの相手の番地を使う（偽装を採らない）。
//! - 読めない値に出会ったら、そこで読むのをやめ、直前に読んだ番地（信頼する段）を使う（偽装の余地を作らない側に
//!   倒す。全員が proxy の番地に潰れるのは構成の誤りとして運用で直す）。

use std::net::IpAddr;

use axum::http::HeaderMap;
use ipnet::IpNet;

/// `X-Forwarded-For` の値を読む段数の上限（長い値で CPU を使わせない）。
const MAX_HOPS: usize = 32;

/// 設定の読めない値（起動を止める）。
#[derive(Debug, thiserror::Error)]
#[error("信頼する proxy の段が読めません: {0}")]
pub struct TrustedProxiesError(String);

/// 信頼する proxy の段（CIDR の並び）。空なら `X-Forwarded-For` を一切読まない。
#[derive(Debug, Clone, Default)]
pub struct TrustedProxies {
    nets: Vec<IpNet>,
}

impl TrustedProxies {
    /// `10.0.0.0/8`・`192.0.2.1`・`fd00::/8` のような値の並びから作る（IP だけなら 1 番地）。
    ///
    /// # Errors
    /// 読めない値があるとき。
    pub fn parse<S: AsRef<str>>(items: &[S]) -> Result<Self, TrustedProxiesError> {
        let mut nets = Vec::with_capacity(items.len());
        for item in items {
            let s = item.as_ref().trim();
            let net = match s.parse::<IpNet>() {
                Ok(n) => n,
                Err(_) => s
                    .parse::<IpAddr>()
                    .map(IpNet::from)
                    .map_err(|_| TrustedProxiesError(s.to_string()))?,
            };
            nets.push(net.trunc());
        }
        Ok(TrustedProxies { nets })
    }

    fn trusts(&self, ip: IpAddr) -> bool {
        let ip = ip.to_canonical();
        self.nets.iter().any(|n| n.contains(&ip))
    }

    /// 要求のクライアントの IP（ソケットの相手の番地 `peer` と要求のヘッダーから・契約はモジュールの説明）。
    #[must_use]
    pub fn client_ip(&self, peer: IpAddr, headers: &HeaderMap) -> IpAddr {
        let mut current = peer.to_canonical();
        if !self.trusts(current) {
            return current;
        }
        // 同じ名前のヘッダーが並べば、つないだ 1 つの並びとして読む（後ろが ingress に近い）。
        let hops: Vec<&str> = headers
            .get_all("x-forwarded-for")
            .iter()
            .filter_map(|v| v.to_str().ok())
            .flat_map(|v| v.split(','))
            .collect();
        for hop in hops.iter().rev().take(MAX_HOPS) {
            let Ok(ip) = hop.trim().parse::<IpAddr>() else {
                return current;
            };
            current = ip.to_canonical();
            if !self.trusts(current) {
                return current;
            }
        }
        current
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    fn ip(s: &str) -> IpAddr {
        s.parse().unwrap()
    }

    fn xff(values: &[&str]) -> HeaderMap {
        let mut h = HeaderMap::new();
        for v in values {
            h.append("x-forwarded-for", HeaderValue::from_str(v).unwrap());
        }
        h
    }

    #[test]
    fn untrusted_peers_cannot_name_another_address() {
        let t = TrustedProxies::parse(&["10.0.0.0/8"]).unwrap();
        // 信頼しない相手の X-Forwarded-For は読まない（偽装の負のテスト・13.6）。
        assert_eq!(
            t.client_ip(ip("203.0.113.5"), &xff(&["198.51.100.7"])),
            ip("203.0.113.5")
        );
        // 段の設定が無ければ誰のヘッダーも読まない。
        let none = TrustedProxies::default();
        assert_eq!(
            none.client_ip(ip("10.0.0.2"), &xff(&["198.51.100.7"])),
            ip("10.0.0.2")
        );
    }

    #[test]
    fn trusted_hops_are_skipped_from_the_right() {
        let t = TrustedProxies::parse(&["10.0.0.0/8", "192.0.2.1"]).unwrap();
        // 送り手が左に偽の番地を足しても、右から読んで最初の信頼しない番地を採る。
        let h = xff(&["1.1.1.1, 198.51.100.7, 192.0.2.1"]);
        assert_eq!(t.client_ip(ip("10.1.2.3"), &h), ip("198.51.100.7"));
        // ヘッダーが 2 つに分かれていても同じ。
        let h = xff(&["1.1.1.1", "198.51.100.7, 10.9.9.9"]);
        assert_eq!(t.client_ip(ip("10.1.2.3"), &h), ip("198.51.100.7"));
        // ヘッダーが無ければ相手の番地。
        assert_eq!(
            t.client_ip(ip("10.1.2.3"), &HeaderMap::new()),
            ip("10.1.2.3")
        );
        // 全部が信頼する段なら最も左の段。
        assert_eq!(
            t.client_ip(ip("10.1.2.3"), &xff(&["10.0.0.9"])),
            ip("10.0.0.9")
        );
    }

    #[test]
    fn unreadable_values_stop_at_the_last_trusted_hop() {
        let t = TrustedProxies::parse(&["10.0.0.0/8"]).unwrap();
        let h = xff(&["198.51.100.7, unknown, 10.0.0.5"]);
        assert_eq!(t.client_ip(ip("10.1.2.3"), &h), ip("10.0.0.5"));
        let h = xff(&["198.51.100.7, "]);
        assert_eq!(t.client_ip(ip("10.1.2.3"), &h), ip("10.1.2.3"));
    }

    #[test]
    fn mapped_addresses_and_parse_errors() {
        let t = TrustedProxies::parse(&[" 10.0.0.0/8 ", "fd00::/8"]).unwrap();
        // IPv4 を写した IPv6 の相手も IPv4 の段として扱う。
        assert_eq!(
            t.client_ip(ip("::ffff:10.0.0.1"), &xff(&["2001:db8::1"])),
            ip("2001:db8::1")
        );
        assert_eq!(
            t.client_ip(ip("fd00::1"), &xff(&["::ffff:198.51.100.7"])),
            ip("198.51.100.7")
        );
        assert!(TrustedProxies::parse(&["10.0.0.0/33"]).is_err());
        assert!(TrustedProxies::parse(&["example.com"]).is_err());
    }

    #[test]
    fn long_headers_are_bounded() {
        let t = TrustedProxies::parse(&["10.0.0.0/8"]).unwrap();
        let many = vec!["10.0.0.1"; MAX_HOPS + 10].join(",");
        let h = xff(&[&format!("198.51.100.7,{many}")]);
        // 上限の段数で読むのをやめ、最後に読んだ信頼する段を使う。
        assert_eq!(t.client_ip(ip("10.1.2.3"), &h), ip("10.0.0.1"));
    }
}
