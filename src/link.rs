//! WOOPSA link encoding/decoding (`WoopsaLink` value type).
//!
//! A link serializes as `{server-url}#{woopsa-path}`; the server URL part may be
//! omitted for links that reside on the same server, in which case the `#` is
//! omitted as well. Mirrors `DecodeWoopsaLink` / local link handling of the
//! C# reference (`WoopsaExtensions.cs`).

use crate::error::WoopsaError;

/// A decoded Woopsa link: optional server URL plus the element path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WoopsaLink {
    /// Complete URL of the server including route prefix; `None` for local links.
    pub server_url: Option<String>,
    /// Complete path of the referenced Woopsa element.
    pub path: String,
}

/// Separator between server URL and path. Spec: `#`.
pub const LINK_SEPARATOR: char = '#';

impl WoopsaLink {
    /// Create a local link (same server): path only.
    #[must_use]
    pub fn local(path: impl Into<String>) -> Self {
        WoopsaLink {
            server_url: None,
            path: path.into(),
        }
    }

    /// Create a link referencing another server.
    #[must_use]
    pub fn remote(server_url: impl Into<String>, path: impl Into<String>) -> Self {
        WoopsaLink {
            server_url: Some(server_url.into()),
            path: path.into(),
        }
    }

    /// Textual wire form: `{server-url}#{path}` or just `{path}` for local links.
    #[must_use]
    pub fn to_text(&self) -> String {
        match &self.server_url {
            Some(url) => format!("{url}{LINK_SEPARATOR}{}", self.path),
            None => self.path.clone(),
        }
    }

    /// Parse a link from its textual form.
    pub fn parse(text: &str) -> Result<Self, WoopsaError> {
        if let Some((url, path)) = text.split_once(LINK_SEPARATOR) {
            if url.is_empty() {
                return Err(WoopsaError::invalid_operation(format!(
                    "\"{text}\" is not a woopsa link"
                )));
            }
            Ok(WoopsaLink::remote(url, path))
        } else {
            Ok(WoopsaLink::local(text))
        }
    }
}

/// Encode a link from parts into its textual form.
#[must_use]
pub fn encode(server_url: Option<&str>, path: &str) -> String {
    match server_url {
        Some(url) => format!("{url}{LINK_SEPARATOR}{path}"),
        None => path.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips() {
        let l = WoopsaLink::parse("http://woopsa.demo.org#tunnel1/luftung").unwrap();
        assert_eq!(l.server_url.as_deref(), Some("http://woopsa.demo.org"));
        assert_eq!(l.path, "tunnel1/luftung");
        assert_eq!(l.to_text(), "http://woopsa.demo.org#tunnel1/luftung");

        let l = WoopsaLink::parse("tunnel2/luftung").unwrap();
        assert!(l.server_url.is_none());
        assert_eq!(l.path, "tunnel2/luftung");

        assert!(WoopsaLink::parse("#foo").is_err());
    }

    #[test]
    fn encode_helper() {
        assert_eq!(encode(None, "/A/B"), "/A/B");
        assert_eq!(encode(Some("http://x/woopsa"), "/A"), "http://x/woopsa#/A");
    }
}
