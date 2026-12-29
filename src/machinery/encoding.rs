//! OPC UA values as JSON: the `VerboseEncoding` of OPC 10000-6, section 5.4.
//!
//! Reading also accepts the `CompactEncoding`, which omits default values.
//! Null and empty strings or arrays are not distinguished.

use std::fmt;

use jiff::Timestamp;
use serde_json::{Map, Value, json};

use crate::error::WoopsaError;

/// Why a JSON value is not the expected OPC UA value, and where.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodeError {
    path: String,
    message: String,
}

impl DecodeError {
    pub(crate) fn new(message: impl Into<String>) -> Self {
        DecodeError {
            path: String::new(),
            message: message.into(),
        }
    }

    fn expected(what: &str, found: &Value) -> Self {
        let mut found = found.to_string();
        if let Some((end, _)) = found.char_indices().nth(40) {
            found.truncate(end);
            found.push('…');
        }
        DecodeError::new(format!("expected {what}, found {found}"))
    }

    /// Puts the enclosing field or index in front of the path.
    #[must_use]
    pub(crate) fn within(mut self, outer: &str) -> Self {
        let separator = if self.path.is_empty() || self.path.starts_with('[') {
            ""
        } else {
            "."
        };
        self.path = format!("{outer}{separator}{}", self.path);
        self
    }
}

impl fmt::Display for DecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.path.is_empty() {
            f.write_str(&self.message)
        } else {
            write!(f, "{}: {}", self.path, self.message)
        }
    }
}

impl std::error::Error for DecodeError {}

impl From<DecodeError> for WoopsaError {
    fn from(error: DecodeError) -> Self {
        WoopsaError::invalid_operation(error.to_string())
    }
}

/// A Rust type that stands for an OPC UA data type.
pub trait Encoding: Sized {
    /// Name of the data type; arrays end in `[]`.
    fn data_type() -> String;

    /// What a null value or an omitted mandatory field means.
    fn null() -> Self;

    /// Verbose JSON.
    fn to_json(&self) -> Value;

    /// Reads verbose or compact JSON.
    fn from_json(json: Value) -> Result<Self, DecodeError>;
}

/// Reads a value for which `null` means the default.
pub(crate) fn decode<T: Encoding>(json: Value) -> Result<T, DecodeError> {
    if json.is_null() {
        Ok(T::null())
    } else {
        T::from_json(json)
    }
}

impl Encoding for bool {
    fn data_type() -> String {
        "Boolean".into()
    }
    fn null() -> Self {
        false
    }
    fn to_json(&self) -> Value {
        (*self).into()
    }
    fn from_json(json: Value) -> Result<Self, DecodeError> {
        json.as_bool()
            .ok_or_else(|| DecodeError::expected("true or false", &json))
    }
}

impl Encoding for String {
    fn data_type() -> String {
        "String".into()
    }
    fn null() -> Self {
        String::new()
    }
    fn to_json(&self) -> Value {
        self.as_str().into()
    }
    fn from_json(json: Value) -> Result<Self, DecodeError> {
        match json {
            Value::String(text) => Ok(text),
            other => Err(DecodeError::expected("a string", &other)),
        }
    }
}

macro_rules! integers {
    ($($rust:ty => $name:literal as $wire:ident;)*) => {$(
        impl Encoding for $rust {
            fn data_type() -> String {
                $name.into()
            }
            fn null() -> Self {
                0
            }
            fn to_json(&self) -> Value {
                integers!(@$wire self)
            }
            fn from_json(json: Value) -> Result<Self, DecodeError> {
                // 64 bit integers are strings, but numbers are unambiguous too.
                let number = match &json {
                    Value::String(text) if integers!(@is_text $wire) => text.parse().ok(),
                    Value::Number(number) => number.to_string().parse().ok(),
                    _ => None,
                };
                number.ok_or_else(|| DecodeError::expected($name, &json))
            }
        }
    )*};
    (@number $value:expr) => { (*$value).into() };
    (@text $value:expr) => { $value.to_string().into() };
    (@is_text number) => { false };
    (@is_text text) => { true };
}

