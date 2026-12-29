//! MultiRequest native extension (feature `server`).
//!
//! A root-level method named `MultiRequest` taking a JsonData array of requests
//! and answering with an array of `{"Id":n,"Result":<embedded JSON>}` entries.
//! Per-request failures become embedded error objects — the HTTP response
//! itself stays 200 (C# `WoopsaMultiRequestHandler`).

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock, Weak};

use serde_json::{Value, json};

use crate::error::WoopsaError;
use crate::meta::{meta_result, value_result};
use crate::node::{ArgumentInfo, MethodMeta, WoopsaNode};
use crate::object::{MethodHandler, WoopsaObject};
use crate::server::resolver::{Resolved, resolve};
use crate::value::{WoopsaValue, WoopsaValueType};

/// Wire names (C# `WoopsaMultiRequestConst`).
pub const METHOD_NAME: &str = "MultiRequest";
pub const ARGUMENT_NAME: &str = "Requests";

/// Attach the `MultiRequest` method to the root object.
///
/// The handler resolves each embedded request against the finalized root —
/// supplied lazily via a [`OnceLock`]-carrying Arc, because the finalized root
/// contains this very method (the server publishes it right after composing
/// the tree; see `crate::server::build_router`). It is held weakly, otherwise
/// the tree would keep itself alive after the server is dropped.
pub fn attach(root: &mut WoopsaObject, state_root: Arc<OnceLock<Weak<dyn WoopsaNode>>>) {
    let handler: MethodHandler = Arc::new(move |args| {
        let requests_arg = args
            .get(ARGUMENT_NAME)
            .ok_or_else(|| {
                WoopsaError::invalid_operation(format!("Missing argument {ARGUMENT_NAME}"))
            })?
            .clone();
        let requests = parse_requests(&requests_arg)?;
        let finalized = state_root
            .get()
            .and_then(Weak::upgrade)
            .ok_or_else(|| WoopsaError::other("Server root not available"))?;
        let responses = handle_requests(&finalized, &requests);
        WoopsaValue::from_json_value(Value::Array(responses))
    });

    root.add_method(
        METHOD_NAME,
        WoopsaValueType::JsonData,
        vec![ArgumentInfo {
            name: ARGUMENT_NAME.into(),
            value_type: WoopsaValueType::JsonData,
        }],
        handler,
    );
}

/// One embedded request (C# `ServerRequest`).
#[derive(Debug, Clone)]
pub struct MultiRequest {
    /// Client-side correlation id.
    pub id: i64,
    /// One of `read`, `write`, `meta`, `invoke`.
    pub verb: String,
    /// Target path.
    pub path: String,
    /// Write payload as raw JSON value (optional).
    pub value: Option<Value>,
    /// Invoke arguments as raw JSON values, keyed by name.
    pub arguments: HashMap<String, Value>,
}

fn parse_requests(arg: &WoopsaValue) -> Result<Vec<MultiRequest>, WoopsaError> {
    let json = arg.as_json()?;
    let array = json
        .as_array()
        .ok_or_else(|| WoopsaError::invalid_operation("MultiRequest needs an array of requests"))?;

    let mut requests = Vec::with_capacity(array.len());
    for entry in array {
        let id = entry
            .get("Id")
            .and_then(Value::as_i64)
            .ok_or_else(|| WoopsaError::invalid_operation("MultiRequest entry missing Id"))?;
        let verb = entry
            .get("Verb")
            .and_then(Value::as_str)
            .ok_or_else(|| WoopsaError::invalid_operation("MultiRequest entry missing Verb"))?
            .to_string();
        let path = entry
            .get("Path")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let value = entry.get("Value").cloned();
        let mut arguments = HashMap::new();
        if let Some(Value::Object(map)) = entry.get("Arguments") {
            for (k, v) in map {
                arguments.insert(k.clone(), v.clone());
            }
        }
        requests.push(MultiRequest {
            id,
            verb,
            path,
            value,
            arguments,
        });
    }
    Ok(requests)
}

