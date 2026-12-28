//! WOOPSA async client (reqwest-based, feature `client`).
//!
//! Mirrors the C# `WoopsaClient`/`WoopsaClientProtocol`: URL-based, four verbs
//! plus subscription channel handling and a multi-request builder.

use std::collections::HashMap;
use std::time::Duration;

use base64::Engine as _;
use reqwest::header::{AUTHORIZATION, HeaderValue};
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
    /// Marked sensitive, so `Debug` does not print it.
    authorization: Option<HeaderValue>,
    root_certificates: Vec<reqwest::Certificate>,
}

/// Bound for establishing a connection, so an unreachable host is noticed.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

fn http_client(roots: &[reqwest::Certificate]) -> Result<reqwest::Client, WoopsaError> {
    let mut builder = reqwest::Client::builder()
        .tls_backend_rustls()
        .connect_timeout(CONNECT_TIMEOUT);
    if !roots.is_empty() {
        builder = builder.tls_certs_only(roots.iter().cloned());
    }
    builder
        .build()
        .map_err(|e| WoopsaError::other(format!("Cannot build HTTP client: {}", describe(&e))))
}

/// The error with its causes; reqwest itself hides e.g. why TLS failed.
fn describe(error: &reqwest::Error) -> String {
    let mut text = error.to_string();
    let mut source = std::error::Error::source(error);
    while let Some(cause) = source {
        text = format!("{text}: {cause}");
        source = cause.source();
    }
    text
}

fn connection_error(error: reqwest::Error) -> WoopsaError {
    WoopsaError::connection(describe(&error))
}

impl WoopsaClient {
    /// New client for `base_url` (trailing slash tolerated, like the C# client).
    pub fn new(base_url: impl Into<String>) -> Result<Self, WoopsaError> {
        let base = base_url.into();
        let base = base.trim_end_matches('/').to_string();
        Ok(WoopsaClient {
            http: http_client(&[])?,
            base,
            request_timeout: None,
            authorization: None,
            root_certificates: Vec::new(),
        })
    }

    /// Send HTTP Basic credentials with every request. Use an `https` URL:
    /// over plain HTTP anyone on the network can read them.
    pub fn with_credentials(mut self, username: &str, password: &str) -> Result<Self, WoopsaError> {
        if username.contains(':') {
            return Err(WoopsaError::invalid_operation(
                "A user name must not contain a colon",
            ));
        }
        let encoded =
            base64::engine::general_purpose::STANDARD.encode(format!("{username}:{password}"));
        let mut header = HeaderValue::from_str(&format!("Basic {encoded}"))
            .expect("base64 is a valid header value");
        header.set_sensitive(true);
        self.authorization = Some(header);
        Ok(self)
    }

    /// Trust only the certificates in `pem` (and those added before) instead of
    /// the ones of the operating system: a private CA, or the self-signed
    /// certificate of a server. Host name and validity are still checked.
    pub fn with_root_certificate(mut self, pem: &[u8]) -> Result<Self, WoopsaError> {
        let roots = reqwest::Certificate::from_pem_bundle(pem).map_err(|e| {
            WoopsaError::invalid_operation(format!("Certificate: {}", describe(&e)))
        })?;
        if roots.is_empty() {
            return Err(WoopsaError::invalid_operation("No certificate in PEM data"));
        }
        self.root_certificates.extend(roots);
        self.http = http_client(&self.root_certificates)?;
        Ok(self)
    }

    /// Bound every request to `timeout`. Strongly recommended against
    /// third-party servers: some reference implementations hold
    /// `WaitNotification` long-polls indefinitely when idle. For subscriptions
    /// it must exceed the time the server waits for notifications (5 s by
    /// default), or idle periods look like a broken connection.
    #[must_use]
    pub fn with_request_timeout(mut self, timeout: std::time::Duration) -> Self {
        self.request_timeout = Some(timeout);
        self
    }

    /// `{base}/{verb}/{path}`; names are percent-encoded, so `path` must not be.
    fn url(&self, verb: &str, path: &str) -> Result<String, WoopsaError> {
        let invalid = || WoopsaError::other(format!("Invalid server URL: {}", self.base));
        let mut url = reqwest::Url::parse(&self.base).map_err(|_| invalid())?;
        url.path_segments_mut()
            .map_err(|()| invalid())?
            .pop_if_empty()
            .push(verb)
            .extend(crate::path::path_segments(path));
        Ok(url.into())
    }

