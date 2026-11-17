//! HTTP Digest access authentication (RFC 7616 / RFC 2617) for devices
//! that require it on their ONVIF or HTTP API endpoints.

use md5::{Digest as _, Md5};
use sha2::Sha256;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Challenge {
    pub realm: String,
    pub nonce: String,
    pub opaque: Option<String>,
    pub qop_auth: bool,
    pub sha256: bool,
}

/// Splits `k1=v1, k2="v, 2"` respecting quotes.
fn params(s: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut key = String::new();
    let mut val = String::new();
    let mut in_val = false;
    let mut quoted = false;
    let mut escape = false;
    let push = |key: &mut String, val: &mut String, out: &mut Vec<(String, String)>| {
        let k = key.trim().to_ascii_lowercase();
        if !k.is_empty() {
            out.push((k, val.trim().to_string()));
        }
        key.clear();
        val.clear();
    };
    for c in s.chars() {
        if escape {
            val.push(c);
            escape = false;
            continue;
        }
        match c {
            '\\' if quoted => escape = true,
            '"' if in_val => quoted = !quoted,
            '=' if !in_val => in_val = true,
            ',' if !quoted => {
                push(&mut key, &mut val, &mut out);
                in_val = false;
            }
            _ if in_val => val.push(c),
            _ => key.push(c),
        }
    }
    push(&mut key, &mut val, &mut out);
    out
}

fn hex_md5(s: &str) -> String {
    hex::encode(Md5::digest(s.as_bytes()))
}

fn hex_sha256(s: &str) -> String {
    hex::encode(Sha256::digest(s.as_bytes()))
}

impl Challenge {
    /// Parses a `WWW-Authenticate` header value. Returns `None` unless it is
    /// a Digest challenge with a supported algorithm.
    pub fn parse(header: &str) -> Option<Challenge> {
        let header = header.trim();
        let rest = header.get(..6).filter(|p| p.eq_ignore_ascii_case("digest")).map(|_| &header[6..])?;
        let mut c =
            Challenge { realm: String::new(), nonce: String::new(), opaque: None, qop_auth: false, sha256: false };
        for (k, v) in params(rest) {
            match k.as_str() {
                "realm" => c.realm = v,
                "nonce" => c.nonce = v,
                "opaque" => c.opaque = Some(v),
                "qop" => c.qop_auth = v.split(',').any(|q| q.trim().eq_ignore_ascii_case("auth")),
                "algorithm" => match v.to_ascii_uppercase().as_str() {
                    "MD5" => {}
                    "SHA-256" => c.sha256 = true,
                    _ => return None,
                },
                _ => {}
            }
        }
        if c.nonce.is_empty() {
            return None;
        }
        Some(c)
    }

    pub fn authorization(&self, username: &str, password: &str, method: &str, uri: &str) -> String {
        let mut cnonce = [0u8; 8];
        crate::util::fill_random(&mut cnonce);
        self.authorization_with(username, password, method, uri, &hex::encode(cnonce))
    }

    fn authorization_with(&self, username: &str, password: &str, method: &str, uri: &str, cnonce: &str) -> String {
        let h: fn(&str) -> String = if self.sha256 { hex_sha256 } else { hex_md5 };
        let ha1 = h(&format!("{username}:{}:{password}", self.realm));
        let ha2 = h(&format!("{method}:{uri}"));
        let nc = "00000001";
        let response = if self.qop_auth {
            h(&format!("{ha1}:{}:{nc}:{cnonce}:auth:{ha2}", self.nonce))
        } else {
            h(&format!("{ha1}:{}:{ha2}", self.nonce))
        };
        let q = |s: &str| s.replace('\\', "\\\\").replace('"', "\\\"");
        let mut out = format!(
            r#"Digest username="{}", realm="{}", nonce="{}", uri="{}", response="{}""#,
            q(username),
            q(&self.realm),
            q(&self.nonce),
            q(uri),
            response
        );
        if self.sha256 {
            out.push_str(", algorithm=SHA-256");
        }
        if self.qop_auth {
            out.push_str(&format!(r#", qop=auth, nc={nc}, cnonce="{cnonce}""#));
        }
        if let Some(o) = &self.opaque {
            out.push_str(&format!(r#", opaque="{}""#, q(o)));
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rfc2617_example() {
        let c = Challenge::parse(
            r#"Digest realm="testrealm@host.com", qop="auth,auth-int", nonce="dcd98b7102dd2f0e8b11d0f600bfb0c093", opaque="5ccc069c403ebaf9f0171e9517f40e41""#,
        )
        .unwrap();
        assert!(c.qop_auth && !c.sha256);
        let header = c.authorization_with("Mufasa", "Circle Of Life", "GET", "/dir/index.html", "0a4f113b");
        assert!(header.contains(r#"response="6629fae49393a05397450978507c4ef1""#), "{header}");
        assert!(header.contains(r#"opaque="5ccc069c403ebaf9f0171e9517f40e41""#));
        assert!(!header.contains("Circle Of Life"));
    }

    #[test]
    fn rfc7616_sha256_example() {
        let c = Challenge::parse(
            r#"Digest realm="http-auth@example.org", qop="auth, auth-int", algorithm=SHA-256, nonce="7ypf/xlj9XXwfDPEoM4URrv/xwf94BcCAzFZH4GiTo0v", opaque="FQhe/qaU925kfnzjCev0ciny7QMkPqMAFRtzCUYo5tdS""#,
        )
        .unwrap();
        let header = c.authorization_with(
            "Mufasa",
            "Circle of Life",
            "GET",
            "/dir/index.html",
            "f2/wE4q74E6zIJEtWaHKaf5wv/H5QzzpXusqGemxURZJ",
        );
        assert!(
            header.contains(r#"response="753927fa0e85d155564e2e272a28d1802ca10daf4496794697cf8db5856cb6c1""#),
            "{header}"
        );
    }

    #[test]
    fn non_digest_and_unsupported_challenges_are_ignored() {
        assert!(Challenge::parse(r#"Basic realm="x""#).is_none());
        assert!(Challenge::parse(r#"Digest realm="x", nonce="n", algorithm=MD5-sess"#).is_none());
        assert!(Challenge::parse(r#"Digest realm="x""#).is_none());
        assert!(Challenge::parse("").is_none());
    }

    #[test]
    fn quoted_commas_are_preserved() {
        let c = Challenge::parse(r#"digest realm="a, b", nonce="n""#).unwrap();
        assert_eq!(c.realm, "a, b");
        assert!(!c.qop_auth);
    }
}