/// Execute all embedded requests; failures become embedded error JSON.
fn handle_requests(root: &Arc<dyn WoopsaNode>, requests: &[MultiRequest]) -> Vec<Value> {
    let mut bytes = 0;
    let mut handle = |request: &MultiRequest| {
        let result = if is_abandoned() {
            abandoned().to_json()
        } else if bytes < MAX_RESPONSE_BYTES {
            guarded(|| handle_one(root, request)).unwrap_or_else(|e| e.to_json())
        } else {
            WoopsaError::invalid_operation("Not executed: the MultiRequest response is too large")
                .to_json()
        };
        bytes += text_bytes(&result);
        json!({ "Id": request.id, "Result": result })
    };
    requests.iter().map(&mut handle).collect()
}

/// A short request can ask for the same long text many times. Requests after
/// this much data are answered with an error instead of being executed.
const MAX_RESPONSE_BYTES: usize = 16 * 1024 * 1024;

/// Approximate size of `json` on the wire.
fn text_bytes(json: &Value) -> usize {
    match json {
        Value::String(text) => text.len(),
        Value::Array(entries) => entries.iter().map(text_bytes).sum(),
        Value::Object(fields) => fields.iter().map(|(k, v)| k.len() + text_bytes(v)).sum(),
        _ => 8,
    }
}

thread_local! {
    /// Set when nobody waits any more for what this thread is doing.
    static ABANDONED: RefCell<Arc<AtomicBool>> = RefCell::default();
}

fn is_abandoned() -> bool {
    ABANDONED.with_borrow(|flag| flag.load(Ordering::Relaxed))
}

fn abandoned() -> WoopsaError {
    WoopsaError::other("Not executed: the client has gone, or the server was stopped")
}

struct AbandonOnDrop(Arc<AtomicBool>);

impl Drop for AbandonOnDrop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

/// [`guarded`] on a thread that may block: getters, setters and methods are
/// synchronous user code and must not hold up the async workers.
///
/// When the future is dropped, because the client has gone or the server was
/// stopped, what has not begun yet is not begun any more: a machine must not
/// move at a time when nobody expects it.
pub(super) async fn guarded_blocking(
    run: impl FnOnce() -> Result<Value, WoopsaError> + Send + 'static,
) -> Result<Value, WoopsaError> {
    let guard = AbandonOnDrop(Arc::default());
    let flag = Arc::clone(&guard.0);
    let run = move || {
        ABANDONED.set(flag);
        if is_abandoned() {
            return Err(abandoned());
        }
        guarded(run)
    };
    tokio::task::spawn_blocking(run)
        .await
        .unwrap_or_else(|e| Err(WoopsaError::other(format!("Request aborted: {e}"))))
}

/// Run user code (getters, setters, methods); a panic becomes an error response.
fn guarded(run: impl FnOnce() -> Result<Value, WoopsaError>) -> Result<Value, WoopsaError> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(run))
        .unwrap_or_else(|_| Err(WoopsaError::other("The server code panicked")))
}

fn handle_one(root: &Arc<dyn WoopsaNode>, request: &MultiRequest) -> Result<Value, WoopsaError> {
    match request.verb.as_str() {
        "read" => handle_read(root, &request.path),
        "meta" => handle_meta(root, &request.path),
        "write" => handle_write(root, &request.path, request.value.clone(), Source::Json),
        "invoke" => handle_invoke(root, &request.path, &request.arguments, Source::Json),
        other => Err(WoopsaError::invalid_operation(format!(
            "Invalid MultiRequest verb {other}"
        ))),
    }
}

pub(super) fn handle_read(root: &Arc<dyn WoopsaNode>, path: &str) -> Result<Value, WoopsaError> {
    match resolve(root, path)? {
        Resolved::Property { node, property } => {
            let value = node.read_property(property)?;
            check_depth(&value, MAX_READ_DEPTH)?;
            Ok(value_result(&value))
        }
        _ => Err(WoopsaError::invalid_operation(format!(
            "Cannot read value of a non-WoopsaProperty for path {path}"
        ))),
    }
}

pub(super) fn handle_meta(root: &Arc<dyn WoopsaNode>, path: &str) -> Result<Value, WoopsaError> {
    match resolve(root, path)? {
        Resolved::Node(node) => Ok(meta_result(&*node)),
        _ => Err(WoopsaError::invalid_operation(format!(
            "Cannot get metadata of a non-container for path {path}"
        ))),
    }
}

