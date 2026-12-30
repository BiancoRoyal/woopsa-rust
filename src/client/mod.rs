//! WOOPSA async client (reqwest-based, feature `client`).
//!
//! Mirrors the C# `WoopsaClient`/`WoopsaClientProtocol`: URL-based, four verbs
//! plus subscription channel handling and a multi-request builder.

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use base64::Engine as _;
use reqwest::header::{AUTHORIZATION, CONTENT_TYPE, HeaderValue};
use serde_json::Value;

use crate::error::WoopsaError;
use crate::value::{WoopsaValue, WoopsaValueType, parse_date_time};

/// A WOOPSA client bound to a server URL (including the route prefix,
/// e.g. `http://localhost:8080/woopsa`).
#[derive(Debug, Clone)]
pub struct WoopsaClient {
    http: reqwest::Client,
    /// Base URL without trailing slash, e.g. `http://host:8080/woopsa`.
    base: String,
    /// Upper bound for a single request.
    request_timeout: Duration,
    max_response_size: usize,
    /// Marked sensitive, so `Debug` does not print it.
    authorization: Option<HeaderValue>,
    root_certificates: Vec<reqwest::Certificate>,
    use_proxy: bool,
}

/// Default time for a request, see [`WoopsaClient::with_request_timeout`].
pub const DEFAULT_REQUEST_TIMEOUT: Duration = Duration::from_secs(60);
/// Default for [`WoopsaClient::with_max_response_size`]: 64 MiB.
pub const DEFAULT_MAX_RESPONSE_SIZE: usize = 64 * 1024 * 1024;

/// Bound for establishing a connection, so an unreachable host is noticed.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// Start of the error when the server is there, but does not answer in time.
const NO_ANSWER: &str = "No answer in time";

/// Start of the error for a response above the limit.
const TOO_LARGE: &str = "The response is larger than";

/// Start of the error for a response that the JSON parser gives up.
const TOO_NESTED: &str = "The response has too many levels";

/// Longest text of an error from the server.
const MAX_ERROR_LENGTH: usize = 1000;

/// More subscriptions that nobody requested are not ended one by one.
const MAX_ORPHANS: usize = 1000;

/// Bytes of an answer that are evaluated at once, which takes about 1 ms.
const MAX_INLINE: usize = 64 * 1024;

/// A server that has nothing to tell is not asked again faster than this.
const MIN_WAIT: Duration = Duration::from_millis(100);

/// Shorter than the time after which servers close idle connections, so that
/// no request is sent on a connection that is just being closed.
const POOL_IDLE_TIMEOUT: Duration = Duration::from_secs(15);

fn http_client(
    roots: &[reqwest::Certificate],
    use_proxy: bool,
) -> Result<reqwest::Client, WoopsaError> {
    let mut builder = reqwest::Client::builder()
        .tls_backend_rustls()
        .connect_timeout(CONNECT_TIMEOUT)
        .pool_idle_timeout(POOL_IDLE_TIMEOUT)
        // A redirect could lead from HTTPS to HTTP and turns a write into a read.
        .redirect(reqwest::redirect::Policy::none());
    if !use_proxy {
        builder = builder.no_proxy();
    }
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
    if error.is_timeout() && !error.is_connect() {
        return WoopsaError::connection(format!("{NO_ANSWER}: {}", describe(&error)));
    }
    WoopsaError::connection(describe(&error))
}

