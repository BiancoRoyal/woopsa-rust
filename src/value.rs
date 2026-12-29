//! WOOPSA value types and values (spec v1.2.1).
//!
//! Every value carries a textual representation ([`WoopsaValue::as_text`]) that
//! doubles as its protocol serialization, plus an optional time stamp marking when
//! the value became effective.

use jiff::SignedDuration;
pub use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use std::fmt;

use crate::error::WoopsaError;

/// The ten value types defined by the WOOPSA specification.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum WoopsaValueType {
    /// Absence of data, e.g. the return type of `void` methods.
    Null,
    /// Boolean `true`/`false`.
    Logical,
    /// 64-bit integer.
    Integer,
    /// Floating-point real number.
    Real,
    /// A moment in time (ISO-8601 on the wire).
    DateTime,
    /// A duration of time (seconds, as JSON number on the wire).
    TimeSpan,
    /// A character string.
    Text,
    /// Link to another element, `{server-url}#{woopsa-path}`.
    WoopsaLink,
    /// Any data represented in JSON.
    JsonData,
    /// URL to a resource external to the Woopsa server.
    ResourceUrl,
}

impl WoopsaValueType {
    /// Wire name as used in JSON payloads (matches the C# reference exactly).
    #[must_use]
    pub fn as_str(&self) -> &'static str {
        match self {
            WoopsaValueType::Null => "Null",
            WoopsaValueType::Logical => "Logical",
            WoopsaValueType::Integer => "Integer",
            WoopsaValueType::Real => "Real",
            WoopsaValueType::DateTime => "DateTime",
            WoopsaValueType::TimeSpan => "TimeSpan",
            WoopsaValueType::Text => "Text",
            WoopsaValueType::WoopsaLink => "WoopsaLink",
            WoopsaValueType::JsonData => "JsonData",
            WoopsaValueType::ResourceUrl => "ResourceUrl",
        }
    }

    /// Parse the wire name. Case-sensitive, like `Enum.Parse` in the reference.
    pub fn from_wire_name(name: &str) -> Result<Self, WoopsaError> {
        match name {
            "Null" => Ok(WoopsaValueType::Null),
            "Logical" => Ok(WoopsaValueType::Logical),
            "Integer" => Ok(WoopsaValueType::Integer),
            "Real" => Ok(WoopsaValueType::Real),
            "DateTime" => Ok(WoopsaValueType::DateTime),
            "TimeSpan" => Ok(WoopsaValueType::TimeSpan),
            "Text" => Ok(WoopsaValueType::Text),
            "WoopsaLink" => Ok(WoopsaValueType::WoopsaLink),
            "JsonData" => Ok(WoopsaValueType::JsonData),
            "ResourceUrl" => Ok(WoopsaValueType::ResourceUrl),
            other => Err(WoopsaError::invalid_operation(format!(
                "Unknown Woopsa value type: {other}"
            ))),
        }
    }

    /// Whether the JSON representation of a value of this type is a quoted string.
    ///
    /// `JsonData`, `Real`, `Integer`, `Logical` and `TimeSpan` are emitted as raw
    /// JSON and `Null` as JSON `null`; everything else is quoted.
    #[must_use]
    pub fn is_quoted_on_wire(&self) -> bool {
        !matches!(
            self,
            WoopsaValueType::Null
                | WoopsaValueType::JsonData
                | WoopsaValueType::Real
                | WoopsaValueType::Integer
                | WoopsaValueType::Logical
                | WoopsaValueType::TimeSpan
        )
    }
}

impl fmt::Display for WoopsaValueType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A WOOPSA value: textual representation, type and optional time stamp.
///
/// The canonical in-memory representation is [`WoopsaValue::as_text`]; for
/// [`WoopsaValueType::JsonData`] the text holds the serialized JSON.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WoopsaValue {
    as_text: String,
    value_type: WoopsaValueType,
    timestamp: Option<Timestamp>,
}

impl WoopsaValue {
    /// The null value: empty text, JSON `null` on the wire as specified. (The C#
    /// server sends `""` instead; clients of all references accept both.)
    #[must_use]
    pub fn null() -> Self {
        WoopsaValue {
            as_text: String::new(),
            value_type: WoopsaValueType::Null,
            timestamp: None,
        }
    }

    /// Create a value without validating the text against the type.
    #[must_use]
    pub fn new_unchecked(as_text: impl Into<String>, value_type: WoopsaValueType) -> Self {
        WoopsaValue {
            as_text: as_text.into(),
            value_type,
            timestamp: None,
        }
    }