pub(super) fn handle_write(
    root: &Arc<dyn WoopsaNode>,
    path: &str,
    value: Option<Value>,
    source: Source,
) -> Result<Value, WoopsaError> {
    let value = value.ok_or_else(|| {
        WoopsaError::invalid_operation(format!("Write to {path} without a value"))
    })?;

    match resolve(root, path)? {
        Resolved::Property { node, property } => {
            let meta = node
                .property_meta(property)
                .ok_or_else(|| WoopsaError::not_found(path.to_string()))?;
            if meta.read_only {
                return Err(WoopsaError::invalid_operation(format!(
                    "Cannot write a read-only Woopsa property {property}"
                )));
            }
            let text = json_to_wire_text(&value, meta.value_type, source);
            let checked = checked(&text, meta.value_type)?;
            check_depth(&checked, MAX_WRITE_DEPTH)?;
            Ok(value_result(&node.write_property(property, checked)?))
        }
        _ => Err(WoopsaError::invalid_operation(format!(
            "Cannot write value of a non-WoopsaProperty for path {path}"
        ))),
    }
}

/// Levels of a `JsonData` property. Parsers stop at 128, and notifications and
/// `MultiRequest` add 4: one value that a client cannot parse would keep it from
/// ever receiving the others.
pub(super) const MAX_READ_DEPTH: usize = 120;
/// Less, as the server may publish it as a part of something else.
const MAX_WRITE_DEPTH: usize = 100;

pub(super) fn check_depth(value: &WoopsaValue, max: usize) -> Result<(), WoopsaError> {
    if value.value_type() != WoopsaValueType::JsonData {
        return Ok(());
    }
    let (mut depth, mut in_text, mut escaped) = (0_usize, false, false);
    for byte in value.as_text().bytes() {
        match byte {
            _ if escaped => escaped = false,
            b'\\' if in_text => escaped = true,
            b'"' => in_text = !in_text,
            _ if in_text => {}
            b'[' | b'{' => {
                depth += 1;
                if depth > max {
                    return Err(WoopsaError::invalid_operation(format!(
                        "JsonData with more than {max} levels is not supported"
                    )));
                }
            }
            b']' | b'}' => depth = depth.saturating_sub(1),
            _ => {}
        }
    }
    Ok(())
}

/// Where a value comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Source {
    /// A field of a form is always a text, which contains the value.
    Form,
    /// A part of a `MultiRequest` is JSON itself.
    Json,
}

/// The specification: "JSON object, array or any other valid JSON construct".
fn checked(text: &str, value_type: WoopsaValueType) -> Result<WoopsaValue, WoopsaError> {
    if value_type == WoopsaValueType::JsonData && !is_json(text) {
        return Err(WoopsaError::invalid_operation(
            "The value is not valid JSON, as JsonData has to be",
        ));
    }
    WoopsaValue::new_checked(text, value_type)
}

fn is_json(text: &str) -> bool {
    serde_json::from_str::<serde::de::IgnoredAny>(text).is_ok()
}

/// Checks the arguments of a call and converts them to their declared types.
pub(super) fn bind_arguments(
    meta: &MethodMeta,
    arguments: &HashMap<String, Value>,
    source: Source,
) -> Result<HashMap<String, WoopsaValue>, WoopsaError> {
    if arguments.len() > meta.argument_infos.len() {
        return Err(WoopsaError::invalid_operation(format!(
            "Wrong argument count for method {}",
            meta.name
        )));
    }
    let mut bound = HashMap::new();
    for arg in &meta.argument_infos {
        let raw = arguments
            .get(&arg.name)
            .ok_or_else(|| {
                WoopsaError::invalid_operation(format!(
                    "Missing argument {} for method {}",
                    arg.name, meta.name
                ))
            })?
            .clone();
        let text = json_to_wire_text(&raw, arg.value_type, source);
        bound.insert(arg.name.clone(), checked(&text, arg.value_type)?);
    }
    Ok(bound)
}

