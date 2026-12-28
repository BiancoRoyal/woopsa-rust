//! WOOPSA async client (reqwest-based, feature `client`).
//!
//! Mirrors the C# `WoopsaClient`/`WoopsaClientProtocol`: URL-based, four verbs
//! plus subscription channel handling and a multi-request builder.

use std::collections::HashMap;
use std::time::Duration;

use serde_json::Value;

use crate::error::WoopsaError;
use crate::value::{WoopsaValue, WoopsaValueType};

/// A WOOPSA client bound to a server URL (including the route prefix,
/// e.g. `http://localhost:8080/woopsa`).
#[derive(Debug, Clone)]
pub struct WoopsaClient {
    http: reqwest::Client,
    /// Base URL without trailing slash, e.g. `http://host:8080/woopsa`.
    base: String,
    /// Upper bound for a single request. `None` = no client-side bound
    /// (server-side long-polling governs). The CTT and other strict users
    /// set this to guard against servers that never answer.
    request_timeout: Option<std::time::Duration>,
    /// Basic-auth credentials: pre-encoded `Basic <base64(user:pass)>`, sent
    /// with every request like the C# client's `NetworkCredential`.
    authorization: Option<String>,
}

impl WoopsaClient {
    /// New client for `base_url` (trailing slash tolerated, like the C# client).
    pub fn new(base_url: impl Into<String>) -> Result<Self, WoopsaError> {
        let base = base_url.into();
        let base = base.trim_end_matches('/').to_string();
        let http = reqwest::Client::builder()
            .build()
            .map_err(|e| WoopsaError::other(format!("Cannot build HTTP client: {e}")))?;
        Ok(WoopsaClient {
            http,
            base,
            request_timeout: None,
            authorization: None,
        })
    }

    /// Attach HTTP Basic credentials (sent with every request).
    /// Mirrors `WoopsaClient.Username`/`.Password` of the C# reference.
    pub fn with_credentials(
        mut self,
        username: impl AsRef<str>,
        password: impl AsRef<str>,
    ) -> Result<Self, WoopsaError> {
        use base64::Engine as _;
        let raw = format!("{}:{}", username.as_ref(), password.as_ref());
        self.authorization = Some(format!(
            "Basic {}",
            base64::engine::general_purpose::STANDARD.encode(raw)
        ));
        Ok(self)
    }

    /// Bound every request to `timeout`. Strongly recommended against
    /// third-party servers: some reference implementations hold
    /// `WaitNotification` long-polls indefinitely when idle.
    #[must_use]
    pub fn with_request_timeout(mut self, timeout: std::time::Duration) -> Self {
        self.request_timeout = Some(timeout);
        self
    }

    /// Replace the underlying HTTP transport. Intended for tests and tools
    /// that need a custom TLS configuration (e.g. trusting a self-signed
    /// certificate); ordinary callers never need this.
    #[must_use]
    pub fn replace_http(mut self, http: reqwest::Client) -> Self {
        self.http = http;
        self
    }

    fn request(&self, method: reqwest::Method, url: &str) -> reqwest::RequestBuilder {
        let builder = self.http.request(method, url);
        let builder = match &self.authorization {
            Some(header) => builder.header(reqwest::header::AUTHORIZATION, header),
            None => builder,
        };
        match self.request_timeout {
            Some(t) => builder.timeout(t),
            None => builder,
        }
    }

    /// `GET {base}/meta/{path}` — object metadata.
    pub async fn meta(&self, path: &str) -> Result<Value, WoopsaError> {
        // Reference servers differ on the root meta URL: the C# server serves
        // `/meta` (and `/meta/`), the JavaScript reference only `/meta/`.
        // Try the canonical URL first, fall back to the trailing-slash variant.
        let trimmed = path.trim_matches('/');
        let url = if trimmed.is_empty() {
            format!("{}/meta", self.base)
        } else {
            format!("{}/meta/{trimmed}", self.base)
        };
        match self.get_json(&url).await {
            Ok(json) => Ok(json),
            Err(WoopsaError::Other(_)) if trimmed.is_empty() => {
                self.get_json(&format!("{}/meta/", self.base)).await
            }
            Err(e) => Err(e),
        }
    }

