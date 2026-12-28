//! HTTP Basic authentication for the WOOPSA server (transport layer).
//!
//! Mirrors the C# `BaseAuthenticator`/`WWWAuthenticator` model: requests
//! without or with wrong credentials are rejected with `401 Unauthorized`
//! plus `WWW-Authenticate: Basic realm="…"`. The `SimpleAuthenticator`
//! behaviour of the C# demo server (username check with any password, or a
//! static user/password pair) maps to [`AuthConfig::username_only`] and
//! [`AuthConfig::credentials`].

use axum::body::Body;
use axum::extract::Request;
use axum::http::{StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};

/// Static username/password pairs the server accepts.
#[derive(Debug, Clone)]
pub struct AuthConfig {
    realm: String,
    /// Accepted username/password pairs.
    users: Vec<(String, String)>,
}

impl AuthConfig {
    /// Single username/password pair, like the C# demo's credential check.
    #[must_use]
    pub fn credentials(username: impl Into<String>, password: impl Into<String>) -> Self {
        AuthConfig {
            realm: "WoopsaServer".to_string(),
            users: vec![(username.into(), password.into())],
        }
    }

    /// Username-only check (any password accepted) — the C# demo's
    /// `SimpleAuthenticator` with `e.Username == "woopsa"`.
    #[must_use]
    pub fn username_only(username: impl Into<String>) -> Self {
        AuthConfig {
            realm: "WoopsaServer".to_string(),
            users: vec![(username.into(), String::new())],
        }
    }

    /// Override the realm advertised in the `WWW-Authenticate` challenge.
    #[must_use]
    pub fn with_realm(mut self, realm: impl Into<String>) -> Self {
        self.realm = realm.into();
        self
    }

    fn accepts(&self, username: &str, password: &str) -> bool {
        self.users.iter().any(|(expected_user, expected_pass)| {
            // username-only config: empty stored password matches any
            let user_ok = constant_time_eq(expected_user.as_bytes(), username.as_bytes());
            let pass_ok = expected_pass.is_empty()
                || constant_time_eq(expected_pass.as_bytes(), password.as_bytes());
            user_ok && pass_ok
        })
    }

    fn challenge_header(&self) -> String {
        format!("Basic realm=\"{}\"", self.realm)
    }
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

/// Axum middleware enforcing the configured [`AuthConfig`].
///
/// Rejects with `401 Unauthorized`, a `WWW-Authenticate` header and a JSON
/// body shaped like the standard Woopsa error envelope; browsers show the
/// native credential dialog on account of the challenge header.
pub async fn basic_auth_middleware(
    axum::Extension(auth): axum::Extension<AuthConfig>,
    request: Request<Body>,
    next: Next,
) -> Response {
    let authenticated = request
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(parse_basic_credentials)
        .map(|(user, pass)| auth.accepts(&user, &pass))
        .unwrap_or(false);

    if !authenticated {
        return (
            StatusCode::UNAUTHORIZED,
            [
                (header::WWW_AUTHENTICATE, auth.challenge_header()),
                (header::CACHE_CONTROL, "no-cache, no-store".to_string()),
                (header::CONTENT_TYPE, "application/json".to_string()),
            ],
            "{\"Error\":true,\"Message\":\"Unauthorized\",\"Type\":\"WoopsaException\"}",
        )
            .into_response();
    }

    next.run(request).await
}

/// Parse `Authorization: Basic <base64(user:pass)>`.
fn parse_basic_credentials(header_value: &str) -> Option<(String, String)> {
    let mut parts = header_value.split_whitespace();
    if parts.next()? != "Basic" {
        return None;
    }
    use base64::Engine as _;
    let decoded = base64::engine::general_purpose::STANDARD
        .decode(parts.next()?)
        .ok()?;
    let text = String::from_utf8(decoded).ok()?;
    let (user, pass) = text.split_once(':')?;
    Some((user.to_string(), pass.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn credentials_accept_exact_pair() {
        let auth = AuthConfig::credentials("woopsa", "secret");
        assert!(auth.accepts("woopsa", "secret"));
        assert!(!auth.accepts("woopsa", "wrong"));
        assert!(!auth.accepts("other", "secret"));
    }

    #[test]
    fn username_only_accepts_any_password() {
        let auth = AuthConfig::username_only("woopsa");
        assert!(auth.accepts("woopsa", "anything"));
        assert!(auth.accepts("woopsa", ""));
        assert!(!auth.accepts("someone", ""));
    }

    #[test]
    fn parses_basic_header() {
        use base64::Engine as _;
        let encoded = base64::engine::general_purpose::STANDARD.encode("woopsa:secret");
        let header = format!("Basic {encoded}");
        let (user, pass) = parse_basic_credentials(&header).unwrap();
        assert_eq!(user, "woopsa");
        assert_eq!(pass, "secret");
        assert!(parse_basic_credentials("Bearer abc").is_none());
        assert!(parse_basic_credentials("Basic !!!not-base64!!!").is_none());
    }

    #[test]
    fn challenge_header_format() {
        let auth = AuthConfig::credentials("u", "p").with_realm("WoopsaDemoServer");
        assert_eq!(auth.challenge_header(), "Basic realm=\"WoopsaDemoServer\"");
    }
}
