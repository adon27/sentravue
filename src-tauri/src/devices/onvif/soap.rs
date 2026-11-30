//! SOAP transport for ONVIF: envelope construction, WS-Security
//! UsernameToken digest, HTTP Digest fallback and fault mapping.

use std::time::Duration;

use base64::Engine;
use sha1::{Digest as _, Sha1};

use super::xml::{self, Element};
use crate::error::{AppError, AppResult};

const NS: &str = concat!(
    r#"xmlns:s="http://www.w3.org/2003/05/soap-envelope" "#,
    r#"xmlns:tds="http://www.onvif.org/ver10/device/wsdl" "#,
    r#"xmlns:trt="http://www.onvif.org/ver10/media/wsdl" "#,
    r#"xmlns:tptz="http://www.onvif.org/ver20/ptz/wsdl" "#,
    r#"xmlns:tev="http://www.onvif.org/ver10/events/wsdl" "#,
    r#"xmlns:tse="http://www.onvif.org/ver10/search/wsdl" "#,
    r#"xmlns:trp="http://www.onvif.org/ver10/replay/wsdl" "#,
    r#"xmlns:wsnt="http://docs.oasis-open.org/wsn/b-2" "#,
    r#"xmlns:wsa="http://www.w3.org/2005/08/addressing" "#,
    r#"xmlns:tt="http://www.onvif.org/ver10/schema""#
);

const WSSE: &str = "http://docs.oasis-open.org/wss/2004/01/oasis-200401-wss-wssecurity-secext-1.0.xsd";
const WSU: &str = "http://docs.oasis-open.org/wss/2004/01/oasis-200401-wss-wssecurity-utility-1.0.xsd";
const PW_DIGEST: &str =
    "http://docs.oasis-open.org/wss/2004/01/oasis-200401-wss-username-token-profile-1.0#PasswordDigest";
const NONCE_B64: &str =
    "http://docs.oasis-open.org/wss/2004/01/oasis-200401-wss-soap-message-security-1.0#Base64Binary";

/// `Base64(SHA-1(nonce + created + password))` as defined by the WS-Security
/// UsernameToken profile.
pub fn password_digest(nonce: &[u8], created: &str, password: &str) -> String {
    let mut h = Sha1::new();
    h.update(nonce);
    h.update(created.as_bytes());
    h.update(password.as_bytes());
    base64::engine::general_purpose::STANDARD.encode(h.finalize())
}

fn security_header(username: &str, password: &str, clock_offset_secs: i64) -> String {
    let mut nonce = [0u8; 20];
    crate::util::fill_random(&mut nonce);
    let created = (chrono::Utc::now() + chrono::Duration::seconds(clock_offset_secs))
        .to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    let digest = password_digest(&nonce, &created, password);
    format!(
        r#"<wsse:Security s:mustUnderstand="1" xmlns:wsse="{WSSE}" xmlns:wsu="{WSU}"><wsse:UsernameToken><wsse:Username>{user}</wsse:Username><wsse:Password Type="{PW_DIGEST}">{digest}</wsse:Password><wsse:Nonce EncodingType="{NONCE_B64}">{nonce}</wsse:Nonce><wsu:Created>{created}</wsu:Created></wsse:UsernameToken></wsse:Security>"#,
        user = xml::escape(username),
        nonce = base64::engine::general_purpose::STANDARD.encode(nonce),
    )
}

pub fn envelope(body: &str, auth: Option<(&str, &str, i64)>, extra_headers: &str) -> String {
    let security = match auth {
        Some((user, pw, offset)) if !user.is_empty() => security_header(user, pw, offset),
        _ => String::new(),
    };
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?><s:Envelope {NS}><s:Header>{security}{extra_headers}</s:Header><s:Body>{body}</s:Body></s:Envelope>"#
    )
}

pub fn http_client(accept_invalid_certs: bool, timeout: Duration) -> AppResult<reqwest::Client> {
    reqwest::Client::builder()
        .timeout(timeout)
        .connect_timeout(Duration::from_secs(5).min(timeout))
        // Cameras and recorders almost always present self-signed
        // certificates (see "Secure deployment" in docs/ADMIN-GUIDE.md).
        .danger_accept_invalid_certs(accept_invalid_certs)
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .build()
        .map_err(|e| AppError::internal(format!("HTTP client: {e}")))
}

pub(crate) fn map_reqwest(e: reqwest::Error) -> AppError {
    // reqwest errors can include the URL; ONVIF URLs never carry credentials.
    if e.is_timeout() {
        AppError::Timeout("device did not respond in time".into())
    } else if e.is_connect() {
        AppError::Device("could not connect to the device".into())
    } else {
        AppError::Device(format!("HTTP error: {}", e.without_url()))
    }
}