    /// Create a value, validating that the text parses as the given type.
    ///
    /// Mirrors `WoopsaValue.CreateChecked` of the reference implementation.
    pub fn new_checked(as_text: &str, value_type: WoopsaValueType) -> Result<Self, WoopsaError> {
        match value_type {
            WoopsaValueType::Integer => as_text
                .parse::<i64>()
                .map(|_| ())
                .map_err(|_| WoopsaError::cast(value_type, as_text)),
            WoopsaValueType::Real | WoopsaValueType::TimeSpan => {
                parse_finite(as_text, value_type).map(|_| ())
            }
            WoopsaValueType::Logical => match as_text {
                "true" | "false" => Ok(()),
                _ => Err(WoopsaError::cast(value_type, as_text)),
            },
            WoopsaValueType::DateTime => parse_date_time(as_text).map(|_| ()),
            WoopsaValueType::Null
            | WoopsaValueType::Text
            | WoopsaValueType::WoopsaLink
            | WoopsaValueType::JsonData
            | WoopsaValueType::ResourceUrl => Ok(()),
        }?;
        Ok(WoopsaValue {
            as_text: as_text.to_owned(),
            value_type,
            timestamp: None,
        })
    }

    /// Create a JsonData value from a serializable payload.
    #[cfg(any(feature = "server", feature = "client", feature = "machinery"))]
    pub fn from_json_value(json: serde_json::Value) -> Result<Self, WoopsaError> {
        serde_json::to_string(&json)
            .map(|text| WoopsaValue {
                as_text: text,
                value_type: WoopsaValueType::JsonData,
                timestamp: None,
            })
            .map_err(|e| WoopsaError::invalid_operation(format!("Cannot serialize JsonData: {e}")))
    }

    /// Canonical textual representation. For JsonData holds the serialized JSON.
    #[must_use]
    pub fn as_text(&self) -> &str {
        &self.as_text
    }

    /// Value type.
    #[must_use]
    pub fn value_type(&self) -> WoopsaValueType {
        self.value_type
    }

    /// Time stamp marking when this value became effective.
    #[must_use]
    pub fn timestamp(&self) -> Option<Timestamp> {
        self.timestamp
    }

    /// Attach a time stamp.
    #[must_use]
    pub fn with_timestamp(mut self, timestamp: Timestamp) -> Self {
        self.timestamp = Some(timestamp);
        self
    }

    /// Typed access: logical.
    pub fn as_logical(&self) -> Result<bool, WoopsaError> {
        match self.value_type {
            WoopsaValueType::Logical if self.as_text == "true" => Ok(true),
            WoopsaValueType::Logical if self.as_text == "false" => Ok(false),
            WoopsaValueType::Logical => Err(WoopsaError::cast(self.value_type, &self.as_text)),
            other => Err(WoopsaError::wrong_type(other, WoopsaValueType::Logical)),
        }
    }

    /// Typed access: integer.
    pub fn as_i64(&self) -> Result<i64, WoopsaError> {
        match self.value_type {
            WoopsaValueType::Integer => self
                .as_text
                .parse()
                .map_err(|_| WoopsaError::cast(self.value_type, &self.as_text)),
            other => Err(WoopsaError::wrong_type(other, WoopsaValueType::Integer)),
        }
    }

    /// Typed access: real / time span (both stored as f64 seconds).
    pub fn as_f64(&self) -> Result<f64, WoopsaError> {
        match self.value_type {
            WoopsaValueType::Real | WoopsaValueType::TimeSpan => self
                .as_text
                .parse()
                .map_err(|_| WoopsaError::cast(self.value_type, &self.as_text)),
            other => Err(WoopsaError::wrong_type(other, WoopsaValueType::Real)),
        }
    }

    /// Typed access: date time.
    pub fn as_datetime(&self) -> Result<Timestamp, WoopsaError> {
        match self.value_type {
            WoopsaValueType::DateTime => parse_date_time(&self.as_text),
            other => Err(WoopsaError::wrong_type(other, WoopsaValueType::DateTime)),
        }
    }

    /// Typed access: time span as [`std::time::Duration`].
    ///
    /// Negative time spans are invalid inputs for a [`std::time::Duration`];
    /// use [`WoopsaValue::as_time_span_seconds`] when the sign matters.
    pub fn as_duration(&self) -> Result<std::time::Duration, WoopsaError> {
        let seconds = self.as_time_span_seconds()?;
        if seconds < 0.0 {
            return Err(WoopsaError::invalid_operation(format!(
                "Negative TimeSpan is not representable as std::time::Duration: {seconds}"
            )));
        }
        std::time::Duration::try_from_secs_f64(seconds)
            .map_err(|_| WoopsaError::cast(self.value_type, &self.as_text))
    }