    /// `GET {base}/read/{path}` — property value.
    pub async fn read(&self, path: &str) -> Result<WoopsaValue, WoopsaError> {
        let json = self.read_raw(path).await?;
        parse_value_envelope(&json)
    }

    async fn read_raw(&self, path: &str) -> Result<Value, WoopsaError> {
        let url = format!("{}/read/{}", self.base, path.trim_start_matches('/'));
        self.get_json(&url).await
    }

    /// `POST {base}/write/{path}` — write, returns the applied value.
    pub async fn write(&self, path: &str, value: &WoopsaValue) -> Result<WoopsaValue, WoopsaError> {
        let url = format!("{}/write/{}", self.base, path.trim_start_matches('/'));
        let form = [("value", value.as_text())];
        let response = self
            .request(reqwest::Method::POST, &url)
            .form(&form)
            .send()
            .await
            .map_err(|e| WoopsaError::other(format!("HTTP request failed: {e}")))?;
        let json = Self::deserialize_response(response).await?;
        parse_value_envelope(&json)
    }

    /// `POST {base}/invoke/{path}` — invoke with named arguments.
    pub async fn invoke(
        &self,
        path: &str,
        arguments: &HashMap<String, WoopsaValue>,
    ) -> Result<WoopsaValue, WoopsaError> {
        let url = format!("{}/invoke/{}", self.base, path.trim_start_matches('/'));
        let form: Vec<(String, String)> = arguments
            .iter()
            .map(|(k, v)| (k.clone(), v.as_text().to_string()))
            .collect();
        let response = self
            .request(reqwest::Method::POST, &url)
            .form(&form)
            .send()
            .await
            .map_err(|e| WoopsaError::other(format!("HTTP request failed: {e}")))?;
        let json = Self::deserialize_response(response).await?;
        if json.is_null() {
            return Ok(WoopsaValue::null());
        }
        parse_value_envelope(&json)
    }

    /// Execute the multi-request batch and return the embedded results.
    pub async fn multi_request(&self, requests: Value) -> Result<Vec<Value>, WoopsaError> {
        let requests_text = serde_json::to_string(&requests)
            .map_err(|e| WoopsaError::other(format!("Cannot serialize requests: {e}")))?;
        let mut arguments = HashMap::new();
        arguments.insert(
            "Requests".to_string(),
            WoopsaValue::new_unchecked(requests_text, WoopsaValueType::JsonData),
        );
        let result = self.invoke("/MultiRequest", &arguments).await?;
        result
            .as_json()?
            .as_array()
            .cloned()
            .ok_or_else(|| WoopsaError::other("MultiRequest result is not an array"))
    }

    async fn get_json(&self, url: &str) -> Result<Value, WoopsaError> {
        let response = self
            .request(reqwest::Method::GET, url)
            .send()
            .await
            .map_err(|e| WoopsaError::other(format!("HTTP request failed: {e}")))?;
        Self::deserialize_response(response).await
    }

    async fn deserialize_response(response: reqwest::Response) -> Result<Value, WoopsaError> {
        let status = response.status();
        let text = response
            .text()
            .await
            .map_err(|e| WoopsaError::other(format!("Cannot read response body: {e}")))?;
        let json: Value = serde_json::from_str(&text)
            .map_err(|e| WoopsaError::other(format!("Invalid JSON response: {e}")))?;
        if !status.is_success() {
            // Error envelope: {"Error":true,"Message":…,"Type":…}
            let message = json
                .get("Message")
                .and_then(Value::as_str)
                .unwrap_or("Unknown server error");
            let type_name = json
                .get("Type")
                .and_then(Value::as_str)
                .unwrap_or("WoopsaException");
            return Err(error_from_wire(type_name, message, status.as_u16()));
        }
        Ok(json)
    }
}

