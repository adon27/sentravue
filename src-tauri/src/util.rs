//! Small shared helpers.

use rand::Rng;

/// Fills `buf` with cryptographically secure random bytes.
pub fn fill_random(buf: &mut [u8]) {
    rand::rng().fill_bytes(buf);
}

/// Random lowercase hex string of `bytes` bytes of entropy.
pub fn random_hex(bytes: usize) -> String {
    let mut buf = vec![0u8; bytes];
    fill_random(&mut buf);
    hex::encode(buf)
}

/// Removes any `user:password@` part from a URL for display and logging.
pub fn redact_url(raw: &str) -> String {
    match url::Url::parse(raw) {
        Ok(mut u) => {
            if !u.username().is_empty() || u.password().is_some() {
                let _ = u.set_username("");
                let _ = u.set_password(None);
            }
            u.to_string()
        }
        Err(_) => match raw.rsplit_once('@') {
            Some((_, rest)) => format!("<redacted>@{rest}"),
            None => raw.to_string(),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn random_hex_is_unique_and_sized() {
        let a = random_hex(16);
        assert_eq!(a.len(), 32);
        assert_ne!(a, random_hex(16));
    }

    #[test]
    fn urls_are_redacted() {
        assert_eq!(redact_url("rtsp://admin:pw@192.0.2.1:554/s"), "rtsp://192.0.2.1:554/s");
        assert_eq!(redact_url("rtsp://192.0.2.1/s"), "rtsp://192.0.2.1/s");
        assert!(!redact_url("not a url admin:pw@host").contains("pw"));
    }
}
