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
use axum::extract::{FromRequest, FromRequestParts, Path, Request, State};
use axum::http::request::Parts;
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{RequestExt, Router};
use http_body_util::{BodyExt, LengthLimitError};
use hyper::ext::ReasonPhrase;
use serde_json::Value;

use crate::error::WoopsaError;
use crate::node::WoopsaNode;
use crate::server::multirequest::{guarded, handle_invoke, handle_meta, handle_read, handle_write};

/// Shared server state (root node + subscription engine).
pub struct WoopsaServerState {
    /// Root node of the published object tree.
    pub root: Arc<dyn WoopsaNode>,
    /// Subscription engine handle.
    pub subscription: Arc<crate::server::subscription::SubscriptionService>,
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
    let mut response = (
        error.http_status(),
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

/// Form fields of the request; unreadable bodies yield a Woopsa error.
struct Form(HashMap<String, Value>);

impl<S: Send + Sync> FromRequest<S> for Form {
    type Rejection = Response;

    async fn from_request(request: Request, _state: &S) -> Result<Self, Response> {
        read_body(request.into_limited_body())
            .await
            .map(|body| Form(parse_form(&body)))
            .map_err(error_response)
    }
}

/// How long the body of a rejected request is read before answering.
const MAX_DISCARD_TIME: Duration = Duration::from_secs(10);

async fn read_body(mut body: Body) -> Result<Vec<u8>, WoopsaError> {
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
    verb_response(guarded(|| handle_meta(&state.root, &path)))
}

/// `GET /{prefix}/meta` — metadata of the root node itself.
async fn meta_root(State(state): SharedState) -> Response {
    verb_response(guarded(|| handle_meta(&state.root, "")))
}

/// `GET /{prefix}/read/{path}` — read the property value.
async fn read_route(State(state): SharedState, WoopsaPath(path): WoopsaPath) -> Response {
    verb_response(guarded(|| handle_read(&state.root, &path)))
}

/// `POST /{prefix}/write/{path}` — write the form field `value`.
async fn write_route(
    State(state): SharedState,
    WoopsaPath(path): WoopsaPath,
    Form(mut form): Form,
) -> Response {
    // The C# client sends `Value`, the JavaScript client `value`.
    let value = form.remove("value").or_else(|| form.remove("Value"));
    verb_response(guarded(|| handle_write(&state.root, &path, value)))
}

/// `POST /{prefix}/invoke/{path}` — invoke a method with named form arguments.
async fn invoke_route(
    State(state): SharedState,
    WoopsaPath(path): WoopsaPath,
    Form(arguments): Form,
) -> Response {
    // Methods are synchronous user code and may block (WaitNotification does so
    // by design): keep them off the async workers.
    let invoked = tokio::task::spawn_blocking(move || {
        guarded(|| handle_invoke(&state.root, &path, &arguments))
    })
    .await;
    verb_response(
        invoked.unwrap_or_else(|e| Err(WoopsaError::other(format!("Invoke failed: {e}")))),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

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
