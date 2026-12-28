//! WOOPSA error types and their HTTP / JSON transport mapping (spec v1.2.1).

use thiserror::Error;

/// Wire name of every error type, exactly as serialized by the C# reference.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WoopsaErrorType {
    /// Generic error inside the Woopsa server. → HTTP 500
    Exception,
    /// Client accessed a non-existent property, method or item. → HTTP 404
    NotFound,
    /// Invalid request, e.g. writing a read-only property or bad invoke arguments. → HTTP 400
    InvalidOperationException,
    /// Subscription service only: notification queue overflowed. Embedded in JSON, not an HTTP error.
    NotificationsLost,
    /// Subscription service only: unknown/invalid subscription channel. → HTTP 400, embedded
    InvalidSubscriptionChannel,
}

impl WoopsaErrorType {
    /// Wire name as used in error JSON payloads.
    #[must_use]
    pub fn as_str(&self) -> &'static str {
        match self {
            WoopsaErrorType::Exception => "WoopsaException",
            WoopsaErrorType::NotFound => "WoopsaNotFoundException",
            WoopsaErrorType::InvalidOperationException => "WoopsaInvalidOperationException",
            WoopsaErrorType::NotificationsLost => "WoopsaNotificationsLostException",
            WoopsaErrorType::InvalidSubscriptionChannel => {
                "WoopsaInvalidSubscriptionChannelException"
            }
        }
    }

    /// Parse a wire name (only the five canonical names).
    pub fn from_wire_name(name: &str) -> Result<Self, WoopsaError> {
        match name {
            "WoopsaException" => Ok(Self::Exception),
            "WoopsaNotFoundException" => Ok(Self::NotFound),
            "WoopsaInvalidOperationException" => Ok(Self::InvalidOperationException),
            "WoopsaNotificationsLostException" => Ok(Self::NotificationsLost),
            "WoopsaInvalidSubscriptionChannelException" => Ok(Self::InvalidSubscriptionChannel),
            other => Err(WoopsaError::invalid_operation(format!(
                "Unknown Woopsa error type: {other}"
            ))),
        }
    }

    /// Canonical HTTP status for this error type (HTTP mapping mandated by the spec).
    #[must_use]
    pub fn http_status(&self) -> u16 {
        match self {
            WoopsaErrorType::Exception => 500,
            WoopsaErrorType::NotFound => 404,
            WoopsaErrorType::InvalidOperationException => 400,
            WoopsaErrorType::NotificationsLost => 500,
            WoopsaErrorType::InvalidSubscriptionChannel => 400,
        }
    }
}

impl std::fmt::Display for WoopsaErrorType {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A runtime error inside a WOOPSA server, client or subscription.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum WoopsaError {
    /// Element not found; maps to HTTP 404 (`WoopsaNotFoundException`).
    #[error("Woopsa element not found: {0}")]
    NotFound(String),
    /// Invalid operation; maps to HTTP 400 (`WoopsaInvalidOperationException`).
    #[error("Woopsa invalid operation: {0}")]
    InvalidOperation(String),
    /// Subscription channel lost notifications (queue overflow) - `WoopsaNotificationsLostException`.
    #[error("Woopsa notifications lost: {0}")]
    NotificationsLost(String),
    /// Subscription channel is unknown or has been reset - `WoopsaInvalidSubscriptionChannelException`.
    #[error("Woopsa invalid subscription channel: {0}")]
    InvalidSubscriptionChannel(String),
    /// Credentials are missing or wrong; maps to HTTP 401.
    #[error("Woopsa access denied: {0}")]
    Unauthorized(String),
    /// Client only: the server could not be reached or did not answer.
    #[error("Woopsa connection failed: {0}")]
    Connection(String),
    /// Any other error inside the protocol; maps to HTTP 500 (`WoopsaException`).
    #[error("Woopsa error: {0}")]
    Other(String),
}

impl WoopsaError {
    /// Convenience constructor.
    #[must_use]
    pub fn not_found(context: impl Into<String>) -> Self {
        WoopsaError::NotFound(context.into())
    }

    /// Convenience constructor.
    #[must_use]
    pub fn invalid_operation(context: impl Into<String>) -> Self {
        WoopsaError::InvalidOperation(context.into())
    }

    /// Convenience constructor.
    #[must_use]
    pub fn notifications_lost(context: impl Into<String>) -> Self {
        WoopsaError::NotificationsLost(context.into())
    }

    /// Convenience constructor.
    #[must_use]
    pub fn invalid_subscription_channel(context: impl Into<String>) -> Self {
        WoopsaError::InvalidSubscriptionChannel(context.into())
    }

    /// Convenience constructor.
    #[must_use]
    pub fn unauthorized(context: impl Into<String>) -> Self {
        WoopsaError::Unauthorized(context.into())
    }