integers! {
    u8 => "Byte" as number;
    i16 => "Int16" as number;
    u16 => "UInt16" as number;
    i32 => "Int32" as number;
    u32 => "UInt32" as number;
    i64 => "Int64" as text;
    u64 => "UInt64" as text;
}

impl Encoding for f64 {
    fn data_type() -> String {
        "Double".into()
    }
    fn null() -> Self {
        0.0
    }
    fn to_json(&self) -> Value {
        match *self {
            f64::INFINITY => "Infinity".into(),
            f64::NEG_INFINITY => "-Infinity".into(),
            number if number.is_nan() => "NaN".into(),
            number => number.into(),
        }
    }
    fn from_json(json: Value) -> Result<Self, DecodeError> {
        match json.as_str() {
            Some("Infinity") => Ok(f64::INFINITY),
            Some("-Infinity") => Ok(f64::NEG_INFINITY),
            Some("NaN") => Ok(f64::NAN),
            _ => json
                .as_f64()
                .ok_or_else(|| DecodeError::expected("a number", &json)),
        }
    }
}

const EARLIEST: &str = "0001-01-01T00:00:00Z";
const LATEST: &str = "9999-12-31T23:59:59Z";

/// The time with the 100 nanosecond resolution of OPC UA.
pub(crate) fn to_ticks(time: Timestamp) -> Timestamp {
    let excess = time.as_nanosecond().rem_euclid(100);
    Timestamp::from_nanosecond(time.as_nanosecond() - excess).unwrap_or(time)
}

/// `DateTime`; [`Encoding::null`] is the null value of OPC UA, the year 1, and
/// [`Timestamp::MAX`] stands for its latest date.
impl Encoding for Timestamp {
    fn data_type() -> String {
        "DateTime".into()
    }
    fn null() -> Self {
        EARLIEST.parse().unwrap_or(Timestamp::MIN)
    }
    fn to_json(&self) -> Value {
        if *self <= Self::null() {
            EARLIEST.into()
        } else if *self == Timestamp::MAX {
            LATEST.into()
        } else {
            to_ticks(*self).to_string().into()
        }
    }
    fn from_json(json: Value) -> Result<Self, DecodeError> {
        let time = json.as_str().and_then(|text| {
            if text.starts_with("9999-12-31") {
                Some(Timestamp::MAX)
            } else {
                text.parse().ok()
            }
        });
        time.ok_or_else(|| DecodeError::expected("a time as in 2026-01-31T12:00:00Z", &json))
    }
}

impl<T: Encoding> Encoding for Vec<T> {
    fn data_type() -> String {
        format!("{}[]", T::data_type())
    }
    fn null() -> Self {
        Vec::new()
    }
    fn to_json(&self) -> Value {
        self.iter().map(T::to_json).collect()
    }
    fn from_json(json: Value) -> Result<Self, DecodeError> {
        match json {
            Value::Array(items) => (items.into_iter().enumerate())
                .map(|(index, item)| decode(item).map_err(|e| e.within(&format!("[{index}]"))))
                .collect(),
            other => Err(DecodeError::expected("an array", &other)),
        }
    }
}

/// `None` is the null value.
impl<T: Encoding> Encoding for Option<T> {
    fn data_type() -> String {
        T::data_type()
    }
    fn null() -> Self {
        None
    }
    fn to_json(&self) -> Value {
        self.as_ref().map_or(Value::Null, T::to_json)
    }
    fn from_json(json: Value) -> Result<Self, DecodeError> {
        if json.is_null() {
            Ok(None)
        } else {
            T::from_json(json).map(Some)
        }
    }
}

/// Structures, together with what is needed to put them into a [`Variant`].
pub trait Structure: Encoding {
    /// Node id of the data type, as in `nsu=http://…;i=3008`.
    const TYPE_ID: &'static str;