impl WoopsaClient {
    /// New client for `base_url` (trailing slash tolerated, like the C# client).
    pub fn new(base_url: impl Into<String>) -> Result<Self, WoopsaError> {
        let base = base_url.into();
        let base = base.trim_end_matches('/').to_string();
        // Neither error repeats the URL: it may contain a password.
        let url = reqwest::Url::parse(&base)
            .map_err(|e| WoopsaError::invalid_operation(format!("Invalid server URL: {e}")))?;
        if !matches!(url.scheme(), "http" | "https") {
            return Err(WoopsaError::invalid_operation(
                "The server URL must start with http:// or https://",
            ));
        }
        if !url.username().is_empty() || url.password().is_some() {
            return Err(WoopsaError::invalid_operation(
                "Use with_credentials instead of credentials in the server URL",
            ));
        }
        Ok(WoopsaClient {
            http: http_client(&[], true)?,
            base,
            request_timeout: DEFAULT_REQUEST_TIMEOUT,
            max_response_size: DEFAULT_MAX_RESPONSE_SIZE,
            authorization: None,
            root_certificates: Vec::new(),
            use_proxy: true,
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
        self.http = http_client(&self.root_certificates, self.use_proxy)?;
        Ok(self)
    }

    /// Connect to the server directly, even if the environment (`HTTP_PROXY`
    /// and others) or the operating system names a proxy. Over plain HTTP a
    /// proxy sees the commands and the credentials.
    pub fn without_proxy(mut self) -> Result<Self, WoopsaError> {
        self.use_proxy = false;
        self.http = http_client(&self.root_certificates, false)?;
        Ok(self)
    }

    /// Bound every request to `timeout` instead of [`DEFAULT_REQUEST_TIMEOUT`].
    /// For subscriptions it must exceed the time the server waits for
    /// notifications (5 s by default), or idle periods look like a broken
    /// connection. `Duration::MAX` waits forever.
    #[must_use]
    pub fn with_request_timeout(mut self, timeout: std::time::Duration) -> Self {
        self.request_timeout = timeout;
        self
    }

    /// Reject responses with more than `bytes` instead of
    /// [`DEFAULT_MAX_RESPONSE_SIZE`].
    #[must_use]
    pub fn with_max_response_size(mut self, bytes: usize) -> Self {
        self.max_response_size = bytes;
        self
    }

    /// `{base}/{verb}/{path}`; names are percent-encoded, so `path` must not be.
    fn url(&self, verb: &str, path: &str) -> Result<String, WoopsaError> {
        let invalid = || WoopsaError::other("Invalid server URL");
        let segments = crate::path::path_segments(path);
        // URLs cannot express them: `/A/../B` would silently address `/A/B`.
        if segments.iter().any(|s| matches!(*s, "." | "..")) {
            return Err(WoopsaError::invalid_operation(format!(
                "Relative path: {path}"
            )));
        }
        let mut url = reqwest::Url::parse(&self.base).map_err(|_| invalid())?;
        url.path_segments_mut()
            .map_err(|()| invalid())?
            .pop_if_empty()
            .push(verb)
            .extend(segments);
        Ok(url.into())
    }

    fn request(&self, method: reqwest::Method, url: &str) -> reqwest::RequestBuilder {
        let mut builder = self.http.request(method, url);
        if let Some(authorization) = &self.authorization {
            builder = builder.header(AUTHORIZATION, authorization.clone());
        }
        builder.timeout(self.request_timeout)
    }

    /// Names the encoding, because the C# server otherwise reads ISO-8859-1.
    fn post(&self, url: &str, form: &impl serde::Serialize) -> reqwest::RequestBuilder {
        // Before `form`, which would add a header of its own.
        self.request(reqwest::Method::POST, url)
            .header(
                CONTENT_TYPE,
                "application/x-www-form-urlencoded; charset=utf-8",
            )
            .form(form)
    }

    /// `GET {base}/meta/{path}` — object metadata.
    pub async fn meta(&self, path: &str) -> Result<Value, WoopsaError> {
        // Reference servers differ on the root meta URL: the C# server serves
        // `/meta` (and `/meta/`), the JavaScript reference only `/meta/`.
        // Try the canonical URL first, fall back to the trailing-slash variant.
        let is_root = path.trim_matches('/').is_empty();
        match self.get_json(&self.url("meta", path)?, Ok).await {
            Ok(json) => Ok(json),
            Err(WoopsaError::Other(_) | WoopsaError::NotFound(_)) if is_root => {
                self.get_json(&format!("{}/meta/", self.base), Ok).await
            }
            Err(e) => Err(e),
        }
    }

    /// `GET {base}/read/{path}` — property value.
    pub async fn read(&self, path: &str) -> Result<WoopsaValue, WoopsaError> {
        let url = self.url("read", path)?;
        self.get_json(&url, |json| parse_value_envelope(&json))
            .await
    }

    /// `POST {base}/write/{path}` — write, returns the applied value.
    pub async fn write(&self, path: &str, value: &WoopsaValue) -> Result<WoopsaValue, WoopsaError> {
        let url = self.url("write", path)?;
        let form = [("value", value.as_text())];
        let response = self
            .post(&url, &form)
            .send()
            .await
            .map_err(connection_error)?;
        self.deserialize_response(response, |json| parse_value_envelope(&json))
            .await
    }

    /// `POST {base}/invoke/{path}` — invoke with named arguments.
    pub async fn invoke(
        &self,
        path: &str,
        arguments: &HashMap<String, WoopsaValue>,
    ) -> Result<WoopsaValue, WoopsaError> {
        let evaluate = |json: Value| {
            if json.is_null() {
                return Ok(WoopsaValue::null());
            }
            parse_value_envelope(&json)
        };
        self.invoke_with(path, arguments, evaluate).await
    }

    async fn invoke_with<T: Send + 'static>(
        &self,
        path: &str,
        arguments: &HashMap<String, WoopsaValue>,
        evaluate: impl FnOnce(Value) -> Result<T, WoopsaError> + Send + 'static,
    ) -> Result<T, WoopsaError> {
        let url = self.url("invoke", path)?;
        let form: Vec<(String, String)> = arguments
            .iter()
            .map(|(k, v)| (k.clone(), v.as_text().to_string()))
            .collect();
        let response = self
            .post(&url, &form)
            .send()
            .await
            .map_err(connection_error)?;
        self.deserialize_response(response, evaluate).await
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
        self.invoke_with("/MultiRequest", &arguments, |json| {
            array(json, "MultiRequest")
        })
        .await
    }

    async fn get_json<T: Send + 'static>(
        &self,
        url: &str,
        evaluate: impl FnOnce(Value) -> Result<T, WoopsaError> + Send + 'static,
    ) -> Result<T, WoopsaError> {
        let response = self
            .request(reqwest::Method::GET, url)
            .send()
            .await
            .map_err(connection_error)?;
        self.deserialize_response(response, evaluate).await
    }

