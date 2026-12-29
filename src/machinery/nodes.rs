//! Helpers to build the WOOPSA objects of a machine.

use std::collections::HashMap;
use std::sync::Arc;

use serde_json::Value;

use super::encoding::{DecodeError, Encoding, decode};
use crate::error::WoopsaError;
use crate::node::ArgumentInfo;
use crate::object::WoopsaObject;
use crate::value::{WoopsaValue, WoopsaValueType};

pub(crate) fn json_value(json: &Value) -> WoopsaValue {
    WoopsaValue::new_unchecked(json.to_string(), WoopsaValueType::JsonData)
}

pub(crate) fn encoded(value: &impl Encoding) -> WoopsaValue {
    json_value(&value.to_json())
}

/// Reads a `JsonData` value; `null` means the default.
#[cfg(feature = "client")]
pub(crate) fn decoded<T: Encoding>(value: &WoopsaValue) -> Result<T, WoopsaError> {
    Ok(decode(value.as_json()?)?)
}

/// Clients cannot read more than 128 levels, and lists and events add some.
const MAX_DEPTH: usize = 100;

fn is_flatter(json: &Value, depth: usize) -> bool {
    let deeper = |json| depth > 0 && is_flatter(json, depth - 1);
    match json {
        Value::Array(items) => items.iter().all(deeper),
        Value::Object(fields) => fields.values().all(deeper),
        _ => true,
    }
}

/// Arguments of a method call.
pub(crate) struct Arguments<'a>(&'a HashMap<String, WoopsaValue>);

impl Arguments<'_> {
    fn value(&self, name: &str) -> Result<&WoopsaValue, WoopsaError> {
        (self.0.get(name))
            .ok_or_else(|| WoopsaError::invalid_operation(format!("Missing argument {name}")))
    }

    pub(crate) fn json<T: Encoding>(&self, name: &str) -> Result<T, WoopsaError> {
        let json = self.value(name)?.as_json()?;
        if !is_flatter(&json, MAX_DEPTH) {
            let error = DecodeError::new(format!("more than {MAX_DEPTH} levels are not supported"));
            return Err(error.within(name).into());
        }
        let value = decode(json);
        Ok(value.map_err(|e: DecodeError| e.within(name))?)
    }

    pub(crate) fn text(&self, name: &str) -> Result<&str, WoopsaError> {
        self.value(name).map(WoopsaValue::as_text)
    }

    /// An integer in the range of `T`.
    pub(crate) fn integer<T: TryFrom<i64>>(&self, name: &str) -> Result<T, WoopsaError> {
        let number = self.value(name)?.as_i64()?;
        T::try_from(number).map_err(|_| {
            WoopsaError::invalid_operation(format!("Argument {name} is out of range: {number}"))
        })
    }
}

impl WoopsaObject {
    pub(crate) fn getter(
        &mut self,
        name: &str,
        value_type: WoopsaValueType,
        getter: impl Fn() -> Result<WoopsaValue, WoopsaError> + Send + Sync + 'static,
    ) {
        self.add_property_fallible(name, value_type, Box::new(getter));
    }

    pub(crate) fn method(
        &mut self,
        name: &str,
        return_type: WoopsaValueType,
        arguments: &[(&str, WoopsaValueType)],
        handler: impl Fn(Arguments<'_>) -> Result<WoopsaValue, WoopsaError> + Send + Sync + 'static,
    ) {
        let infos = (arguments.iter())
            .map(|(name, value_type)| ArgumentInfo {
                name: (*name).to_string(),
                value_type: *value_type,
            })
            .collect();
        let handler = Arc::new(move |arguments: &HashMap<_, _>| handler(Arguments(arguments)));
        self.add_method(name, return_type, infos, handler);
    }
}