    /// Typed access: time span as signed seconds (the wire semantics —
    /// the specification allows negative time spans).
    pub fn as_time_span_seconds(&self) -> Result<f64, WoopsaError> {
        match self.value_type {
            WoopsaValueType::TimeSpan => parse_finite(&self.as_text, self.value_type),
            other => Err(WoopsaError::wrong_type(other, WoopsaValueType::TimeSpan)),
        }
    }

    /// Parsed JSON for JsonData values.
    #[cfg(any(feature = "server", feature = "client", feature = "machinery"))]
    pub fn as_json(&self) -> Result<serde_json::Value, WoopsaError> {
        match self.value_type {
            WoopsaValueType::JsonData => serde_json::from_str(&self.as_text)
                .map_err(|e| WoopsaError::invalid_operation(format!("Invalid JsonData: {e}"))),
            other => Err(WoopsaError::wrong_type(other, WoopsaValueType::JsonData)),
        }
    }
}

/// `inf`/`NaN` parse as f64 but have no JSON number representation.
fn parse_finite(text: &str, value_type: WoopsaValueType) -> Result<f64, WoopsaError> {
    match text.parse::<f64>() {
        Ok(number) if number.is_finite() => Ok(number),
        _ => Err(WoopsaError::cast(value_type, text)),
    }
}

/// ISO-8601 as in ECMAScript 5.1, section 15.9.1.15 (the format the WOOPSA
/// specification refers to): month, day, time, seconds and offset are optional,
/// years may have a sign and six digits, and `24:00` ends the day.
pub(crate) fn parse_date_time(text: &str) -> Result<Timestamp, WoopsaError> {
    text.parse()
        .or_else(|_| {
            let (date, time) = text.split_once('T').unwrap_or((text, "00:00"));
            let missing = match date.trim_start_matches(['+', '-']).matches('-').count() {
                0 => "-01-01",
                1 => "-01",
                _ => "",
            };
            let (clock, offset) = match time.find(['Z', '+', '-']) {
                Some(at) => time.split_at(at),
                None => (time, "Z"),
            };
            let end_of_day = clock
                .strip_prefix("24:00")
                .is_some_and(|rest| rest.chars().all(|c| matches!(c, ':' | '.' | '0')));
            let clock = if end_of_day { "00:00" } else { clock };
            let start: Timestamp = format!("{date}{missing}T{clock}{offset}").parse()?;
            start.checked_add(SignedDuration::from_hours(if end_of_day { 24 } else { 0 }))
        })
        .map_err(|_: jiff::Error| WoopsaError::cast(WoopsaValueType::DateTime, text))
}

impl From<bool> for WoopsaValue {
    fn from(v: bool) -> Self {
        WoopsaValue::new_unchecked(if v { "true" } else { "false" }, WoopsaValueType::Logical)
    }
}

impl From<i64> for WoopsaValue {
    fn from(v: i64) -> Self {
        WoopsaValue::new_unchecked(v.to_string(), WoopsaValueType::Integer)
    }
}

impl From<i32> for WoopsaValue {
    fn from(v: i32) -> Self {
        WoopsaValue::new_unchecked(v.to_string(), WoopsaValueType::Integer)
    }
}

impl From<f64> for WoopsaValue {
    fn from(v: f64) -> Self {
        WoopsaValue::new_unchecked(v.to_string(), WoopsaValueType::Real)
    }
}

impl From<&str> for WoopsaValue {
    fn from(v: &str) -> Self {
        WoopsaValue::new_unchecked(v, WoopsaValueType::Text)
    }
}

impl From<String> for WoopsaValue {
    fn from(v: String) -> Self {
        WoopsaValue::new_unchecked(v, WoopsaValueType::Text)
    }
}

impl From<Timestamp> for WoopsaValue {
    fn from(v: Timestamp) -> Self {
        WoopsaValue::new_unchecked(v.to_string(), WoopsaValueType::DateTime)
    }
}

impl From<std::time::Duration> for WoopsaValue {
    fn from(v: std::time::Duration) -> Self {
        WoopsaValue::new_unchecked(v.as_secs_f64().to_string(), WoopsaValueType::TimeSpan)
    }
}

impl fmt::Display for WoopsaValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.as_text)
    }
}