pub(crate) async fn read_limited(resp: reqwest::Response) -> AppResult<String> {
    let mut resp = resp;
    let mut buf: Vec<u8> = Vec::new();
    while let Some(chunk) = resp.chunk().await.map_err(map_reqwest)? {
        if buf.len() + chunk.len() > xml::MAX_DOCUMENT_BYTES {
            return Err(AppError::Device("response from device is too large".into()));
        }
        buf.extend_from_slice(&chunk);
    }
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

/// Interprets a SOAP fault. Returns `DeviceAuth` for authorisation faults.
fn fault_error(fault: &Element) -> AppError {
    let mut texts = Vec::new();
    let mut values = Vec::new();
    fault.find_all("Value", &mut values);
    fault.find_all("Text", &mut texts);
    let codes: Vec<&str> = values.iter().map(|v| v.text.as_str()).collect();
    let reason = texts.first().map(|t| t.text.clone()).unwrap_or_default();
    let all = format!("{} {}", codes.join(" "), reason).to_ascii_lowercase();
    if all.contains("notauthorized")
        || all.contains("failedauthentication")
        || all.contains("not authorized")
        || all.contains("unauthorized")
        || all.contains("authority failure")
    {
        return AppError::DeviceAuth;
    }
    if all.contains("actionnotsupported") || all.contains("not supported") || all.contains("unknownaction") {
        return AppError::Unsupported(if reason.is_empty() {
            "operation not supported by device".into()
        } else {
            reason
        });
    }
    AppError::Device(if reason.is_empty() { format!("SOAP fault: {}", codes.join(", ")) } else { reason })
}

pub struct SoapAuth<'a> {
    pub username: &'a str,
    pub password: &'a str,
    pub clock_offset_secs: i64,
}

/// Sends one SOAP request and returns the response `Body` element.
pub async fn call(
    http: &reqwest::Client,
    url: &str,
    action: &str,
    body: &str,
    auth: Option<&SoapAuth<'_>>,
    extra_headers: &str,
) -> AppResult<Element> {
    let ws_auth = auth.map(|a| (a.username, a.password, a.clock_offset_secs));
    let payload = envelope(body, ws_auth, extra_headers);
    let content_type = format!(r#"application/soap+xml; charset=utf-8; action="{action}""#);

    let send = |authorization: Option<String>| {
        let mut req = http.post(url).header("Content-Type", &content_type).body(payload.clone());
        if let Some(a) = authorization {
            req = req.header("Authorization", a);
        }
        req.send()
    };

    let mut resp = send(None).await.map_err(map_reqwest)?;
    if resp.status() == reqwest::StatusCode::UNAUTHORIZED {
        // Some devices require HTTP Digest in addition to (or instead of)
        // WS-Security.
        let challenge = resp
            .headers()
            .get_all("www-authenticate")
            .iter()
            .filter_map(|v| v.to_str().ok())
            .find_map(super::digest::Challenge::parse);
        let (Some(challenge), Some(a)) = (challenge, auth) else {
            return Err(AppError::DeviceAuth);
        };
        let path = url::Url::parse(url)
            .map(|u| match u.query() {
                Some(q) => format!("{}?{q}", u.path()),
                None => u.path().to_string(),
            })
            .unwrap_or_else(|_| "/".into());
        let header = challenge.authorization(a.username, a.password, "POST", &path);
        resp = send(Some(header)).await.map_err(map_reqwest)?;
        if resp.status() == reqwest::StatusCode::UNAUTHORIZED {
            return Err(AppError::DeviceAuth);
        }
    }

    let status = resp.status();
    let text = read_limited(resp).await?;
    if text.trim().is_empty() {
        return Err(AppError::Device(format!("device returned HTTP {status} with an empty body")));
    }
    let root = xml::parse(&text).map_err(|_| {
        AppError::Device(format!("device returned HTTP {status} with a non-SOAP response; is this an ONVIF port?"))
    })?;
    let body = root.child("Body").ok_or_else(|| AppError::Device("SOAP response has no Body".into()))?;
    if let Some(fault) = body.child("Fault") {
        return Err(fault_error(fault));
    }
    if !status.is_success() {
        return Err(AppError::Device(format!("device returned HTTP {status}")));
    }
    Ok(body.clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn password_digest_matches_reference_vector() {
        // Reference values from the ONVIF Application Programmer's Guide.
        let nonce = base64::engine::general_purpose::STANDARD.decode("LKqI6G/AikKCQrN0zqZFlg==").unwrap();
        let digest = password_digest(&nonce, "2010-09-16T07:50:45Z", "userpassword");
        assert_eq!(digest, "tuOSpGlFlIXsozq4HFNeeGeFLEI=");
    }

    #[test]
    fn envelope_escapes_username_and_omits_password() {
        let env = envelope("<tds:X/>", Some(("ad<min>", "secret-pw", 0)), "");
        assert!(env.contains("ad&lt;min&gt;"));
        assert!(!env.contains("secret-pw"));
        let parsed = xml::parse(&env).unwrap();
        assert!(parsed.find("UsernameToken").is_some());
    }

    #[test]
    fn anonymous_envelope_has_no_security_header() {
        let env = envelope("<tds:X/>", None, "");
        assert!(!env.contains("UsernameToken"));
    }

    #[test]
    fn auth_faults_are_recognised() {
        let xml = r#"<s:Fault xmlns:s="x"><s:Code><s:Value>s:Sender</s:Value><s:Subcode><s:Value>ter:NotAuthorized</s:Value></s:Subcode></s:Code><s:Reason><s:Text>Sender not Authorized</s:Text></s:Reason></s:Fault>"#;
        assert!(matches!(fault_error(&xml::parse(xml).unwrap()), AppError::DeviceAuth));
        let xml = r#"<Fault><Code><Value>Receiver</Value><Subcode><Value>ter:ActionNotSupported</Value></Subcode></Code><Reason><Text>nope</Text></Reason></Fault>"#;
        assert!(matches!(fault_error(&xml::parse(xml).unwrap()), AppError::Unsupported(_)));
        let xml = r#"<Fault><Code><Value>Receiver</Value></Code><Reason><Text>boom</Text></Reason></Fault>"#;
        assert!(matches!(fault_error(&xml::parse(xml).unwrap()), AppError::Device(m) if m == "boom"));
    }
}