/// Map a wire error (`{"Error":true,"Message":…,"Type":…}` + HTTP status) to a
/// typed [`WoopsaError`], mirroring the C# `DeserializeError` semantics.
fn error_from_wire(type_name: &str, message: &str, http_status: u16) -> WoopsaError {
    match crate::error::WoopsaErrorType::from_wire_name(type_name) {
        Ok(kind) => match kind {
            crate::error::WoopsaErrorType::NotFound => WoopsaError::NotFound(message.into()),
            crate::error::WoopsaErrorType::InvalidOperationException => {
                WoopsaError::InvalidOperation(message.into())
            }
            crate::error::WoopsaErrorType::NotificationsLost => {
                WoopsaError::NotificationsLost(message.into())
            }
            crate::error::WoopsaErrorType::InvalidSubscriptionChannel => {
                WoopsaError::InvalidSubscriptionChannel(message.into())
            }
            crate::error::WoopsaErrorType::Exception => WoopsaError::Other(message.into()),
        },
        // unknown type name: fall back to the HTTP status mapping
        Err(_) => match http_status {
            404 => WoopsaError::NotFound(message.into()),
            400 => WoopsaError::InvalidOperation(message.into()),
            _ => WoopsaError::Other(format!("{type_name}: {message}")),
        },
    }
}

/// Parse a `{"Value":…,"Type":"…"}` envelope into a [`WoopsaValue`]
/// (client-side counterpart of the server's value_result).
pub fn parse_value_envelope(json: &Value) -> Result<WoopsaValue, WoopsaError> {
    if json.get("Error").and_then(Value::as_bool).unwrap_or(false) {
        let message = json
            .get("Message")
            .and_then(Value::as_str)
            .unwrap_or("Unknown server error");
        let type_name = json
            .get("Type")
            .and_then(Value::as_str)
            .unwrap_or("WoopsaException");
        return Err(error_from_wire(type_name, message, 500));
    }

    let value_type = WoopsaValueType::from_wire_name(
        json.get("Type")
            .and_then(Value::as_str)
            .ok_or_else(|| WoopsaError::other("Missing Type in value envelope"))?,
    )?;

    let wire = json
        .get("Value")
        .ok_or_else(|| WoopsaError::other("Missing Value in value envelope"))?;

    let as_text = match (&value_type, wire) {
        (WoopsaValueType::Null, _) => String::new(),
        (_, Value::String(s)) => s.clone(),
        (_, Value::Number(n)) => n.to_string(),
        (_, Value::Bool(b)) => {
            if *b {
                "true".to_string()
            } else {
                "false".to_string()
            }
        }
        (_, Value::Null) => String::new(),
        (_, other) => other.to_string(),
    };

    let mut value = WoopsaValue::new_unchecked(as_text, value_type);
    if let Some(ts) = json.get("TimeStamp").and_then(Value::as_str) {
        let dt = chrono::DateTime::parse_from_rfc3339(ts)
            .map_err(|e| WoopsaError::other(format!("Invalid TimeStamp: {e}")))?;
        value = value.with_timestamp(dt.with_timezone(&chrono::Utc));
    }
    Ok(value)
}

/// Subscription channel handle (client side of the SubscriptionService).
#[derive(Debug)]
pub struct SubscriptionChannel {
    client: WoopsaClient,
    channel_id: i64,
    last_notification_id: i64,
}

/// Default monitor interval of the JavaScript reference client (20 ms).
pub const DEFAULT_MONITOR_INTERVAL: Duration = Duration::from_millis(20);
/// Default publish interval of the JavaScript reference client (50 ms).
pub const DEFAULT_PUBLISH_INTERVAL: Duration = Duration::from_millis(50);

impl SubscriptionChannel {
    /// Create a subscription channel on the server (`CreateSubscriptionChannel`).
    pub async fn create(client: &WoopsaClient, queue_size: i64) -> Result<Self, WoopsaError> {
        let mut args = HashMap::new();
        args.insert(
            "NotificationQueueSize".to_string(),
            WoopsaValue::new_unchecked(queue_size.to_string(), WoopsaValueType::Integer),
        );
        let result = client
            .invoke("/SubscriptionService/CreateSubscriptionChannel", &args)
            .await?;
        Ok(SubscriptionChannel {
            client: client.clone(),
            channel_id: result.as_i64()?,
            last_notification_id: 0,
        })
    }

