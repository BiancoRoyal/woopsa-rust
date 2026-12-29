//! Route handlers for the four WOOPSA verbs (feature `server`).
//!
//! URL model (C# `WoopsaServer.AddRoutes`, prefix `/woopsa`):
//! - `GET  /{prefix}/meta/{path}`   — object metadata
//! - `GET  /{prefix}/read/{path}`   — property value
//! - `POST /{prefix}/write/{path}`  — form `value=…`, property write
//! - `POST /{prefix}/invoke/{path}` — form `{arg}={value}…`, method invoke
//!
//! Responses are JSON with `Cache-Control: no-cache, no-store`; errors map to
//! HTTP 404/400/500 with a JSON `{"Error":true,"Message":…,"Type":…}` body and
//! the message in the status line. The verbs share their implementation with
//! [`crate::server::multirequest`], so both ways behave the same.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::extract::{DefaultBodyLimit, FromRequest, FromRequestParts, Path, Request, State};
use axum::http::request::Parts;
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{RequestExt, Router};
use http_body_util::{BodyExt, LengthLimitError};
use hyper::ext::ReasonPhrase;
use serde_json::{Value, json};

use crate::error::WoopsaError;
use crate::node::WoopsaNode;
use crate::path::path_segments;
use crate::server::ServerLimits;
use crate::server::auth::Authenticated;
use crate::server::multirequest::{
    Source, bind_arguments, guarded_blocking, handle_invoke, handle_meta, handle_read, handle_write,
};
use crate::server::resolver::{Resolved, resolve};
use crate::server::subscription::{self, SubscriptionService};

/// Shared server state (root node + subscription engine).
pub struct WoopsaServerState {
    /// Root node of the published object tree.
    pub root: Arc<dyn WoopsaNode>,
    /// Subscription engine handle.
    pub subscription: Arc<SubscriptionService>,
    /// Whether `subscription` is published in the object tree.
    pub(super) subscription_published: bool,
}

impl WoopsaServerState {
    fn is_wait_notification(&self, path: &str) -> bool {
        self.subscription_published
            && path_segments(path)
                == [
                    subscription::SERVICE_NAME,
                    subscription::METHOD_WAIT_NOTIFICATION,
                ]
    }
}

/// Build the full WOOPSA router for the given state.
pub fn router(state: Arc<WoopsaServerState>) -> Router {
    Router::new()
        // `meta` with a path …
        .route(
            "/{prefix}/meta/{*path}",
            get(meta_route).with_state(Arc::clone(&state)),
        )
        // … the root meta on the bare prefix, and tolerated trailing slash
        // (the C# server treats `meta/` as the root, so we accept it too).
        .route(
            "/{prefix}/meta",
            get(meta_root).with_state(Arc::clone(&state)),
        )
        .route(
            "/{prefix}/meta/",
            get(meta_root).with_state(Arc::clone(&state)),
        )
        .route(
            "/{prefix}/read/{*path}",
            get(read_route).with_state(Arc::clone(&state)),
        )
        .route(
            "/{prefix}/write/{*path}",
            post(write_route).with_state(Arc::clone(&state)),
        )
        .route(
            "/{prefix}/invoke/{*path}",
            post(invoke_route).with_state(Arc::clone(&state)),
        )
        // Clients rely on a JSON error envelope for every failure.
        .fallback(unroutable)
        .method_not_allowed_fallback(unroutable)
}

const NO_CACHE: &str = "no-cache, no-store";

fn json_response(value: Value) -> Response {
    (
        StatusCode::OK,
        [(header::CACHE_CONTROL, NO_CACHE)],
        axum::Json(value),
    )
        .into_response()
}

/// Longest error description repeated in the HTTP status line.
const MAX_REASON_LENGTH: usize = 200;

pub(super) fn error_response(error: WoopsaError) -> Response {
    // Printable ASCII only: the message may quote client input.
    let reason: String = error
        .to_string()
        .chars()
        .take(MAX_REASON_LENGTH)
        .map(|c| match c {
            ' '..='~' => c,
            _ if c.is_control() => ' ',
            _ => '?',
        })
        .collect();
    let status = StatusCode::from_u16(error.http_status());
    let mut response = (
        status.unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
        [(header::CACHE_CONTROL, NO_CACHE)],
        axum::Json(error.to_json()),
    )
        .into_response();
    if let Ok(reason) = ReasonPhrase::try_from(reason) {
        response.extensions_mut().insert(reason);
    }
    response
}

fn verb_response(result: Result<Value, WoopsaError>) -> Response {
    result.map_or_else(error_response, json_response)
}

/// Unknown verb, or a verb used with the wrong HTTP method (404 like in C#).
async fn unroutable(request: Request) -> Response {
    let message = format!(
        "No Woopsa verb at {} {}",
        request.method(),
        request.uri().path()
    );
    discard_request(request).await;
    error_response(WoopsaError::not_found(message))
}

/// Woopsa path of the request; undecodable paths yield a Woopsa error.
struct WoopsaPath(String);

