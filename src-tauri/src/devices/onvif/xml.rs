//! Minimal namespace-agnostic XML tree for reading SOAP responses.
//!
//! ONVIF devices differ in the namespace prefixes they emit, so elements are
//! matched by local name only. Input size and depth are bounded because the
//! data comes from the network.

use quick_xml::events::Event;
use quick_xml::Reader;

use crate::error::{AppError, AppResult};

pub const MAX_DOCUMENT_BYTES: usize = 4 * 1024 * 1024;
const MAX_DEPTH: usize = 64;
const MAX_ELEMENTS: usize = 200_000;

#[derive(Debug, Default, Clone)]
pub struct Element {
    pub name: String,
    pub attrs: Vec<(String, String)>,
    pub text: String,
    pub children: Vec<Element>,
}

fn local(name: &[u8]) -> String {
    let s = String::from_utf8_lossy(name);
    match s.rsplit_once(':') {
        Some((_, l)) => l.to_string(),
        None => s.into_owned(),
    }
}

fn bad(msg: impl std::fmt::Display) -> AppError {
    AppError::Device(format!("malformed XML from device: {msg}"))
}

fn element_from(start: &quick_xml::events::BytesStart<'_>) -> Element {
    let mut el = Element { name: local(start.name().as_ref()), ..Default::default() };
    for attr in start.attributes().flatten() {
        let key = local(attr.key.as_ref());
        let value =
            attr.normalized_value(quick_xml::XmlVersion::Implicit1_0).map(|v| v.into_owned()).unwrap_or_default();
        el.attrs.push((key, value));
    }
    el
}

pub fn parse(xml: &str) -> AppResult<Element> {
    if xml.len() > MAX_DOCUMENT_BYTES {
        return Err(bad("document too large"));
    }
    let mut reader = Reader::from_str(xml);
    let mut stack: Vec<Element> = vec![Element { name: "#root".into(), ..Default::default() }];
    let mut count = 0usize;
    loop {
        match reader.read_event().map_err(bad)? {
            Event::Start(s) => {
                count += 1;
                if stack.len() > MAX_DEPTH || count > MAX_ELEMENTS {
                    return Err(bad("document too deep or too large"));
                }
                stack.push(element_from(&s));
            }
            Event::Empty(s) => {
                count += 1;
                if count > MAX_ELEMENTS {
                    return Err(bad("document too large"));
                }
                let el = element_from(&s);
                stack.last_mut().expect("root always present").children.push(el);
            }
            Event::End(_) => {
                if stack.len() < 2 {
                    return Err(bad("unbalanced tags"));
                }
                let mut el = stack.pop().expect("checked length");
                el.text = el.text.trim().to_string();
                stack.last_mut().expect("root always present").children.push(el);
            }
            Event::Text(t) => {
                let text = t.decode().map_err(bad)?;
                let text = quick_xml::escape::unescape(&text).map_err(bad)?;
                stack.last_mut().expect("root always present").text.push_str(&text);
            }
            Event::GeneralRef(r) => {
                // Only character references and the five predefined XML
                // entities are resolved. Custom (DTD-defined) entities are
                // rejected, which rules out entity-expansion attacks.
                let top = stack.last_mut().expect("root always present");
                if let Some(ch) = r.resolve_char_ref().map_err(bad)? {
                    top.text.push(ch);
                } else {
                    let name = r.decode().map_err(bad)?;
                    let value = quick_xml::escape::resolve_predefined_entity(&name)
                        .ok_or_else(|| bad("unsupported entity reference"))?;
                    top.text.push_str(value);
                }
            }
            Event::CData(c) => {
                let text = String::from_utf8_lossy(&c.into_inner()).into_owned();
                stack.last_mut().expect("root always present").text.push_str(&text);
            }
            Event::Eof => break,
            // Declarations, comments, processing instructions and DOCTYPE are
            // ignored. quick-xml does not expand external entities.
            _ => {}
        }
    }
    if stack.len() != 1 {
        return Err(bad("unexpected end of document"));
    }
    let mut root = stack.pop().expect("checked length");
    if root.children.len() != 1 {
        return Err(bad("expected a single root element"));
    }
    Ok(root.children.remove(0))
}

impl Element {
    pub fn attr(&self, name: &str) -> Option<&str> {
        self.attrs.iter().find(|(k, _)| k == name).map(|(_, v)| v.as_str())
    }

    /// First direct child with the given local name.
    pub fn child(&self, name: &str) -> Option<&Element> {
        self.children.iter().find(|c| c.name == name)
    }

    pub fn children_named<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a Element> + 'a {
        self.children.iter().filter(move |c| c.name == name)
    }

    /// Follows a path of direct children.
    pub fn path(&self, names: &[&str]) -> Option<&Element> {
        let mut cur = self;
        for n in names {
            cur = cur.child(n)?;
        }
        Some(cur)
    }

    /// First descendant (depth-first) with the given local name.
    pub fn find(&self, name: &str) -> Option<&Element> {
        for c in &self.children {
            if c.name == name {
                return Some(c);
            }
            if let Some(found) = c.find(name) {
                return Some(found);
            }
        }
        None
    }

    /// Every descendant with the given local name.
    pub fn find_all<'a>(&'a self, name: &str, out: &mut Vec<&'a Element>) {
        for c in &self.children {
            if c.name == name {
                out.push(c);
            }
            c.find_all(name, out);
        }
    }

    pub fn text_of(&self, name: &str) -> String {
        self.find(name).map(|e| e.text.clone()).unwrap_or_default()
    }

    pub fn child_text(&self, name: &str) -> String {
        self.child(name).map(|e| e.text.clone()).unwrap_or_default()
    }
}

/// Escapes text for inclusion in an XML element or attribute.
pub fn escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            _ => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_namespaced_document() {
        let xml = r#"<?xml version="1.0"?>
            <s:Envelope xmlns:s="http://www.w3.org/2003/05/soap-envelope">
              <s:Body>
                <tds:GetDeviceInformationResponse xmlns:tds="x">
                  <tds:Manufacturer>ACME &amp; Co</tds:Manufacturer>
                  <tds:Model token="a&quot;b">X1</tds:Model>
                  <tds:Empty/>
                </tds:GetDeviceInformationResponse>
              </s:Body>
            </s:Envelope>"#;
        let root = parse(xml).unwrap();
        assert_eq!(root.name, "Envelope");
        assert_eq!(root.text_of("Manufacturer"), "ACME & Co");
        let model = root.find("Model").unwrap();
        assert_eq!(model.attr("token"), Some("a\"b"));
        assert!(root.find("Empty").is_some());
        assert!(root.path(&["Body", "GetDeviceInformationResponse", "Model"]).is_some());
    }

    #[test]
    fn rejects_malformed_and_oversized_input() {
        assert!(parse("<a><b></a>").is_err());
        assert!(parse("").is_err());
        assert!(parse("<a/><b/>").is_err());
        let deep = "<a>".repeat(200) + &"</a>".repeat(200);
        assert!(parse(&deep).is_err());
    }

    #[test]
    fn entity_expansion_is_not_performed() {
        let xml = r#"<!DOCTYPE x [<!ENTITY e SYSTEM "file:///c:/windows/win.ini">]><x>&e;</x>"#;
        // Unknown entities are an error rather than being resolved.
        assert!(parse(xml).is_err());
    }

    #[test]
    fn escape_covers_markup_characters() {
        assert_eq!(escape(r#"a<b>&"c'"#), "a&lt;b&gt;&amp;&quot;c&apos;");
    }
}
