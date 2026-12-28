//! Route handlers for the four WOOPSA verbs (feature `server`).
//!
//! URL model (C# `WoopsaServer.AddRoutes`, prefix `/woopsa`):
//! - `GET  /{prefix}/meta/{path}`   — object metadata
//! - `GET  /{prefix}/read/{path}`   — property value
//! - `POST /{prefix}/write/{path}`  — form `value=…`, property write
//! - `POST /{prefix}/invoke/{path}` — form `{arg}={value}…`, method invoke
//!
//! Responses are JSON with `Cache-Control: no-cache, no-store`; errors map to
//! HTTP 404/400/500 with a JSON `{"Error":true,"Message":…,"Type":…}` body.
//! `invoke` of WaitNotification is special-cased to run the blocking Condvar
//! wait inside `spawn_blocking` (C# blocks the HTTP thread similarly).

use std::collections::HashMap;
use std::sync::Arc;

use axum::Router;
use axum::extract::{Path, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use serde_json::Value;

use crate::error::WoopsaError;
use crate::meta::{meta_result, value_result};
use crate::node::WoopsaNode;
use crate::server::resolver::{Resolved, resolve};
use crate::server::subscription::{METHOD_WAIT_NOTIFICATION, SERVICE_NAME};
use crate::value::{WoopsaValue, WoopsaValueType};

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

fn error_response(error: WoopsaError) -> Response {
    let status = StatusCode::from_u16(error.error_type().http_status())
        .unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    (
        status,
        [(header::CACHE_CONTROL, NO_CACHE)],
        axum::Json(error.to_json()),
    )
        .into_response()
}

/// Unknown verb, or a verb used with the wrong HTTP method (404 like in C#).
async fn unroutable(method: axum::http::Method, uri: axum::http::Uri) -> Response {
    error_response(WoopsaError::not_found(format!(
        "No Woopsa verb at {method} {}",
        uri.path()
    )))
}

/// `GET /{prefix}/meta/{path}` — resolve and serialize node metadata.
async fn meta_route(
    State(state): State<Arc<WoopsaServerState>>,
    Path((_prefix, path)): Path<(String, String)>,
) -> Response {
    match resolve(&state.root, &path) {
        Ok(Resolved::Node(node)) => json_response(meta_result(&*node)),
        Ok(_) => error_response(WoopsaError::invalid_operation(format!(
            "Cannot get metadata of a non-container for path {path}"
        ))),
        Err(e) => error_response(e),
    }
}

/// `GET /{prefix}/meta` — metadata of the root node itself.
async fn meta_root(State(state): State<Arc<WoopsaServerState>>) -> Response {
    json_response(meta_result(&*state.root))
}

/// `GET /{prefix}/read/{path}` — read the property value.
async fn read_route(
    State(state): State<Arc<WoopsaServerState>>,
    Path((_prefix, path)): Path<(String, String)>,
) -> Response {
    match resolve(&state.root, &path) {
        Ok(Resolved::Property { node, property }) => match node.read_property(property) {
            Ok(v) => json_response(value_result(&v)),
            Err(e) => error_response(e),
        },
        Ok(_) => error_response(WoopsaError::invalid_operation(format!(
            "Cannot read value of a non-WoopsaProperty for path {path}"
        ))),
        Err(e) => error_response(e),
    }
}

fn parse_form(body: &[u8]) -> HashMap<String, String> {
    form_urlencoded::parse(body)
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect()
}

/// `POST /{prefix}/write/{path}` — write the form field `value`.
async fn write_route(
    State(state): State<Arc<WoopsaServerState>>,
    Path((_prefix, path)): Path<(String, String)>,
    body: axum::body::Bytes,
) -> Response {
    let form = parse_form(&body);

    let resolution = match resolve(&state.root, &path) {
        Ok(r) => r,
        Err(e) => return error_response(e),
    };

    let Resolved::Property { node, property } = resolution else {
        return error_response(WoopsaError::invalid_operation(format!(
            "Cannot write value of a non-WoopsaProperty for path {path}"
        )));
    };

    let Some(meta) = node.property_meta(property) else {
        return error_response(WoopsaError::not_found(format!(
            "Woopsa property not found : {property}"
        )));
    };

    // The C# client sends `Value`, the JavaScript client `value`.
    let Some(text) = form.get("value").or_else(|| form.get("Value")) else {
        return error_response(WoopsaError::invalid_operation("Missing form field 'value'"));
    };

    let value = match WoopsaValue::new_checked(text, meta.value_type) {
        Ok(v) => v,
        Err(e) => return error_response(e),
    };

    match node.write_property(property, value) {
        // Spec v1.2.1: the server replies with the value that was written.
        Ok(applied) => json_response(value_result(&applied)),
        Err(e) => error_response(e),
    }
}

/// `POST /{prefix}/invoke/{path}` — invoke a method with named form arguments.
async fn invoke_route(
    State(state): State<Arc<WoopsaServerState>>,
    Path((_prefix, path)): Path<(String, String)>,
    body: axum::body::Bytes,
) -> Response {
    let form = parse_form(&body);

    let resolution = match resolve(&state.root, &path) {
        Ok(r) => r,
        Err(e) => return error_response(e),
    };

    let Resolved::Method { node, method } = resolution else {
        return error_response(WoopsaError::invalid_operation(format!(
            "Cannot invoke a non-WoopsaMethod for path {path}"
        )));
    };

    let Some(meta) = node.method_meta(method) else {
        return error_response(WoopsaError::not_found(format!(
            "Woopsa method not found : {method}"
        )));
    };

    // Special case: SubscriptionService/WaitNotification runs the blocking wait
    // in `spawn_blocking` (long-polling, up to the configured timeout).
    if node.name() == SERVICE_NAME && method == METHOD_WAIT_NOTIFICATION {
        let (channel, last) = match (
            form.get("SubscriptionChannel")
                .and_then(|v| v.parse::<i64>().ok()),
            form.get("LastNotificationId")
                .and_then(|v| v.parse::<i64>().ok()),
        ) {
            (Some(c), Some(l)) => (c, l),
            _ => {
                return error_response(WoopsaError::invalid_operation(
                    "Missing or invalid SubscriptionChannel/LastNotificationId",
                ));
            }
        };
        let engine = Arc::clone(&state.subscription);
        let result =
            tokio::task::spawn_blocking(move || engine.wait_notification_blocking(channel, last))
                .await;
        return match result {
            // WaitNotification returns a JsonData WoopsaValue: wrap the raw
            // array in the standard value envelope, like any other invoke.
            Ok(Ok(json)) => match WoopsaValue::from_json_value(json) {
                Ok(v) => json_response(value_result(&v)),
                Err(e) => error_response(e),
            },
            Ok(Err(e)) => error_response(e),
            Err(e) => error_response(WoopsaError::other(format!(
                "WaitNotification task failed: {e}"
            ))),
        };
    }

    // Generic invoke: bind every declared argument by name from the form.
    let mut arguments = HashMap::new();
    for arg in &meta.argument_infos {
        let Some(text) = form.get(&arg.name) else {
            return error_response(WoopsaError::invalid_operation(format!(
                "Missing argument {} for method {method}",
                arg.name
            )));
        };
        let value = match WoopsaValue::new_checked(text, arg.value_type) {
            Ok(v) => v,
            Err(e) => return error_response(e),
        };
        arguments.insert(arg.name.clone(), value);
    }
    if form.len() != meta.argument_infos.len() {
        return error_response(WoopsaError::invalid_operation(format!(
            "Wrong argument count for method {method}"
        )));
    }

    // Methods are synchronous user code and may block (MultiRequest can embed a
    // WaitNotification): keep them off the async workers.
    let method = method.to_string();
    let result = tokio::task::spawn_blocking(move || node.invoke_method(&method, &arguments)).await;
    let result = match result {
        Ok(result) => result,
        Err(e) => return error_response(WoopsaError::other(format!("Invoke failed: {e}"))),
    };
    match result {
        Ok(result) => {
            if result.value_type() == WoopsaValueType::Null {
                // void methods: the C# server replies with the literal `null`.
                json_response(Value::Null)
            } else {
                json_response(value_result(&result))
            }
        }
        Err(e) => error_response(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn form_parser_decodes_urlencoded() {
        let form = parse_form(b"value=24.2&name=Geneva%20City");
        assert_eq!(form.get("value").map(String::as_str), Some("24.2"));
        assert_eq!(form.get("name").map(String::as_str), Some("Geneva City"));
    }
}