impl<S: Send + Sync> FromRequestParts<S> for WoopsaPath {
    type Rejection = Response;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Response> {
        Path::<(String, String)>::from_request_parts(parts, state)
            .await
            .map(|Path((_prefix, path))| WoopsaPath(path))
            .map_err(|e| error_response(WoopsaError::invalid_operation(e.body_text())))
    }
}

#[derive(Clone)]
struct AllowedOrigins(Arc<[String]>);

/// Let web pages from other `origins`, e.g. `https://hmi.example`, write and
/// invoke through `router`. To read the answers they also need CORS headers.
///
/// By default such requests are rejected: a browser adds the credentials it
/// knows, so any website could otherwise operate the machine in the name of a
/// user who is logged in.
///
/// Behind a reverse proxy, either let it forward the original `Host` header or
/// list the public address here; otherwise the server's own pages look foreign.
///
/// Without [`AuthConfig`](super::AuthConfig), pages of the server itself must be
/// listed as well if its name is a public one, such as `plant.example.com`. The
/// owner of any other public name can let it point to the server (DNS
/// rebinding), and to a browser its website then is one of the server.
pub fn allow_origins<S: Into<String>>(
    router: Router,
    origins: impl IntoIterator<Item = S>,
) -> Router {
    let origins = origins.into_iter().map(Into::into).collect();
    router.layer(axum::Extension(AllowedOrigins(origins)))
}

/// Browsers name the website a POST comes from; other clients do not.
fn is_foreign_website(request: &Request) -> bool {
    let Some(origin) = request.headers().get(header::ORIGIN) else {
        return false;
    };
    let origin = origin.to_str().unwrap_or_default();
    let host = request
        .headers()
        .get(header::HOST)
        .and_then(|host| host.to_str().ok())
        // HTTP/2 has no Host header
        .or_else(|| {
            request
                .uri()
                .authority()
                .map(|authority| authority.as_str())
        });
    let own = origin.split_once("://").is_some_and(|(scheme, authority)| {
        let port = if scheme == "https" { ":443" } else { ":80" };
        // browsers leave out the default port, proxies may add it
        let host = host.map(|host| host.strip_suffix(port).unwrap_or(host));
        host.is_some_and(|host| host.eq_ignore_ascii_case(authority))
    });
    let own = own
        && (request.extensions().get::<Authenticated>().is_some()
            || host.is_some_and(is_private_name));
    let allowed = request
        .extensions()
        .get::<AllowedOrigins>()
        .is_some_and(|allowed| allowed.0.iter().any(|o| o.eq_ignore_ascii_case(origin)));
    !own && !allowed
}

/// Whether nobody on the internet can own `host` (with or without a port): an
/// address, a name without a domain, or one of a domain reserved for local use.
fn is_private_name(host: &str) -> bool {
    let name = match host.rsplit_once(':') {
        Some((name, port)) if port.bytes().all(|b| b.is_ascii_digit()) => name,
        _ => host,
    };
    let name = name.trim_end_matches('.').to_ascii_lowercase();
    name.starts_with('[')
        || name.parse::<std::net::Ipv4Addr>().is_ok()
        || !name.contains('.')
        || [".localhost", ".local", ".internal", ".home.arpa"]
            .iter()
            .any(|domain| name.ends_with(domain))
}

/// Form fields of the request; unreadable bodies yield a Woopsa error.
struct Form(HashMap<String, Value>);

impl<S: Send + Sync> FromRequest<S> for Form {
    type Rejection = Response;

    async fn from_request(request: Request, _state: &S) -> Result<Self, Response> {
        if is_foreign_website(&request) {
            discard_request(request).await;
            return Err(error_response(WoopsaError::invalid_operation(
                "Requests from other websites are not allowed; the server can allow them with \
                 allow_origins",
            )));
        }
        let timeout = request.extensions().get::<BodyTimeout>();
        let timeout = timeout.map_or(ServerLimits::default().body_timeout, |timeout| timeout.0);
        read_body(request.into_limited_body(), timeout)
            .await
            .map(|body| Form(parse_form(&body)))
            .map_err(error_response)
    }
}

/// How long the body of a rejected request is read before answering.
const MAX_DISCARD_TIME: Duration = Duration::from_secs(10);

/// How long a client may take to send the body of a request.
#[derive(Clone, Copy)]
struct BodyTimeout(Duration);

/// Applies those limits that concern a request.
pub(super) fn with_limits(router: Router, limits: &ServerLimits) -> Router {
    router
        .layer(DefaultBodyLimit::max(limits.max_request_size))
        .layer(axum::Extension(BodyTimeout(limits.body_timeout)))
}

async fn read_body(body: Body, timeout: Duration) -> Result<Vec<u8>, WoopsaError> {
    tokio::time::timeout(timeout, collect_body(body))
        .await
        .unwrap_or_else(|_| {
            Err(WoopsaError::invalid_operation(
                "Request body not received in time",
            ))
        })
}