    /// Fields as `(name, data type, optional)`.
    fn fields() -> Vec<(&'static str, String, bool)>;
}

pub(crate) fn object(json: Value) -> Result<Map<String, Value>, DecodeError> {
    match json {
        Value::Object(map) => Ok(map),
        other => Err(DecodeError::expected("an object", &other)),
    }
}

pub(crate) fn no_more_fields(map: &Map<String, Value>) -> Result<(), DecodeError> {
    match map.keys().next() {
        Some(name) => Err(DecodeError::new("unknown field").within(name)),
        None => Ok(()),
    }
}

/// Defines a structure with its names on the wire.
macro_rules! structure {
    (
        $(#[$doc:meta])*
        $name:ident = $data_type:literal, $type_id:expr;
        mandatory { $( $(#[$m_doc:meta])* $m:ident: $m_type:ty = $m_name:literal, )* }
        optional { $( $(#[$o_doc:meta])* $o:ident: $o_type:ty = $o_name:literal, )* }
    ) => {
        $(#[$doc])*
        #[derive(Debug, Clone, PartialEq)]
        #[non_exhaustive]
        pub struct $name {
            $( $(#[$m_doc])* pub $m: $m_type, )*
            $( $(#[$o_doc])* pub $o: Option<$o_type>, )*
        }

        impl Default for $name {
            fn default() -> Self {
                $name {
                    $( $m: $crate::machinery::encoding::Encoding::null(), )*
                    $( $o: None, )*
                }
            }
        }

        impl $crate::machinery::encoding::Encoding for $name {
            fn data_type() -> String {
                $data_type.into()
            }

            fn null() -> Self {
                Self::default()
            }

            fn to_json(&self) -> ::serde_json::Value {
                let mut map = ::serde_json::Map::new();
                $( map.insert($m_name.into(), self.$m.to_json()); )*
                $( if let Some(value) = &self.$o {
                    map.insert($o_name.into(), value.to_json());
                } )*
                map.into()
            }

            #[allow(unused_mut, unused_variables, unused_assignments)]
            fn from_json(
                json: ::serde_json::Value,
            ) -> Result<Self, $crate::machinery::encoding::DecodeError> {
                use $crate::machinery::encoding as encoding;
                let mut map = encoding::object(json)?;
                // Compact only: optional fields that exist, but were omitted
                // because of their default value.
                let mask: u32 = match map.remove("EncodingMask") {
                    Some(mask) => encoding::decode(mask).map_err(|e| e.within("EncodingMask"))?,
                    None => 0,
                };
                let mut bit = 1u32;
                let mut result = Self::default();
                $( if let Some(value) = map.remove($m_name) {
                    result.$m = encoding::decode(value).map_err(|e| e.within($m_name))?;
                } )*
                $(
                    result.$o = match map.remove($o_name) {
                        // null, as others may write a field without a value
                        Some(value) => {
                            encoding::decode(value).map_err(|e| e.within($o_name))?
                        }
                        None if mask & bit != 0 => Some(encoding::Encoding::null()),
                        None => None,
                    };
                    bit <<= 1;
                )*
                encoding::no_more_fields(&map)?;
                Ok(result)
            }
        }

        impl $crate::machinery::encoding::Structure for $name {
            const TYPE_ID: &'static str = $type_id;

            fn fields() -> Vec<(&'static str, String, bool)> {
                use $crate::machinery::encoding::Encoding;
                vec![
                    $( ($m_name, <$m_type>::data_type(), false), )*
                    $( ($o_name, <$o_type>::data_type(), true), )*
                ]
            }
        }
    };
}
pub(crate) use structure;

/// Defines an enumeration with its names on the wire.
macro_rules! enumeration {
    (
        $(#[$doc:meta])*
        $name:ident = $data_type:literal {
            $( $(#[$item_doc:meta])* $item:ident = $number:literal, )*
        }
    ) => {
        $(#[$doc])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Default)]
        pub enum $name {
            $( $(#[$item_doc])* $item = $number, )*
        }

        impl $name {
            /// All values.
            pub const ALL: &'static [$name] = &[$( $name::$item, )*];

            /// The value with this number.
            #[must_use]
            pub fn from_number(number: i32) -> Option<Self> {
                Self::ALL.iter().copied().find(|value| *value as i32 == number)
            }

            /// Name as in the specification.
            #[must_use]
            pub fn name(self) -> &'static str {
                match self {
                    $( $name::$item => stringify!($item), )*
                }
            }
        }

        impl $crate::machinery::encoding::Encoding for $name {
            fn data_type() -> String {
                $data_type.into()
            }

            fn null() -> Self {
                Self::default()
            }

            fn to_json(&self) -> ::serde_json::Value {
                format!("{}_{}", self.name(), *self as i32).into()
            }

            fn from_json(
                json: ::serde_json::Value,
            ) -> Result<Self, $crate::machinery::encoding::DecodeError> {
                $crate::machinery::encoding::enumeration_number(&json)
                    .and_then(Self::from_number)
                    .ok_or_else(|| {
                        $crate::machinery::encoding::DecodeError::new(format!(
                            "{json} is no {}", $data_type
                        ))
                    })
            }
        }
    };
}
pub(crate) use enumeration;

/// `Name_1` (verbose), `"1"` (verbose without a name) or `1` (compact).
pub(crate) fn enumeration_number(json: &Value) -> Option<i32> {
    match json {
        Value::String(text) => text.rsplit('_').next()?.parse().ok(),
        other => i32::try_from(other.as_i64()?).ok(),
    }
}

/// Text in one language.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default)]
pub struct LocalizedText {
    /// Language such as `en` or `de-CH`; empty if not specified.
    pub locale: String,
    /// The text.
    pub text: String,
}

impl LocalizedText {
    /// A text in the language `locale`.
    #[must_use]
    pub fn new(locale: impl Into<String>, text: impl Into<String>) -> Self {
        LocalizedText {
            locale: locale.into(),
            text: text.into(),
        }
    }
}

impl From<&str> for LocalizedText {
    fn from(text: &str) -> Self {
        LocalizedText::new("", text)
    }
}

impl Encoding for LocalizedText {
    fn data_type() -> String {
        "LocalizedText".into()
    }
    fn null() -> Self {
        Self::default()
    }
    fn to_json(&self) -> Value {
        let mut map = Map::new();
        for (name, value) in [("Locale", &self.locale), ("Text", &self.text)] {
            if !value.is_empty() {
                map.insert(name.into(), value.as_str().into());
            }
        }
        map.into()
    }
    fn from_json(json: Value) -> Result<Self, DecodeError> {
        let mut map = object(json)?;
        let mut field = |name| {
            decode(map.remove(name).unwrap_or_default()).map_err(|e: DecodeError| e.within(name))
        };
        let result = LocalizedText {
            locale: field("Locale")?,
            text: field("Text")?,
        };
        no_more_fields(&map)?;
        Ok(result)
    }
}

/// Built-in types that a [`Variant`] can be created from.
pub trait BuiltInType: Encoding {
    /// Number of the type in OPC 10000-6, table 1.
    const NUMBER: u8;
}

macro_rules! built_in {
    ($($rust:ty => $number:literal,)*) => {
        $( impl BuiltInType for $rust { const NUMBER: u8 = $number; } )*
    };
}

built_in! {
    bool => 1,
    u8 => 3,
    i16 => 4,
    u16 => 5,
    i32 => 6,
    u32 => 7,
    i64 => 8,
    u64 => 9,
    f64 => 11,
    String => 12,
    Timestamp => 13,
    LocalizedText => 21,
}

const VARIANT: u8 = 24;
const EXTENSION_OBJECT: u8 = 22;

/// A value of any OPC UA type, scalar or array, that remembers its type.
///
/// ```
/// use woopsa::machinery::Variant;
///
/// let duration = Variant::from(12.5);
/// assert_eq!(duration.get::<f64>()?, 12.5);
/// # Ok::<(), woopsa::WoopsaError>(())
/// ```
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Variant {
    built_in_type: u8,
    value: Value,
    dimensions: Vec<u32>,
}

impl Variant {
    /// A value of the built-in type with this number (OPC 10000-6, table 1),
    /// given in verbose JSON. An array holds many values of the type.
    pub fn new(built_in_type: u8, value: Value) -> Result<Self, DecodeError> {
        let value = match (built_in_type, value) {
            // as text, but numbers are accepted, too
            (8 | 9, Value::Number(number)) => number.to_string().into(),
            (8 | 9, Value::Array(items)) => (items.into_iter())
                .map(|item| match item {
                    Value::Number(number) => number.to_string().into(),
                    other => other,
                })
                .collect(),
            (_, value) => value,
        };
        match &value {
            Value::Null if built_in_type == 0 => {}
            Value::Array(items) => {
                for (index, item) in items.iter().enumerate() {
                    check(built_in_type, item).map_err(|e| e.within(&format!("[{index}]")))?;
                }
            }
            _ if built_in_type == VARIANT => {
                return Err(DecodeError::new(
                    "a Variant holds Variants only as an array",
                ));
            }
            scalar => check(built_in_type, scalar)?,
        }
        Ok(Variant {
            built_in_type,
            value,
            dimensions: Vec::new(),
        })
    }

    /// A structure.
    #[must_use]
    pub fn structure<T: Structure>(value: &T) -> Self {
        Variant {
            built_in_type: EXTENSION_OBJECT,
            value: extension_object(value),
            dimensions: Vec::new(),
        }
    }

    /// An array of structures.
    #[must_use]
    pub fn structures<T: Structure>(values: &[T]) -> Self {
        Variant {
            built_in_type: EXTENSION_OBJECT,
            value: values.iter().map(extension_object).collect(),
            dimensions: Vec::new(),
        }
    }

    /// Whether there is no value.
    #[must_use]
    pub fn is_null(&self) -> bool {
        self.value.is_null()
    }

    /// Number of the built-in type (OPC 10000-6, table 1); 0 if null.
    #[must_use]
    pub fn built_in_type(&self) -> u8 {
        self.built_in_type
    }

    /// The value in verbose JSON.
    #[must_use]
    pub fn value(&self) -> &Value {
        &self.value
    }

    /// Lengths of a multidimensional array, whose value is one flat list.
    #[must_use]
    pub fn dimensions(&self) -> &[u32] {
        &self.dimensions
    }

    /// The value as a Rust type, which has to match: `f64` reads a `Double`,
    /// `Vec<String>` an array of `String`.
    pub fn get<T: Encoding>(&self) -> Result<T, DecodeError> {
        T::from_json(self.value.clone())
    }

    /// Any number as `f64`.
    #[must_use]
    pub fn as_f64(&self) -> Option<f64> {
        match self.built_in_type {
            2..=7 | 10 | 11 => self.get().ok(),
            8 | 9 => self.value.as_str()?.parse().ok(),
            _ => None,
        }
    }

    /// The structure, if it is a `T`.
    pub fn get_structure<T: Structure>(&self) -> Result<T, DecodeError> {
        from_extension_object(self.value.clone())
    }

    /// The array of structures, if they are `T`s.
    pub fn get_structures<T: Structure>(&self) -> Result<Vec<T>, DecodeError> {
        let items: &[Value] = self.value.as_array().map_or(&[], |items| items);
        items.iter().cloned().map(from_extension_object).collect()
    }
}

fn extension_object<T: Structure>(value: &T) -> Value {
    let mut map = Map::from_iter([("UaTypeId".to_string(), T::TYPE_ID.into())]);
    if let Value::Object(fields) = value.to_json() {
        map.extend(fields);
    }
    map.into()
}

fn from_extension_object<T: Structure>(json: Value) -> Result<T, DecodeError> {
    let mut map = object(json)?;
    match map.remove("UaTypeId") {
        Some(Value::String(id)) if id == T::TYPE_ID => T::from_json(map.into()),
        id => Err(DecodeError::new(format!(
            "the structure is no {}, but {}",
            T::data_type(),
            id.unwrap_or_default()
        ))),
    }
}

/// Whether `value` is a scalar of the type, so that it can be turned into the
/// binary encoding later on.
fn check(built_in_type: u8, value: &Value) -> Result<(), DecodeError> {
    fn is<T: Encoding>(value: &Value) -> Result<(), DecodeError> {
        T::from_json(value.clone()).map(|_| ())
    }
    match built_in_type {
        1 => is::<bool>(value),
        2 => match value.as_i64() {
            Some(-128..=127) => Ok(()),
            _ => Err(DecodeError::expected("SByte", value)),
        },
        3 => is::<u8>(value),
        4 => is::<i16>(value),
        5 => is::<u16>(value),
        6 => is::<i32>(value),
        7 => is::<u32>(value),
        8 => is::<i64>(value),
        9 => is::<u64>(value),
        10 | 11 => is::<f64>(value),
        13 => is::<Timestamp>(value),
        // strings, and types that are written as one; null is allowed
        12 | 14..=18 | 20 => match value {
            Value::Null => Ok(()),
            _ => is::<String>(value),
        },
        21 if !value.is_null() => is::<LocalizedText>(value),
        VARIANT => decode::<Variant>(value.clone()).map(|_| ()),
        19 | 21..=23 | 25 => match value {
            Value::Null | Value::Object(_) => Ok(()),
            _ => Err(DecodeError::expected("an object", value)),
        },
        _ => Err(DecodeError::new(format!(
            "there is no built-in type {built_in_type}"
        ))),
    }
}

impl<T: BuiltInType> From<T> for Variant {
    fn from(value: T) -> Self {
        Variant {
            built_in_type: T::NUMBER,
            value: value.to_json(),
            dimensions: Vec::new(),
        }
    }
}

impl<T: BuiltInType> From<Vec<T>> for Variant {
    fn from(values: Vec<T>) -> Self {
        Variant {
            built_in_type: T::NUMBER,
            value: values.to_json(),
            dimensions: Vec::new(),
        }
    }
}

impl From<&str> for Variant {
    fn from(text: &str) -> Self {
        text.to_string().into()
    }
}

impl Encoding for Variant {
    fn data_type() -> String {
        "BaseDataType".into()
    }
    fn null() -> Self {
        Self::default()
    }
    fn to_json(&self) -> Value {
        if self.built_in_type == 0 {
            return Value::Null;
        }
        let mut json = json!({"UaType": self.built_in_type, "Value": self.value});
        if !self.dimensions.is_empty() {
            json["Dimensions"] = self.dimensions.to_json();
        }
        json
    }
    fn from_json(json: Value) -> Result<Self, DecodeError> {
        if json.is_null() {
            return Ok(Self::null());
        }
        let mut map = object(json)?;
        let number: u16 = decode(map.remove("UaType").unwrap_or_default())
            .map_err(|e: DecodeError| e.within("UaType"))?;
        let value = map.remove("Value").unwrap_or_default();
        let dimensions: Vec<u32> = decode(map.remove("Dimensions").unwrap_or_default())
            .map_err(|e: DecodeError| e.within("Dimensions"))?;
        no_more_fields(&map)?;
        let mut variant = if value.is_null() {
            // A null value is null, whatever its type would have been.
            Variant::null()
        } else {
            let number = u8::try_from(number).unwrap_or(u8::MAX);
            Variant::new(number, value).map_err(|e| e.within("Value"))?
        };
        if !dimensions.is_empty() {
            let length = variant.value.as_array().map(Vec::len);
            let product =
                (dimensions.iter()).try_fold(1usize, |product, n| product.checked_mul(*n as usize));
            if length.is_none() || length != product {
                return Err(DecodeError::new("does not fit the value").within("Dimensions"));
            }
            variant.dimensions = dimensions;
        }
        Ok(variant)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn same<T: Encoding + PartialEq + fmt::Debug>(value: T, json: Value) {
        assert_eq!(value.to_json(), json);
        assert_eq!(T::from_json(json).unwrap(), value);
    }

    #[test]
    fn built_in_types_follow_the_specification() {
        same(-3i16, json!(-3));
        same(u64::MAX, json!("18446744073709551615"));
        same(i64::MIN, json!("-9223372036854775808"));
        same(0.1, json!(0.1));
        same(f64::NEG_INFINITY, json!("-Infinity"));
        assert!(f64::from_json(json!("NaN")).unwrap().is_nan());
        assert!(u16::from_json(json!(65_536)).is_err());
        assert!(u16::from_json(json!("1")).is_err());
        assert!(i32::from_json(json!(1.5)).is_err());
        same(
            LocalizedText::new("de", "Grüße"),
            json!({"Locale": "de", "Text": "Grüße"}),
        );
        same(LocalizedText::from("x"), json!({"Text": "x"}));
    }

    #[test]
    fn times_keep_100_nanoseconds_and_the_limits() {
        let time: Timestamp = "2026-12-29T10:00:00.123456789Z".parse().unwrap();
        assert_eq!(time.to_json(), json!("2026-12-29T10:00:00.1234567Z"));
        let before_1970: Timestamp = "1969-12-31T23:59:59.99999995Z".parse().unwrap();
        assert_eq!(before_1970.to_json(), json!("1969-12-31T23:59:59.9999999Z"));
        same(<Timestamp as Encoding>::null(), json!(EARLIEST));
        same(Timestamp::MAX, json!(LATEST));
        assert!(Timestamp::from_json(json!("tomorrow")).is_err());
    }

    #[test]
    fn variants_keep_and_check_their_type() {
        same(Variant::from(5i16), json!({"UaType": 4, "Value": 5}));
        same(
            Variant::from(vec![1.5, 2.0]),
            json!({"UaType": 11, "Value": [1.5, 2.0]}),
        );
        same(Variant::null(), Value::Null);
        same(
            Variant::new(24, json!([{"UaType": 1, "Value": true}, null])).unwrap(),
            json!({"UaType": 24, "Value": [{"UaType": 1, "Value": true}, null]}),
        );
        for wrong in [
            json!({"UaType": 1, "Value": 1}),
            json!({"UaType": 3, "Value": 256}),
            json!({"UaType": 6, "Value": [1, "2"]}),
            json!({"UaType": 26, "Value": 1}),
            json!({"UaType": 281, "Value": true}),
            json!({"UaType": 24, "Value": {"UaType": 1, "Value": true}}),
            json!({"UaType": 6, "Value": [1, 2, 3], "Dimensions": [2, 2]}),
            json!({"UaType": 6, "Value": 1, "Unit": "m"}),
        ] {
            assert!(Variant::from_json(wrong.clone()).is_err(), "{wrong}");
        }
        let matrix = json!({"UaType": 6, "Value": [1, 2, 3, 4], "Dimensions": [2, 2]});
        assert_eq!(
            Variant::from_json(matrix.clone()).unwrap().to_json(),
            matrix
        );
        assert_eq!(Variant::from(7u64).as_f64(), Some(7.0));
        assert_eq!(Variant::from("7").as_f64(), None);
    }

    #[test]
    fn errors_name_the_place() {
        let error = Vec::<Variant>::from_json(json!([null, {"UaType": 1, "Value": 1}]));
        assert_eq!(
            error.unwrap_err().to_string(),
            "[1].Value: expected true or false, found 1"
        );
    }
}