    /// Convenience constructor.
    #[must_use]
    pub fn connection(context: impl Into<String>) -> Self {
        WoopsaError::Connection(context.into())
    }

    /// Convenience constructor for the generic catch-all variant.
    #[must_use]
    pub fn other(context: impl Into<String>) -> Self {
        WoopsaError::Other(context.into())
    }

    /// Error raised by a failed cast, matching the C# `WoopsaCastValueMessage`.
    #[must_use]
    pub fn cast(value_type: crate::value::WoopsaValueType, text: &str) -> Self {
        WoopsaError::invalid_operation(format!(
            "Cannot cast \"{text}\" to Woopsa value of type {value_type}"
        ))
    }

    /// Error raised when a typed accessor meets the wrong value type.
    #[must_use]
    pub fn wrong_type(
        actual: crate::value::WoopsaValueType,
        expected: crate::value::WoopsaValueType,
    ) -> Self {
        WoopsaError::invalid_operation(format!(
            "Woopsa value is of type {actual}, expected {expected}"
        ))
    }

    /// Canonical error type of this error, per spec.
    #[must_use]
    pub fn error_type(&self) -> WoopsaErrorType {
        match self {
            WoopsaError::NotFound(_) => WoopsaErrorType::NotFound,
            WoopsaError::InvalidOperation(_) => WoopsaErrorType::InvalidOperationException,
            WoopsaError::NotificationsLost(_) => WoopsaErrorType::NotificationsLost,
            WoopsaError::InvalidSubscriptionChannel(_) => {
                WoopsaErrorType::InvalidSubscriptionChannel
            }
            // No wire name of their own in the specification.
            WoopsaError::Unauthorized(_) | WoopsaError::Connection(_) | WoopsaError::Other(_) => {
                WoopsaErrorType::Exception
            }
        }
    }

    /// Canonical HTTP status for this error.
    #[cfg(feature = "server")]
    #[must_use]
    pub fn http_status(&self) -> axum::http::StatusCode {
        if matches!(self, WoopsaError::Unauthorized(_)) {
            return axum::http::StatusCode::UNAUTHORIZED;
        }
        let code = self.error_type().http_status();
        axum::http::StatusCode::from_u16(code)
            .unwrap_or(axum::http::StatusCode::INTERNAL_SERVER_ERROR)
    }

    /// JSON error body per spec: `{"Error":true,"Message":"…","Type":"…"}`.
    #[cfg(any(feature = "server", feature = "client"))]
    pub fn to_json(&self) -> serde_json::Value {
        serde_json::json!({
            "Error": true,
            "Message": self.to_string(),
            "Type": self.error_type().as_str(),
        })
    }
}

impl From<std::io::Error> for WoopsaError {
    fn from(e: std::io::Error) -> Self {
        WoopsaError::Other(e.to_string())
    }
}

#[cfg(any(feature = "server", feature = "client"))]
impl From<serde_json::Error> for WoopsaError {
    fn from(e: serde_json::Error) -> Self {
        WoopsaError::Other(e.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wire_names_match_reference() {
        assert_eq!(WoopsaErrorType::Exception.as_str(), "WoopsaException");
        assert_eq!(
            WoopsaErrorType::NotFound.as_str(),
            "WoopsaNotFoundException"
        );
        assert_eq!(
            WoopsaErrorType::InvalidOperationException.as_str(),
            "WoopsaInvalidOperationException"
        );
        assert_eq!(
            WoopsaErrorType::NotificationsLost.as_str(),
            "WoopsaNotificationsLostException"
        );
        assert_eq!(
            WoopsaErrorType::InvalidSubscriptionChannel.as_str(),
            "WoopsaInvalidSubscriptionChannelException"
        );
    }

    #[test]
    fn http_mapping_matches_spec() {
        assert_eq!(WoopsaErrorType::NotFound.http_status(), 404);
        assert_eq!(
            WoopsaErrorType::InvalidOperationException.http_status(),
            400
        );
        assert_eq!(WoopsaErrorType::Exception.http_status(), 500);
        assert_eq!(
            WoopsaError::not_found("x").error_type(),
            WoopsaErrorType::NotFound
        );
        assert_eq!(
            WoopsaError::invalid_operation("y").error_type(),
            WoopsaErrorType::InvalidOperationException
        );
    }

    #[cfg(any(feature = "server", feature = "client"))]
    #[test]
    fn error_json_shape() {
        let err = WoopsaError::not_found("Woopsa element not found : Temperature");
        let json = err.to_json();
        assert_eq!(json["Error"], serde_json::json!(true));
        assert_eq!(json["Type"], "WoopsaNotFoundException");
        assert!(json["Message"].is_string());
    }
}