async fn collect_body(mut body: Body) -> Result<Vec<u8>, WoopsaError> {
    let mut bytes = Vec::new();
    while let Some(frame) = body.frame().await {
        match frame {
            Ok(frame) => bytes.extend_from_slice(frame.data_ref().map_or(&[], |data| data)),
            Err(error) if exceeds_limit(&error) => {
                drop(bytes);
                discard(body).await;
                return Err(WoopsaError::invalid_operation("Request body too large"));
            }
            Err(error) => {
                return Err(WoopsaError::invalid_operation(format!(
                    "Request body unreadable: {error}"
                )));
            }
        }
    }
    Ok(bytes)
}

/// Reads the rest of the body without keeping it, before an early answer:
/// closing while the client still sends would reset the connection, and the
/// client would never see the error.
async fn discard(mut body: Body) {
    let read = async {
        while let Some(frame) = body.frame().await {
            if frame.is_err_and(|error| !exceeds_limit(&error)) {
                return;
            }
            // Lets the timeout end the loop even if data is always available.
            tokio::task::yield_now().await;
        }
    };
    let _ = tokio::time::timeout(MAX_DISCARD_TIME, read).await;
}

/// Reads and drops the body of a request that is rejected unseen.
pub(super) async fn discard_request(request: Request) {
    discard(request.into_body()).await;
}

fn exceeds_limit(error: &axum::Error) -> bool {
    let mut source = std::error::Error::source(error);
    while let Some(error) = source {
        if error.is::<LengthLimitError>() {
            return true;
        }
        source = error.source();
    }
    false
}

fn parse_form(body: &[u8]) -> HashMap<String, Value> {
    form_urlencoded::parse(body)
        .map(|(k, v)| (k.into_owned(), Value::String(v.into_owned())))
        .collect()
}

type SharedState = State<Arc<WoopsaServerState>>;

/// `GET /{prefix}/meta/{path}` — resolve and serialize node metadata.
async fn meta_route(State(state): SharedState, WoopsaPath(path): WoopsaPath) -> Response {
    verb_response(guarded_blocking(move || handle_meta(&state.root, &path)).await)
}

/// `GET /{prefix}/meta` — metadata of the root node itself.
async fn meta_root(State(state): SharedState) -> Response {
    verb_response(guarded_blocking(move || handle_meta(&state.root, "")).await)
}

/// `GET /{prefix}/read/{path}` — read the property value.
async fn read_route(State(state): SharedState, WoopsaPath(path): WoopsaPath) -> Response {
    verb_response(guarded_blocking(move || handle_read(&state.root, &path)).await)
}

/// `POST /{prefix}/write/{path}` — write the form field `value`.
async fn write_route(
    State(state): SharedState,
    WoopsaPath(path): WoopsaPath,
    Form(mut form): Form,
) -> Response {
    // The C# client sends `Value`, the JavaScript client `value`.
    let value = form.remove("value").or_else(|| form.remove("Value"));
    verb_response(
        guarded_blocking(move || handle_write(&state.root, &path, value, Source::Form)).await,
    )
}

/// `POST /{prefix}/invoke/{path}` — invoke a method with named form arguments.
async fn invoke_route(
    State(state): SharedState,
    WoopsaPath(path): WoopsaPath,
    Form(arguments): Form,
) -> Response {
    // Waits for seconds by design, so it must not occupy a thread per client.
    if state.is_wait_notification(&path) {
        return verb_response(wait_notification(&state, &path, &arguments).await);
    }
    verb_response(
        guarded_blocking(move || handle_invoke(&state.root, &path, &arguments, Source::Form)).await,
    )
}

async fn wait_notification(
    state: &WoopsaServerState,
    path: &str,
    arguments: &HashMap<String, Value>,
) -> Result<Value, WoopsaError> {
    let Resolved::Method { node, method } = resolve(&state.root, path)? else {
        return Err(WoopsaError::not_found(path));
    };
    let meta = node
        .method_meta(method)
        .ok_or_else(|| WoopsaError::not_found(path))?;
    let (channel, last) =
        subscription::wait_arguments(&bind_arguments(&meta, arguments, Source::Form)?)?;
    let notifications = state.subscription.wait_notification(channel, last).await?;
    Ok(json!({ "Value": notifications, "Type": meta.return_type.as_str() }))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A body of which no byte ever arrives.
    struct Silent;

    impl hyper::body::Body for Silent {
        type Data = axum::body::Bytes;
        type Error = std::convert::Infallible;

        fn poll_frame(
            self: std::pin::Pin<&mut Self>,
            _: &mut std::task::Context<'_>,
        ) -> std::task::Poll<Option<Result<hyper::body::Frame<Self::Data>, Self::Error>>> {
            std::task::Poll::Pending
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_body_that_does_not_arrive_is_given_up() {
        let started = tokio::time::Instant::now();
        let error = read_body(Body::new(Silent), Duration::from_secs(60))
            .await
            .unwrap_err();
        assert!(error.to_string().contains("in time"), "{error}");
        assert_eq!(started.elapsed().as_secs(), 60);
    }

    #[test]
    fn form_parser_decodes_urlencoded() {
        let form = parse_form(b"value=24.2&name=Geneva%20City");
        assert_eq!(form.get("value").and_then(Value::as_str), Some("24.2"));
        assert_eq!(
            form.get("name").and_then(Value::as_str),
            Some("Geneva City")
        );
    }
}
