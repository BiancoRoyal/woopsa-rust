//! WOOPSA async client (reqwest-based, feature `client`).
//!
//! Mirrors the C# `WoopsaClient`/`WoopsaClientProtocol`: URL-based, four verbs
//! plus subscription channel handling and a multi-request builder.

use std::collections::HashMap;
use std::time::Duration;

use serde_json::Value;

use crate::error::{WoopsaError, WoopsaErrorType};
use crate::value::{WoopsaValue, WoopsaValueType};

/// A WOOPSA client bound to a server URL (including the route prefix,
/// e.g. `http://localhost:8080/woopsa`).
#[derive(Debug, Clone)]
pub struct WoopsaClient {
    http: reqwest::Client,
    /// Base URL without trailing slash, e.g. `http://host:8080/woopsa`.
    base: String,
}

impl WoopsaClient {
    /// New client for `base_url` (trailing slash tolerated, like the C# client).
    pub fn new(base_url: impl Into<String>) -> Result<Self, WoopsaError> {
        let base = base_url.into();
        let base = base.trim_end_matches('/').to_string();
        let http = reqwest::Client::builder()
            .build()
            .map_err(|e| WoopsaError::other(format!("Cannot build HTTP client: {e}")))?;
        Ok(WoopsaClient { http, base })
    }

    /// `GET {base}/meta/{path}` — object metadata.
    pub async fn meta(&self, path: &str) -> Result<Value, WoopsaError> {
        let url = format!("{}/meta/{}", self.base, path.trim_start_matches('/'));
        self.get_json(&url).await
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
            .http
            .post(&url)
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
            .http
            .post(&url)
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
            .http
            .get(url)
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
            return Err(WoopsaError::other(format!("{type_name}: {message}")));
        }
        Ok(json)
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
        return Err(WoopsaError::other(format!("{type_name}: {message}")));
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
    /// received notification id automatically, which acknowledges the previous
    /// batch.
    ///
    /// [`WoopsaError::NotificationsLost`] is returned once per queue overflow;
    /// the next call acknowledges the loss and resumes with what is left.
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
            .await;
        let result = match result {
            // Wire errors reach the client as `Other("<wire name>: <message>")`.
            Err(WoopsaError::Other(message))
                if message.starts_with(WoopsaErrorType::NotificationsLost.as_str()) =>
            {
                self.last_notification_id = 0;
                return Err(WoopsaError::NotificationsLost(message));
            }
            other => other?,
        };
        let json = result.as_json()?;
        let batch = json
            .as_array()
            .cloned()
            .ok_or_else(|| WoopsaError::other("WaitNotification did not return an array"))?;
        // Notifications arrive in order; ids wrap around, so no max() here.
        if let Some(last) = batch
            .last()
            .and_then(|n| n.get("Id"))
            .and_then(Value::as_i64)
        {
            self.last_notification_id = last;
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
        let err = parse_value_envelope(&serde_json::json!({
            "Error": true, "Message": "nope", "Type": "WoopsaNotFoundException"
        }))
        .unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("WoopsaNotFoundException"), "{msg}");
    }
}