    fn request(&self, method: reqwest::Method, url: &str) -> reqwest::RequestBuilder {
        let mut builder = self.http.request(method, url);
        if let Some(authorization) = &self.authorization {
            builder = builder.header(AUTHORIZATION, authorization.clone());
        }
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
        let is_root = path.trim_matches('/').is_empty();
        match self.get_json(&self.url("meta", path)?).await {
            Ok(json) => Ok(json),
            Err(WoopsaError::Other(_) | WoopsaError::NotFound(_)) if is_root => {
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
        let url = self.url("read", path)?;
        self.get_json(&url).await
    }

    /// `POST {base}/write/{path}` — write, returns the applied value.
    pub async fn write(&self, path: &str, value: &WoopsaValue) -> Result<WoopsaValue, WoopsaError> {
        let url = self.url("write", path)?;
        let form = [("value", value.as_text())];
        let response = self
            .request(reqwest::Method::POST, &url)
            .form(&form)
            .send()
            .await
            .map_err(connection_error)?;
        let json = Self::deserialize_response(response).await?;
        parse_value_envelope(&json)
    }

    /// `POST {base}/invoke/{path}` — invoke with named arguments.
    pub async fn invoke(
        &self,
        path: &str,
        arguments: &HashMap<String, WoopsaValue>,
    ) -> Result<WoopsaValue, WoopsaError> {
        let url = self.url("invoke", path)?;
        let form: Vec<(String, String)> = arguments
            .iter()
            .map(|(k, v)| (k.clone(), v.as_text().to_string()))
            .collect();
        let response = self
            .request(reqwest::Method::POST, &url)
            .form(&form)
            .send()
            .await
            .map_err(connection_error)?;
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
            .map_err(connection_error)?;
        Self::deserialize_response(response).await
    }

    async fn deserialize_response(response: reqwest::Response) -> Result<Value, WoopsaError> {
        let status = response.status();
        let text = response.text().await.map_err(connection_error)?;
        if status == reqwest::StatusCode::UNAUTHORIZED {
            return Err(WoopsaError::unauthorized(
                "The server rejected the credentials, or requires some",
            ));
        }
        // Void methods return no data; some servers send an empty body for that.
        if status.is_success() && text.trim().is_empty() {
            return Ok(Value::Null);
        }
        let json: Value = match serde_json::from_str(&text) {
            Ok(json) => json,
            Err(e) if status.is_success() => {
                return Err(WoopsaError::other(format!("Invalid JSON response: {e}")));
            }
            // Not from a Woopsa server: a proxy, or an unknown route.
            Err(_) => {
                let message = format!("HTTP {status}");
                return Err(match status.as_u16() {
                    400 => WoopsaError::invalid_operation(message),
                    404 => WoopsaError::not_found(message),
                    502..=504 => WoopsaError::connection(message),
                    _ => WoopsaError::other(message),
                });
            }
        };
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

/// Default monitor interval of the JavaScript reference client (20 ms).
pub const DEFAULT_MONITOR_INTERVAL: Duration = Duration::from_millis(20);
/// Default publish interval of the JavaScript reference client (50 ms).
pub const DEFAULT_PUBLISH_INTERVAL: Duration = Duration::from_millis(50);
/// How long [`SubscriptionChannel::wait_notifications`] tries to reconnect.
pub const DEFAULT_RECONNECT_TIMEOUT: Duration = Duration::from_secs(60);

/// Bound for one `WaitNotification` request without a request timeout, so a
/// silently broken connection is noticed. Servers answer after 5 s by default.
const WAIT_TIMEOUT: Duration = Duration::from_secs(60);
const MIN_RECONNECT_DELAY: Duration = Duration::from_millis(100);
const MAX_RECONNECT_DELAY: Duration = Duration::from_secs(5);

/// A subscription as the user requested it.
#[derive(Debug, Clone)]
struct Registration {
    /// Id given to the user; stays the same when the channel is restored.
    id: i64,
    /// Id on the server.
    server_id: i64,
    property_path: String,
    monitor_interval: Duration,
    publish_interval: Duration,
}

/// Client side of a subscription channel.
///
/// The channel survives interrupted connections and server restarts: see
/// [`wait_notifications`](Self::wait_notifications).
#[derive(Debug)]
pub struct SubscriptionChannel {
    client: WoopsaClient,
    queue_size: i64,
    reconnect_timeout: Duration,
    channel_id: i64,
    last_notification_id: i64,
    registrations: Vec<Registration>,
    next_id: i64,
    /// Loss that `wait_notifications` still has to report.
    unreported_loss: Option<String>,
}

fn integer(value: i64) -> WoopsaValue {
    WoopsaValue::new_unchecked(value.to_string(), WoopsaValueType::Integer)
}

fn time_span(value: Duration) -> WoopsaValue {
    WoopsaValue::new_unchecked(value.as_secs_f64().to_string(), WoopsaValueType::TimeSpan)
}

impl SubscriptionChannel {
    /// Create a subscription channel on the server (`CreateSubscriptionChannel`).
    pub async fn create(client: &WoopsaClient, queue_size: i64) -> Result<Self, WoopsaError> {
        let mut client = client.clone();
        client.request_timeout.get_or_insert(WAIT_TIMEOUT);
        let channel_id = Self::open(&client, queue_size).await?;
        Ok(SubscriptionChannel {
            client,
            queue_size,
            reconnect_timeout: DEFAULT_RECONNECT_TIMEOUT,
            channel_id,
            last_notification_id: 0,
            registrations: Vec::new(),
            next_id: 1,
            unreported_loss: None,
        })
    }

    /// Change how long [`wait_notifications`](Self::wait_notifications) tries
    /// to reach the server again; zero reports the first failure.
    #[must_use]
    pub fn with_reconnect_timeout(mut self, timeout: Duration) -> Self {
        self.reconnect_timeout = timeout;
        self
    }

    async fn open(client: &WoopsaClient, queue_size: i64) -> Result<i64, WoopsaError> {
        let args = HashMap::from([("NotificationQueueSize".to_string(), integer(queue_size))]);
        client
            .invoke("/SubscriptionService/CreateSubscriptionChannel", &args)
            .await?
            .as_i64()
    }

    async fn subscribe(
        client: &WoopsaClient,
        channel_id: i64,
        registration: &Registration,
    ) -> Result<i64, WoopsaError> {
        let link = WoopsaValue::new_unchecked(
            registration.property_path.as_str(),
            WoopsaValueType::WoopsaLink,
        );
        let args = HashMap::from([
            ("SubscriptionChannel".to_string(), integer(channel_id)),
            ("PropertyLink".to_string(), link),
            (
                "MonitorInterval".to_string(),
                time_span(registration.monitor_interval),
            ),
            (
                "PublishInterval".to_string(),
                time_span(registration.publish_interval),
            ),
        ]);
        client
            .invoke("/SubscriptionService/RegisterSubscription", &args)
            .await?
            .as_i64()
    }

    /// Register a property subscription (`RegisterSubscription`). The returned
    /// id is the `SubscriptionId` of its notifications.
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
        let mut registration = Registration {
            id: self.next_id,
            server_id: 0,
            property_path: property_path.to_string(),
            monitor_interval,
            publish_interval,
        };
        let mut result = Self::subscribe(&self.client, self.channel_id, &registration).await;
        if matches!(result, Err(WoopsaError::InvalidSubscriptionChannel(_))) {
            self.restore().await?;
            result = Self::subscribe(&self.client, self.channel_id, &registration).await;
        }
        registration.server_id = result?;
        self.next_id += 1;
        self.registrations.push(registration);
        Ok(self.next_id - 1)
    }

    /// End a subscription (`UnregisterSubscription`); returns whether `id` was
    /// registered. No further notifications of it are returned.
    pub async fn unregister(&mut self, id: i64) -> Result<bool, WoopsaError> {
        let Some(index) = self.registrations.iter().position(|r| r.id == id) else {
            return Ok(false);
        };
        let args = HashMap::from([
            ("SubscriptionChannel".to_string(), integer(self.channel_id)),
            (
                "SubscriptionId".to_string(),
                integer(self.registrations[index].server_id),
            ),
        ]);
        let result = self
            .client
            .invoke("/SubscriptionService/UnregisterSubscription", &args)
            .await;
        // Without its channel the subscription is gone as well.
        if !matches!(result, Err(WoopsaError::InvalidSubscriptionChannel(_))) {
            result?;
        }
        self.registrations.remove(index);
        Ok(true)
    }

    /// Wait for notifications (`WaitNotification`). Returns an empty list when
    /// the server has none within its waiting time.
    ///
    /// The next call acknowledges what this one returned. If a connection
    /// breaks, the call reconnects, with growing pauses, for up to
    /// [`DEFAULT_RECONNECT_TIMEOUT`]; notifications that were not acknowledged
    /// are delivered again, so nothing is lost. After an error you can call it
    /// again to keep trying.
    ///
    /// [`WoopsaError::NotificationsLost`] is returned once when notifications
    /// may be missing: the queue overflowed, or the server no longer knew the
    /// channel, e.g. after a restart. In that case the channel and its
    /// subscriptions have been restored. The next call resumes, starting with
    /// the current values after a restart.
    pub async fn wait_notifications(&mut self) -> Result<Vec<Value>, WoopsaError> {
        let mut deadline = None;
        let mut delay = MIN_RECONNECT_DELAY;
        loop {
            if let Some(loss) = self.unreported_loss.take() {
                return Err(WoopsaError::notifications_lost(loss));
            }
            let error = match self.poll().await {
                Err(WoopsaError::InvalidSubscriptionChannel(_)) => match self.restore().await {
                    Ok(()) => continue,
                    Err(error) => error,
                },
                Err(error) => error,
                Ok(batch) => return Ok(batch),
            };
            let now = tokio::time::Instant::now();
            let deadline = *deadline.get_or_insert(now + self.reconnect_timeout);
            if !matches!(error, WoopsaError::Connection(_)) || now + delay > deadline {
                return Err(error);
            }
            tokio::time::sleep(delay).await;
            delay = (delay * 2).min(MAX_RECONNECT_DELAY);
        }
    }

    async fn poll(&mut self) -> Result<Vec<Value>, WoopsaError> {
        let args = HashMap::from([
            ("SubscriptionChannel".to_string(), integer(self.channel_id)),
            (
                "LastNotificationId".to_string(),
                integer(self.last_notification_id),
            ),
        ]);
        let result = self
            .client
            .invoke("/SubscriptionService/WaitNotification", &args)
            .await;
        if matches!(result, Err(WoopsaError::NotificationsLost(_))) {
            self.last_notification_id = 0;
        }
        let Value::Array(mut batch) = result?.as_json()? else {
            return Err(WoopsaError::other(
                "WaitNotification did not return an array",
            ));
        };
        // Notifications arrive in order; ids wrap around, so no max() here.
        if let Some(last) = batch.last().and_then(|n| n["Id"].as_i64()) {
            self.last_notification_id = last;
        }
        // Drops what was still queued for an ended subscription.
        batch.retain_mut(|notification| {
            let server_id = notification["SubscriptionId"].as_i64();
            let registration = self
                .registrations
                .iter()
                .find(|r| Some(r.server_id) == server_id);
            if let Some(registration) = registration {
                notification["SubscriptionId"] = registration.id.into();
            }
            registration.is_some()
        });
        Ok(batch)
    }

    /// Opens a new channel with all subscriptions. Changes `self` only after
    /// everything succeeded, so a failed or cancelled attempt can be repeated.
    async fn restore(&mut self) -> Result<(), WoopsaError> {
        let channel_id = Self::open(&self.client, self.queue_size).await?;
        let mut loss = String::from("The server did not know the channel; it was opened again");
        let mut restored = Vec::with_capacity(self.registrations.len());
        for registration in &self.registrations {
            match Self::subscribe(&self.client, channel_id, registration).await {
                Ok(server_id) => restored.push(Registration {
                    server_id,
                    ..registration.clone()
                }),
                // The property itself is gone or no longer readable.
                Err(e @ (WoopsaError::NotFound(_) | WoopsaError::InvalidOperation(_))) => {
                    loss.push_str(&format!(
                        "; subscription {} to {} ended: {e}",
                        registration.id, registration.property_path
                    ));
                }
                Err(e) => return Err(e),
            }
        }
        self.channel_id = channel_id;
        self.last_notification_id = 0;
        self.registrations = restored;
        self.unreported_loss = Some(loss);
        Ok(())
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