    /// Receives an answer and lets `evaluate` make something of it. That takes
    /// a while for a large one, so it must not happen on a thread that other
    /// tasks and time limits depend on.
    async fn deserialize_response<T: Send + 'static>(
        &self,
        mut response: reqwest::Response,
        evaluate: impl FnOnce(Value) -> Result<T, WoopsaError> + Send + 'static,
    ) -> Result<T, WoopsaError> {
        let status = response.status();
        if status.is_redirection() {
            return Err(WoopsaError::other(format!(
                "HTTP {status}: redirects are not followed; use the final URL"
            )));
        }
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(connection_error)? {
            if body.len() + chunk.len() > self.max_response_size {
                return Err(WoopsaError::other(format!(
                    "{TOO_LARGE} {} bytes",
                    self.max_response_size
                )));
            }
            body.extend_from_slice(&chunk);
        }
        if body.len() <= MAX_INLINE {
            return decode(status, &body).and_then(evaluate);
        }
        let work = move || decode(status, &body).and_then(evaluate);
        (tokio::task::spawn_blocking(work).await)
            .unwrap_or_else(|e| Err(WoopsaError::other(format!("Answer not evaluated: {e}"))))
    }
}

/// The JSON of an answer, or the error that it reports.
fn decode(status: reqwest::StatusCode, body: &[u8]) -> Result<Value, WoopsaError> {
    let body = body.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(body);
    if status == reqwest::StatusCode::UNAUTHORIZED {
        return Err(WoopsaError::unauthorized(
            "The server rejected the credentials, or requires some",
        ));
    }
    // Void methods return no data; some servers send an empty body for that.
    if status.is_success() && body.trim_ascii().is_empty() {
        return Ok(Value::Null);
    }
    let json: Value = match serde_json::from_slice(body) {
        Ok(json) => json,
        Err(e) if e.to_string().starts_with("recursion limit exceeded") => {
            return Err(WoopsaError::other(format!("{TOO_NESTED}: {e}")));
        }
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

/// Map a wire error (`{"Error":true,"Message":…,"Type":…}` + HTTP status) to a
/// typed [`WoopsaError`].
fn error_from_wire(type_name: &str, message: &str, http_status: u16) -> WoopsaError {
    use crate::error::WoopsaErrorType as Type;
    let error: fn(String) -> WoopsaError = match (Type::from_wire_name(type_name), http_status) {
        (Ok(Type::NotFound), _) => WoopsaError::NotFound,
        (Ok(Type::InvalidOperationException), _) => WoopsaError::InvalidOperation,
        (Ok(Type::NotificationsLost), _) => WoopsaError::NotificationsLost,
        (Ok(Type::InvalidSubscriptionChannel), _) => WoopsaError::InvalidSubscriptionChannel,
        (Ok(Type::Exception), _) => WoopsaError::Other,
        // unknown type name: fall back to the HTTP status mapping
        (Err(_), 404) => WoopsaError::NotFound,
        (Err(_), 400) => WoopsaError::InvalidOperation,
        (Err(_), _) => return WoopsaError::Other(printable(&format!("{type_name}: {message}"))),
    };
    // A server of this crate has already put the kind of error in front.
    let prefix = error(String::new()).to_string();
    error(printable(message.strip_prefix(&prefix).unwrap_or(message)))
}

/// Errors end up in log files, where a line break could forge an entry.
fn printable(message: &str) -> String {
    let characters = message.chars().take(MAX_ERROR_LENGTH);
    characters
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect()
}

/// The entries of an answer that has to be an array of the type `JsonData`.
fn array(mut json: Value, method: &str) -> Result<Vec<Value>, WoopsaError> {
    if json["Type"] == "JsonData" {
        if let Value::Array(entries) = json["Value"].take() {
            return Ok(entries);
        }
    } else {
        // reports the error if it is one
        parse_value_envelope(&json)?;
    }
    Err(WoopsaError::other(format!(
        "{method} did not return an array"
    )))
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
    )
    .map_err(|e| WoopsaError::other(printable(&e.to_string())))?;

    let wire = json
        .get("Value")
        .ok_or_else(|| WoopsaError::other("Missing Value in value envelope"))?;

    let as_text = match (&value_type, wire) {
        (WoopsaValueType::Null, _) => String::new(),
        // keeps the quotes of a string and `null`, both are valid JSON
        (WoopsaValueType::JsonData, json) => json.to_string(),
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

    // A value that contradicts its type must not reach the application.
    let mut value = WoopsaValue::new_checked(&as_text, value_type).map_err(|e| {
        WoopsaError::other(printable(&format!("Invalid value from the server: {e}")))
    })?;
    if let Some(ts) = json.get("TimeStamp").and_then(Value::as_str) {
        let timestamp = parse_date_time(ts)
            .map_err(|_| WoopsaError::other(printable(&format!("Invalid TimeStamp: {ts}"))))?;
        value = value.with_timestamp(timestamp);
    }
    Ok(value)
}

/// Default monitor interval of the JavaScript reference client (20 ms).
pub const DEFAULT_MONITOR_INTERVAL: Duration = Duration::from_millis(20);
/// Default publish interval of the JavaScript reference client (50 ms).
pub const DEFAULT_PUBLISH_INTERVAL: Duration = Duration::from_millis(50);
/// How long [`SubscriptionChannel::wait_notifications`] tries to reconnect.
pub const DEFAULT_RECONNECT_TIMEOUT: Duration = Duration::from_secs(60);

const MIN_RECONNECT_DELAY: Duration = Duration::from_millis(100);
const MAX_RECONNECT_DELAY: Duration = Duration::from_secs(5);
/// Pause before an interrupted subscription is registered again; doubles up to
/// the maximum, as a property that does not answer holds up the others.
const MIN_RETRY_DELAY: Duration = Duration::from_secs(5);
const MAX_RETRY_DELAY: Duration = Duration::from_secs(60);

/// A subscription as the user requested it.
#[derive(Debug, Clone)]
struct Registration {
    /// Id given to the user; stays the same when the channel is restored.
    id: i64,
    /// Id on the server; `None` while it has to be registered (again).
    server_id: Option<i64>,
    /// The user knows that it is interrupted.
    reported: bool,
    /// When to register it, if it has no `server_id`.
    retry_at: tokio::time::Instant,
    retry_delay: Duration,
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
    /// Ids on the server that nobody uses: a call was cancelled before the
    /// answer to its registration arrived.
    orphans: HashSet<i64>,
    /// Whether the server has accepted a wait on this channel. If not, a new
    /// channel does not help either, so the pauses must grow.
    proven: bool,
    reopen_delay: Duration,
}

fn integer(value: i64) -> WoopsaValue {
    WoopsaValue::new_unchecked(value.to_string(), WoopsaValueType::Integer)
}

fn time_span(value: Duration) -> WoopsaValue {
    WoopsaValue::new_unchecked(value.as_secs_f64().to_string(), WoopsaValueType::TimeSpan)
}

/// What the server has sent for one wait.
struct Batch {
    /// With the ids of the client.
    notifications: Vec<Value>,
    last_id: Option<i64>,
    /// Ids of subscriptions that nobody has requested.
    unknown: HashSet<i64>,
}

impl Batch {
    /// `known` leads from the ids of the server to those of the client.
    fn new(entries: Vec<Value>, known: &HashMap<i64, i64>) -> Result<Self, WoopsaError> {
        // Notifications arrive in order; ids wrap around, so no max() here.
        let last_id = entries.last().and_then(|n| n["Id"].as_i64());
        let mut notifications = Vec::new();
        let mut unknown = HashSet::new();
        for mut notification in entries {
            let Some(server_id) = notification["SubscriptionId"].as_i64() else {
                continue;
            };
            if let Some(id) = known.get(&server_id) {
                notification["SubscriptionId"] = (*id).into();
                notifications.push(notification);
            } else if unknown.insert(server_id) && unknown.len() > MAX_ORPHANS {
                return Err(WoopsaError::invalid_subscription_channel(
                    "It has many subscriptions that nobody requested",
                ));
            }
        }
        Ok(Batch {
            notifications,
            last_id,
            unknown,
        })
    }
}

impl SubscriptionChannel {
    /// Create a subscription channel on the server (`CreateSubscriptionChannel`).
    pub async fn create(client: &WoopsaClient, queue_size: i64) -> Result<Self, WoopsaError> {
        let client = client.clone();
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
            orphans: HashSet::new(),
            proven: false,
            reopen_delay: MIN_RECONNECT_DELAY,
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
            server_id: None,
            reported: false,
            retry_at: tokio::time::Instant::now(),
            retry_delay: MIN_RETRY_DELAY,
            property_path: property_path.to_string(),
            monitor_interval,
            publish_interval,
        };
        let mut result = Self::subscribe(&self.client, self.channel_id, &registration).await;
        if matches!(result, Err(WoopsaError::InvalidSubscriptionChannel(_))) {
            self.reopen().await?;
            result = Self::subscribe(&self.client, self.channel_id, &registration).await;
        }
        registration.server_id = Some(result?);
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
        let Some(server_id) = self.registrations[index].server_id else {
            self.registrations.remove(index);
            return Ok(true);
        };
        let args = HashMap::from([
            ("SubscriptionChannel".to_string(), integer(self.channel_id)),
            ("SubscriptionId".to_string(), integer(server_id)),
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
    /// The value of a notification is `Null` when the property cannot be read,
    /// for example because a sensor is broken. If the server gets no answer at
    /// all from the sensor, there is no notification.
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
    /// the current values after a restart. If the server refuses one of the
    /// subscriptions, or a property does not answer, the error names it. It is
    /// tried again after 5 seconds, later every minute.
    ///
    /// Dropping the future, e.g. in `select!`, loses no notifications. Give it
    /// more time than a request takes, or no request will ever complete.
    pub async fn wait_notifications(&mut self) -> Result<Vec<Value>, WoopsaError> {
        let mut deadline = None;
        let mut delay = MIN_RECONNECT_DELAY;
        loop {
            let asked = tokio::time::Instant::now();
            let mut error = match self.next_batch().await {
                Ok(batch) => {
                    if batch.is_empty() {
                        tokio::time::sleep_until(asked + MIN_WAIT).await;
                    }
                    return Ok(batch);
                }
                Err(error) => error,
            };
            if matches!(error, WoopsaError::InvalidSubscriptionChannel(_)) {
                let proven = self.proven;
                match self.reopen().await {
                    Ok(()) if proven => continue,
                    Ok(()) => self.pause().await,
                    Err(e) => error = e,
                }
            }
            let now = tokio::time::Instant::now();
            // `None`: so far in the future that it never comes
            let deadline = *deadline.get_or_insert(now.checked_add(self.reconnect_timeout));
            let expired = deadline.is_some_and(|deadline| now + delay > deadline);
            let temporary = matches!(
                error,
                WoopsaError::Connection(_) | WoopsaError::InvalidSubscriptionChannel(_)
            );
            if !temporary || expired {
                return Err(error);
            }
            tokio::time::sleep(delay).await;
            delay = (delay * 2).min(MAX_RECONNECT_DELAY);
        }
    }

    async fn next_batch(&mut self) -> Result<Vec<Value>, WoopsaError> {
        self.synchronize().await?;
        if let Some(loss) = self.unreported_loss.take() {
            return Err(WoopsaError::notifications_lost(loss));
        }
        let result = self.poll().await;
        if matches!(result, Ok(_) | Err(WoopsaError::NotificationsLost(_))) {
            self.proven = true;
            self.reopen_delay = MIN_RECONNECT_DELAY;
        }
        match result {
            // It would be the same batch every time. Registering again empties
            // the queue and starts with the current values.
            Err(WoopsaError::Other(why))
                if why.starts_with(TOO_LARGE) || why.starts_with(TOO_NESTED) =>
            {
                self.orphans
                    .extend(self.registrations.iter().filter_map(|r| r.server_id));
                self.register_all_again();
                self.unreported_loss = Some(why.clone());
                // Once more, so the current values alone are the reason.
                if !std::mem::take(&mut self.proven) {
                    self.pause().await;
                }
                self.unreported_loss = None;
                Err(WoopsaError::notifications_lost(why))
            }
            other => other,
        }
    }

    /// Slows down what is repeated without success.
    async fn pause(&mut self) {
        let delay = self.reopen_delay;
        self.reopen_delay = (delay * 2).min(MAX_RECONNECT_DELAY);
        tokio::time::sleep(delay).await;
    }

    async fn poll(&mut self) -> Result<Vec<Value>, WoopsaError> {
        let args = HashMap::from([
            ("SubscriptionChannel".to_string(), integer(self.channel_id)),
            (
                "LastNotificationId".to_string(),
                integer(self.last_notification_id),
            ),
        ]);
        let known: HashMap<i64, i64> = (self.registrations.iter())
            .filter_map(|registration| Some((registration.server_id?, registration.id)))
            .collect();
        let evaluate = move |json| Batch::new(array(json, "WaitNotification")?, &known);
        let result = self
            .client
            .invoke_with("/SubscriptionService/WaitNotification", &args, evaluate)
            .await;
        if matches!(result, Err(WoopsaError::NotificationsLost(_))) {
            self.last_notification_id = 0;
        }
        let batch = result?;
        if let Some(last) = batch.last_id {
            self.last_notification_id = last;
        }
        self.orphans.extend(batch.unknown);
        Ok(batch.notifications)
    }

    /// Opens a new channel; [`synchronize`](Self::synchronize) registers the
    /// subscriptions on it.
    async fn reopen(&mut self) -> Result<(), WoopsaError> {
        self.channel_id = Self::open(&self.client, self.queue_size).await?;
        self.last_notification_id = 0;
        self.proven = false;
        self.orphans.clear();
        self.register_all_again();
        self.unreported_loss =
            Some("The server did not know the channel; it was opened again".into());
        Ok(())
    }

    fn register_all_again(&mut self) {
        for registration in &mut self.registrations {
            // An interrupted one keeps its pause: if it hangs, it would hold up
            // the others on every new channel.
            if registration.server_id.take().is_some() {
                registration.reported = false;
                registration.retry_at = tokio::time::Instant::now();
                registration.retry_delay = MIN_RETRY_DELAY;
            }
        }
    }

    /// Makes the subscriptions on the server match `registrations`. A failed or
    /// cancelled call is continued by the next one.
    async fn synchronize(&mut self) -> Result<(), WoopsaError> {
        while let Some(orphan) = self.orphans.iter().next().copied() {
            let args = HashMap::from([
                ("SubscriptionChannel".to_string(), integer(self.channel_id)),
                ("SubscriptionId".to_string(), integer(orphan)),
            ]);
            let result = self
                .client
                .invoke("/SubscriptionService/UnregisterSubscription", &args)
                .await;
            match result {
                Err(error) if concerns_all(&error) => return Err(error),
                // Any other error: it does not exist, which is the goal.
                _ => {}
            }
            self.orphans.remove(&orphan);
        }
        for registration in &mut self.registrations {
            let now = tokio::time::Instant::now();
            if registration.server_id.is_some() || registration.retry_at > now {
                continue;
            }
            // Set in advance: if this call is cancelled, the next one goes on
            // with the others instead of getting stuck here again.
            registration.retry_at = now + registration.retry_delay;
            match Self::subscribe(&self.client, self.channel_id, registration).await {
                Ok(server_id) => registration.server_id = Some(server_id),
                Err(error) if concerns_all(&error) => {
                    registration.retry_at = now;
                    return Err(error);
                }
                // Concerns this property only; the others must go on.
                Err(error) => {
                    registration.retry_at = tokio::time::Instant::now() + registration.retry_delay;
                    registration.retry_delay = (registration.retry_delay * 2).min(MAX_RETRY_DELAY);
                    if !std::mem::replace(&mut registration.reported, true) {
                        let why = format!(
                            "subscription {} to {} is interrupted: {error}",
                            registration.id, registration.property_path
                        );
                        self.unreported_loss = Some(match self.unreported_loss.take() {
                            Some(loss) => format!("{loss}; {why}"),
                            None => why,
                        });
                    }
                    if is_unanswered(&error) {
                        // It took long enough: first fetch what the others have.
                        return Ok(());
                    }
                }
            }
        }
        Ok(())
    }
}

/// Whether other subscriptions would fail with the same error.
fn concerns_all(error: &WoopsaError) -> bool {
    match error {
        WoopsaError::Connection(_) => !is_unanswered(error),
        WoopsaError::Unauthorized(_) | WoopsaError::InvalidSubscriptionChannel(_) => true,
        _ => false,
    }
}

/// The server took the request, but perhaps the getter of the property hangs.
fn is_unanswered(error: &WoopsaError) -> bool {
    matches!(error, WoopsaError::Connection(why) if why.starts_with(NO_ANSWER))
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