/// ISO-8601 rendering used on the wire for time stamps (equal to the C# "o" round-trip format).
#[must_use]
pub fn timestamp_to_wire(timestamp: &Timestamp) -> String {
    format!("{timestamp:.6}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn null_value_matches_reference() {
        let null = WoopsaValue::null();
        assert_eq!(null.as_text(), "");
        assert_eq!(null.value_type(), WoopsaValueType::Null);
        assert!(null.timestamp().is_none());
    }

    #[test]
    fn wire_names_match_reference() {
        assert_eq!(WoopsaValueType::Real.as_str(), "Real");
        assert_eq!(WoopsaValueType::WoopsaLink.as_str(), "WoopsaLink");
        assert_eq!(
            WoopsaValueType::from_wire_name("Logical").unwrap(),
            WoopsaValueType::Logical
        );
        assert!(WoopsaValueType::from_wire_name("logical").is_err());
    }

    #[cfg(any(feature = "server", feature = "client", feature = "machinery"))]
    #[test]
    fn json_values_round_trip() {
        assert_eq!(
            WoopsaValue::from_json_value(serde_json::json!({"a": 1}))
                .unwrap()
                .value_type(),
            WoopsaValueType::JsonData
        );
    }

    #[test]
    fn must_quote_matches_reference() {
        // Raw on the wire (Null deviates from C#, see `WoopsaValue::null`):
        assert!(!WoopsaValueType::Null.is_quoted_on_wire());
        assert!(!WoopsaValueType::Real.is_quoted_on_wire());
        assert!(!WoopsaValueType::Integer.is_quoted_on_wire());
        assert!(!WoopsaValueType::Logical.is_quoted_on_wire());
        assert!(!WoopsaValueType::TimeSpan.is_quoted_on_wire());
        assert!(!WoopsaValueType::JsonData.is_quoted_on_wire());
        // Quoted on the wire:
        assert!(WoopsaValueType::Text.is_quoted_on_wire());
        assert!(WoopsaValueType::DateTime.is_quoted_on_wire());
        assert!(WoopsaValueType::WoopsaLink.is_quoted_on_wire());
        assert!(WoopsaValueType::ResourceUrl.is_quoted_on_wire());
    }

    #[test]
    fn checked_ctor_validates() {
        assert!(WoopsaValue::new_checked("123", WoopsaValueType::Integer).is_ok());
        assert!(WoopsaValue::new_checked("12.5", WoopsaValueType::Real).is_ok());
        assert!(WoopsaValue::new_checked("true", WoopsaValueType::Logical).is_ok());
        assert!(WoopsaValue::new_checked("nope", WoopsaValueType::Integer).is_err());
        assert!(WoopsaValue::new_checked("True", WoopsaValueType::Logical).is_err());
        assert!(WoopsaValue::new_checked("1.5", WoopsaValueType::TimeSpan).is_ok());
    }

    #[test]
    fn typed_accessors_round_trip() {
        let v: WoopsaValue = 42i64.into();
        assert_eq!(v.as_i64().unwrap(), 42);
        let v: WoopsaValue = true.into();
        assert!(v.as_logical().unwrap());
        let v: WoopsaValue = 1.25.into();
        assert_eq!(v.as_f64().unwrap(), 1.25);
        let v: WoopsaValue = "Geneva".into();
        assert_eq!(v.as_text(), "Geneva");
        let v = WoopsaValue::from(std::time::Duration::from_millis(1500));
        assert_eq!(
            v.as_duration().unwrap(),
            std::time::Duration::from_millis(1500)
        );
        let now = Timestamp::now();
        let v = WoopsaValue::from(now);
        assert_eq!(v.as_datetime().unwrap(), now);
    }

    #[test]
    fn duration_negatives_rejected() {
        let v = WoopsaValue::new_unchecked("-5", WoopsaValueType::TimeSpan);
        assert!(v.as_duration().is_err());
        // signed accessor keeps the wire semantics (spec allows negatives)
        assert_eq!(v.as_time_span_seconds().unwrap(), -5.0);
        // outside TimeSpan type
        let v: WoopsaValue = 3.into();
        assert!(v.as_time_span_seconds().is_err());
    }

    #[test]
    fn time_span_rejects_what_a_duration_cannot_hold() {
        for text in ["inf", "-inf", "NaN"] {
            assert!(WoopsaValue::new_checked(text, WoopsaValueType::TimeSpan).is_err());
            let v = WoopsaValue::new_unchecked(text, WoopsaValueType::TimeSpan);
            assert!(v.as_duration().is_err());
        }
        let v = WoopsaValue::new_checked("1e300", WoopsaValueType::TimeSpan).unwrap();
        assert!(v.as_duration().is_err());
    }
}
