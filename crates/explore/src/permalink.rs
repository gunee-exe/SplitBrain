//! Scenarios as links: base64url (RFC 4648 §5, unpadded) of the scenario's JSON.
//!
//! `web/src/model/permalink.ts` is the other implementation; `tests/golden/permalink.json`
//! holds both to the same bytes.
use sb_sim::{InvalidScenario, Scenario};
use std::fmt;

const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BadLink {
    /// Not base64url of UTF-8 text.
    Damaged,
    Invalid(InvalidScenario),
}

impl fmt::Display for BadLink {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            BadLink::Damaged => write!(f, "the link is damaged: it does not decode to text"),
            BadLink::Invalid(reason) => write!(f, "the link holds an {reason}"),
        }
    }
}

impl std::error::Error for BadLink {}

/// What goes after `#s=`.
pub fn encode(scenario: &Scenario) -> String {
    let json = scenario.to_json();
    let mut text = String::with_capacity(json.len().div_ceil(3) * 4);
    for chunk in json.as_bytes().chunks(3) {
        let mut group = [0; 4];
        group[1..=chunk.len()].copy_from_slice(chunk);
        let bits = u32::from_be_bytes(group);
        for i in 0..=chunk.len() {
            text.push(ALPHABET[(bits >> (18 - 6 * i)) as usize & 63].into());
        }
    }
    text
}

/// The page at `web` showing `scenario`.
pub fn permalink(web: &str, scenario: &Scenario) -> String {
    format!("{web}#s={}", encode(scenario))
}

/// Accepts a whole link or only what [`encode`] returned. Other parameters, such as the web
/// page's playhead, are ignored.
pub fn decode(link: &str) -> Result<Scenario, BadLink> {
    let fragment = link.trim().rsplit('#').next().unwrap_or_default();
    let payload = fragment
        .split('&')
        .find_map(|p| p.strip_prefix("s="))
        .unwrap_or(fragment);
    let bytes = decode_base64url(payload.trim_end_matches('=')).ok_or(BadLink::Damaged)?;
    let json = String::from_utf8(bytes).map_err(|_| BadLink::Damaged)?;
    Scenario::from_json(&json).map_err(BadLink::Invalid)
}

fn decode_base64url(text: &str) -> Option<Vec<u8>> {
    let mut bytes = Vec::with_capacity(text.len() * 3 / 4);
    for chunk in text.as_bytes().chunks(4) {
        // One leftover character holds six bits, which is not a byte.
        if chunk.len() == 1 {
            return None;
        }
        let mut bits = 0;
        for (i, c) in chunk.iter().enumerate() {
            let value = ALPHABET.iter().position(|a| a == c)? as u32;
            bits |= value << (18 - 6 * i);
        }
        bytes.extend(&bits.to_be_bytes()[1..chunk.len()]);
    }
    Some(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_every_tail_length() {
        let text = |t| decode_base64url(t).map(|b| String::from_utf8(b).unwrap());
        assert_eq!(text(""), Some(String::new()));
        assert_eq!(text("Zg").as_deref(), Some("f"));
        assert_eq!(text("Zm8").as_deref(), Some("fo"));
        assert_eq!(text("Zm9vYmFy").as_deref(), Some("foobar"));
        assert_eq!(decode_base64url("-_8"), Some(vec![0xfb, 0xff]));
        assert_eq!(text("Z"), None);
        assert_eq!(text("Zm+v"), None, "not the URL-safe alphabet");
    }
}