pub(super) fn handle_invoke(
    root: &Arc<dyn WoopsaNode>,
    path: &str,
    arguments: &HashMap<String, Value>,
    source: Source,
) -> Result<Value, WoopsaError> {
    match resolve(root, path)? {
        Resolved::Method { node, method } => {
            let meta = node
                .method_meta(method)
                .ok_or_else(|| WoopsaError::not_found(path.to_string()))?;
            let bound = bind_arguments(&meta, arguments, source)?;
            let result = node.invoke_method(method, &bound)?;
            // void methods return no data: a bare `null`, without an envelope
            if result.value_type() == WoopsaValueType::Null {
                return Ok(Value::Null);
            }
            Ok(value_result(&result))
        }
        _ => Err(WoopsaError::invalid_operation(format!(
            "Cannot invoke a non-WoopsaMethod for path {path}"
        ))),
    }
}

/// Convert a raw JSON payload into the wire text for the given Woopsa type
/// (mirrors the C# `DeserializedJsonToWoopsaValue` semantics).
fn json_to_wire_text(value: &Value, value_type: WoopsaValueType, source: Source) -> String {
    match value {
        // Embedded, it is JSON as text, as the C# client sends it, or just a text.
        Value::String(s)
            if value_type == WoopsaValueType::JsonData && source == Source::Json && !is_json(s) =>
        {
            value.to_string()
        }
        Value::String(s) => s.clone(),
        Value::Null if value_type == WoopsaValueType::JsonData => "null".into(),
        Value::Number(_) => value.to_string(),
        Value::Bool(_) => {
            if value.as_bool().unwrap_or(false) {
                "true".into()
            } else {
                "false".into()
            }
        }
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tree() -> Arc<dyn WoopsaNode> {
        let mut root = WoopsaObject::root();
        let mut station = WoopsaObject::new("WeatherStation");
        station.add_property_const("Temperature", 24.2.into());
        root.add_item(Arc::new(station));
        Arc::new(root)
    }

    #[test]
    fn parses_requests_json() {
        let json = serde_json::json!([
            {"Id": 1, "Verb": "read", "Path": "/WeatherStation/Temperature"},
            {"Id": 2, "Verb": "meta", "Path": "/WeatherStation"},
            {"Id": 3, "Verb": "write", "Path": "/WeatherStation/Temperature", "Value": 25.5},
            {"Id": 4, "Verb": "invoke", "Path": "/SomeMethod", "Arguments": { "a": 1 }}
        ]);
        let v = WoopsaValue::from_json_value(json).unwrap();
        let requests = parse_requests(&v).unwrap();
        assert_eq!(requests.len(), 4);
        assert_eq!(requests[0].verb, "read");
        assert_eq!(requests[2].value, Some(serde_json::json!(25.5)));
        assert!(requests[3].arguments.contains_key("a"));
    }

    #[test]
    fn handles_read_meta_and_invalid_verb() {
        let root = tree();
        let requests = vec![
            MultiRequest {
                id: 1,
                verb: "read".into(),
                path: "/WeatherStation/Temperature".into(),
                value: None,
                arguments: HashMap::new(),
            },
            MultiRequest {
                id: 2,
                verb: "meta".into(),
                path: "/WeatherStation".into(),
                value: None,
                arguments: HashMap::new(),
            },
            MultiRequest {
                id: 3,
                verb: "nosuchverb".into(),
                path: "/x".into(),
                value: None,
                arguments: HashMap::new(),
            },
        ];
        let responses = handle_requests(&root, &requests);
        assert_eq!(responses[0]["Id"], 1);
        assert_eq!(responses[0]["Result"]["Value"], 24.2);
        assert_eq!(responses[1]["Result"]["Name"], "WeatherStation");
        assert_eq!(responses[2]["Result"]["Error"], true);
    }

    #[test]
    fn wire_text_conversion() {
        assert_eq!(
            json_to_wire_text(
                &serde_json::json!(25.5),
                WoopsaValueType::Real,
                Source::Json
            ),
            "25.5"
        );
        assert_eq!(
            json_to_wire_text(
                &serde_json::json!(true),
                WoopsaValueType::Logical,
                Source::Json
            ),
            "true"
        );
        assert_eq!(
            json_to_wire_text(
                &serde_json::json!("Geneva"),
                WoopsaValueType::Text,
                Source::Json
            ),
            "Geneva"
        );
        assert_eq!(
            json_to_wire_text(
                &serde_json::Value::Null,
                WoopsaValueType::Null,
                Source::Json
            ),
            ""
        );
    }
}