    /// Register a property subscription (`RegisterSubscription`).
    ///
    /// Interval semantics follow the specification: `monitor_interval` is how
    /// often the value is checked, `publish_interval` the minimum spacing
    /// between notifications. [`DEFAULT_MONITOR_INTERVAL`] and
    /// [`DEFAULT_PUBLISH_INTERVAL`] mirror the JavaScript reference client.
    pub async fn register(
        &mut self,
        property_path: &str,
        monitor_interval: Duration,
        publish_interval: Duration,
    ) -> Result<i64, WoopsaError> {
        let mut args = HashMap::new();
        args.insert(
            "SubscriptionChannel".to_string(),
            WoopsaValue::new_unchecked(self.channel_id.to_string(), WoopsaValueType::Integer),
        );
        args.insert(
            "PropertyLink".to_string(),
            WoopsaValue::new_unchecked(property_path, WoopsaValueType::WoopsaLink),
        );
        args.insert(
            "MonitorInterval".to_string(),
            WoopsaValue::new_unchecked(
                monitor_interval.as_secs_f64().to_string(),
                WoopsaValueType::TimeSpan,
            ),
        );
        args.insert(
            "PublishInterval".to_string(),
            WoopsaValue::new_unchecked(
                publish_interval.as_secs_f64().to_string(),
                WoopsaValueType::TimeSpan,
            ),
        );
        let result = self
            .client
            .invoke("/SubscriptionService/RegisterSubscription", &args)
            .await?;
        result.as_i64()
    }

    /// Long-poll for notifications (`WaitNotification`); tracks the last
    /// received notification id automatically.
    pub async fn wait_notifications(&mut self) -> Result<Vec<Value>, WoopsaError> {
        let mut args = HashMap::new();
        args.insert(
            "SubscriptionChannel".to_string(),
            WoopsaValue::new_unchecked(self.channel_id.to_string(), WoopsaValueType::Integer),
        );
        args.insert(
            "LastNotificationId".to_string(),
            WoopsaValue::new_unchecked(
                self.last_notification_id.to_string(),
                WoopsaValueType::Integer,
            ),
        );
        let result = self
            .client
            .invoke("/SubscriptionService/WaitNotification", &args)
            .await?;
        let json = result.as_json()?;
        let batch = json
            .as_array()
            .cloned()
            .ok_or_else(|| WoopsaError::other("WaitNotification did not return an array"))?;
        if let Some(last) = batch
            .iter()
            .map(|n| n.get("Id").and_then(Value::as_i64).unwrap_or(0))
            .max()
        {
            self.last_notification_id = self.last_notification_id.max(last);
        }
        Ok(batch)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_value_envelopes() {
        let v = parse_value_envelope(&serde_json::json!({"Value": 24.2, "Type": "Real"})).unwrap();
        assert_eq!(v.as_text(), "24.2");
        assert_eq!(v.value_type(), WoopsaValueType::Real);

        let v =
            parse_value_envelope(&serde_json::json!({"Value": "Geneva", "Type": "Text"})).unwrap();
        assert_eq!(v.as_text(), "Geneva");

        let v =
            parse_value_envelope(&serde_json::json!({"Value": true, "Type": "Logical"})).unwrap();
        assert!(v.as_logical().unwrap());

        let v = parse_value_envelope(&serde_json::json!({"Value": "", "Type": "Null"})).unwrap();
        assert_eq!(v.value_type(), WoopsaValueType::Null);
    }

    #[test]
    fn parses_error_envelope() {
        // typed: known wire names map to their WoopsaError variant
        let err = parse_value_envelope(&serde_json::json!({
            "Error": true, "Message": "nope", "Type": "WoopsaNotFoundException"
        }))
        .unwrap_err();
        assert!(matches!(err, WoopsaError::NotFound(_)));
        assert_eq!(err.to_string(), "Woopsa element not found: nope");

        let err = parse_value_envelope(&serde_json::json!({
            "Error": true, "Message": "nope", "Type": "WoopsaInvalidOperationException"
        }))
        .unwrap_err();
        assert!(matches!(err, WoopsaError::InvalidOperation(_)));

        let err = parse_value_envelope(&serde_json::json!({
            "Error": true, "Message": "chan gone", "Type": "WoopsaInvalidSubscriptionChannelException"
        }))
        .unwrap_err();
        assert!(matches!(err, WoopsaError::InvalidSubscriptionChannel(_)));

        // unknown type name falls back to the HTTP status mapping
        let err = error_from_wire("SomeVendorError", "boom", 404);
        assert!(matches!(err, WoopsaError::NotFound(_)));
        let err = error_from_wire("SomeVendorError", "boom", 500);
        assert!(err.to_string().contains("SomeVendorError"));
    }
}
