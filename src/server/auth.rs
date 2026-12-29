//! HTTP Basic authentication for the WOOPSA server.
//!
//! Follows the C# `BaseAuthenticator`: requests without valid credentials are
//! rejected with `401 Unauthorized` and a `WWW-Authenticate` challenge. Basic
//! credentials are readable on the wire, so combine them with TLS (feature
//! `tls`, or a reverse proxy) unless the network is trusted.

use std::sync::Arc;

use axum::Router;
use axum::extract::{Request, State};
use axum::http::{HeaderValue, header};
use axum::middleware::Next;
use axum::response::Response;
use base64::Engine as _;

use crate::error::WoopsaError;
use crate::server::routes::{discard_request, error_response};

type Check = dyn Fn(&str, &str) -> bool + Send + Sync;

/// Decides which username/password pairs may use the server.
///
/// ```
/// use woopsa::object::WoopsaObject;
/// use woopsa::server::{AuthConfig, SubscriptionConfig, build_router};
///
/// let root = WoopsaObject::root();
/// let (_state, router) = build_router(root, SubscriptionConfig::default(), true, true);
/// let router = AuthConfig::credentials("operator", "secret").protect(router);
/// # let _ = router;
/// ```
#[derive(Clone)]
pub struct AuthConfig {
    challenge: HeaderValue,
    check: Arc<Check>,
}

impl std::fmt::Debug for AuthConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AuthConfig")
            .field("challenge", &self.challenge)
            .finish_non_exhaustive()
    }
}

impl AuthConfig {
    /// Accept exactly this pair. An empty password matches only an empty one.
    #[must_use]
    pub fn credentials(username: impl Into<String>, password: impl Into<String>) -> Self {
        let (expected_user, expected_password) = (username.into(), password.into());
        Self::check(move |username, password| {
            // Evaluate both, so timing does not tell which one was wrong.
            constant_time_eq(&expected_user, username)
                & constant_time_eq(&expected_password, password)
        })
    }

    /// Accept what `check(username, password)` accepts, like the delegate of
    /// the C# `SimpleAuthenticator`. It runs for every request and must not
    /// block.
    #[must_use]
    pub fn check(check: impl Fn(&str, &str) -> bool + Send + Sync + 'static) -> Self {
        AuthConfig {
            challenge: challenge("WoopsaServer"),
            check: Arc::new(check),
        }
    }

    /// Override the realm that browsers show in their login dialog.
    #[must_use]
    pub fn with_realm(mut self, realm: &str) -> Self {
        self.challenge = challenge(realm);
        self
    }

    /// Require authentication for every route of `router`.
    pub fn protect(self, router: Router) -> Router {
        router.layer(axum::middleware::from_fn_with_state(self, authenticate))
    }

    fn accepts(&self, authorization: &HeaderValue) -> bool {
        parse_basic_credentials(authorization)
            .is_some_and(|(username, password)| (self.check)(&username, &password))
    }
}

/// `Basic realm="…"`; characters a header cannot carry become `?`.
fn challenge(realm: &str) -> HeaderValue {
    let mut value = String::from("Basic realm=\"");
    for c in realm.chars() {
        match c {
            '"' | '\\' => value.extend(['\\', c]),
            ' '..='~' => value.push(c),
            _ => value.push('?'),
        }
    }
    value.push('"');
    HeaderValue::from_str(&value).expect("printable ASCII is a valid header value")
}

fn constant_time_eq(a: &str, b: &str) -> bool {
    a.len() == b.len()
        && a.bytes()
            .zip(b.bytes())
            .fold(0, |diff, (x, y)| diff | (x ^ y))
            == 0
}

/// Marks requests with valid credentials.
#[derive(Clone)]
pub(super) struct Authenticated;

async fn authenticate(
    State(auth): State<AuthConfig>,
    mut request: Request,
    next: Next,
) -> Response {
    let authorization = request.headers().get(header::AUTHORIZATION);
    if authorization.is_some_and(|value| auth.accepts(value)) {
        request.extensions_mut().insert(Authenticated);
        return next.run(request).await;
    }
    discard_request(request).await;
    let mut response = error_response(WoopsaError::unauthorized("Unauthorized"));
    response
        .headers_mut()
        .insert(header::WWW_AUTHENTICATE, auth.challenge);
    response
}

/// Parse `Basic <base64(user:password)>`.
fn parse_basic_credentials(header: &HeaderValue) -> Option<(String, String)> {
    let (scheme, encoded) = header.to_str().ok()?.split_once(' ')?;
    if !scheme.eq_ignore_ascii_case("Basic") {
        return None;
    }
    let decoded = base64::engine::general_purpose::STANDARD
        .decode(encoded.trim())
        .ok()?;
    // Clients send UTF-8 (RFC 7617) or, like .NET, ISO-8859-1.
    let text = String::from_utf8(decoded)
        .unwrap_or_else(|e| e.into_bytes().into_iter().map(char::from).collect());
    let (username, password) = text.split_once(':')?;
    Some((username.to_string(), password.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn accepts(auth: &AuthConfig, scheme: &str, credentials: &[u8]) -> bool {
        let encoded = base64::engine::general_purpose::STANDARD.encode(credentials);
        auth.accepts(&HeaderValue::from_str(&format!("{scheme} {encoded}")).unwrap())
    }

    #[test]
    fn only_the_exact_pair_is_accepted() {
        let auth = AuthConfig::credentials("woopsa", "se:cret");
        assert!(accepts(&auth, "Basic", b"woopsa:se:cret"));
        for wrong in [
            "woopsa:",
            "woopsa:se",
            "Woopsa:se:cret",
            ":se:cret",
            "woopsa",
            "",
        ] {
            assert!(!accepts(&auth, "Basic", wrong.as_bytes()), "{wrong}");
        }
    }

    #[test]
    fn an_empty_password_is_not_a_wildcard() {
        let auth = AuthConfig::credentials("woopsa", "");
        assert!(accepts(&auth, "Basic", b"woopsa:"));
        assert!(!accepts(&auth, "Basic", b"woopsa:anything"));
    }

    #[test]
    fn scheme_ignores_case_and_other_schemes_fail() {
        let auth = AuthConfig::credentials("u", "p");
        assert!(accepts(&auth, "basic", b"u:p"));
        assert!(!accepts(&auth, "Bearer", b"u:p"));
        assert!(!auth.accepts(&HeaderValue::from_static("Basic !!!")));
        assert!(!auth.accepts(&HeaderValue::from_static("Basic")));
    }

    #[test]
    fn umlauts_work_in_both_encodings() {
        let auth = AuthConfig::credentials("jürg", "grün");
        assert!(accepts(&auth, "Basic", "jürg:grün".as_bytes()));
        assert!(accepts(&auth, "Basic", b"j\xfcrg:gr\xfcn"));
    }

    #[test]
    fn realm_cannot_break_the_header() {
        let auth = AuthConfig::credentials("u", "p").with_realm("A \"B\"\r\nX: ü");
        assert_eq!(auth.challenge, "Basic realm=\"A \\\"B\\\"??X: ?\"");
    }

    #[test]
    fn debug_output_hides_credentials() {
        let text = format!("{:?}", AuthConfig::credentials("woopsa", "secret"));
        assert!(
            !text.contains("secret") && !text.contains("woopsa"),
            "{text}"
        );
    }
}
