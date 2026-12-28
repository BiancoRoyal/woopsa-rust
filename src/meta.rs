//! JSON serialization of WOOPSA responses, mirroring the C# reference byte-for-byte.
//!
//! Emits: verb results (meta object names, property/method metadata), the
//! value envelope `{"Value":…,"Type":"…"[,"TimeStamp":"…"]}` and the error
//! envelope. Field order, quoting and type semantics follow `WoopsaFormat.cs`.

use serde_json::{Value, json};

use crate::node::WoopsaNode;
use crate::value::{WoopsaValue, timestamp_to_wire};

/// Meta result of one node. Follows the C# `MetadataObject`/`MetadataContainer`
/// layouts: `Name`+`Items` always; `Properties`/`Methods` only when present.
fn meta_object(node: &dyn WoopsaNode) -> Value {
    let items: Vec<Value> = node.item_names().into_iter().map(Value::String).collect();

    let mut result = json!({
        "Name": node.name(),
        "Items": items,
    });

    if !node.property_names().is_empty() {
        let properties: Vec<Value> = node
            .property_names()
            .into_iter()
            .filter_map(|name| node.property_meta(&name))
            .map(|p| {
                json!({
                    "Name": p.name,
                    "Type": p.value_type.as_str(),
                    "ReadOnly": p.read_only,
                })
            })
            .collect();
        result["Properties"] = Value::Array(properties);
    }
    if !node.method_names().is_empty() {
        let methods: Vec<Value> = node
            .method_names()
            .into_iter()
            .filter_map(|name| node.method_meta(&name))
            .map(|m| {
                json!({
                    "Name": m.name,
                    "ReturnType": m.return_type.as_str(),
                    "ArgumentInfos": m.argument_infos.iter().map(|a| json!({
                        "Name": a.name,
                        "Type": a.value_type.as_str(),
                    })).collect::<Vec<Value>>(),
                })
            })
            .collect();
        result["Methods"] = Value::Array(methods);
    }
    result
}

/// `meta` verb result.
#[must_use]
pub fn meta_result(node: &dyn WoopsaNode) -> Value {
    meta_object(node)
}

/// Value envelope per `ValueFormat{NoDate,WithDate}`:
/// `{"Value":…,"Type":"…"}` — quoted per
/// [`crate::value::WoopsaValueType::is_quoted_on_wire`], plus `"TimeStamp"`
/// (ISO-8601) when the value carries one.
#[must_use]
pub fn value_result(value: &WoopsaValue) -> Value {
    let wire_value = if value.value_type().is_quoted_on_wire() {
        Value::String(value.as_text().to_string())
    } else {
        // Raw JSON: number/bool/json — re-parse the text so formatting matches
        serde_json::from_str(value.as_text())
            .unwrap_or_else(|_| Value::String(value.as_text().to_string()))
    };

    let mut result = json!({
        "Value": wire_value,
        "Type": value.value_type().as_str(),
    });
    if let Some(ts) = value.timestamp() {
        result["TimeStamp"] = Value::String(timestamp_to_wire(&ts));
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::object::WoopsaObject;
    use crate::value::WoopsaValueType;
    use std::sync::Arc;

    fn station() -> WoopsaObject {
        let mut station = WoopsaObject::new("WeatherStation");
        station.add_property_const("Temperature", 24.2.into());
        station.add_property_readonly("City", WoopsaValueType::Text, Box::new(|| "Geneva".into()));
        let mut thermostat = WoopsaObject::new("Thermostat");
        thermostat.add_property_const("SetPoint", 24.0.into());
        station.add_item(Arc::new(thermostat));
        station
    }

    #[test]
    fn meta_matches_reference_layout() {
        let node = station();
        let meta = meta_result(&node);
        assert_eq!(meta["Name"], "WeatherStation");
        assert_eq!(meta["Items"], serde_json::json!(["Thermostat"]));
        assert_eq!(
            meta["Properties"],
            serde_json::json!([
                {"Name": "Temperature", "Type": "Real", "ReadOnly": true},
                {"Name": "City", "Type": "Text", "ReadOnly": true},
            ])
        );
        // object without methods omits the key (C# MetadataContainer path)
        assert!(meta.get("Methods").is_none());
    }

    #[test]
    fn value_envelopes_match_reference() {
        let v: WoopsaValue = 24.2.into();
        assert_eq!(
            value_result(&v).to_string(),
            r#"{"Value":24.2,"Type":"Real"}"#
        );
        let v: WoopsaValue = 430i64.into();
        assert_eq!(
            value_result(&v).to_string(),
            r#"{"Value":430,"Type":"Integer"}"#
        );
        let v: WoopsaValue = true.into();
        assert_eq!(
            value_result(&v).to_string(),
            r#"{"Value":true,"Type":"Logical"}"#
        );
        let v: WoopsaValue = "Geneva".into();
        assert_eq!(
            value_result(&v).to_string(),
            r#"{"Value":"Geneva","Type":"Text"}"#
        );
        let v = WoopsaValue::null();
        assert_eq!(
            value_result(&v).to_string(),
            r#"{"Value":"","Type":"Null"}"#
        );
        let v = WoopsaValue::from(std::time::Duration::from_millis(1500));
        assert_eq!(
            value_result(&v).to_string(),
            r#"{"Value":1.5,"Type":"TimeSpan"}"#
        );
    }

    #[test]
    fn timestamped_value_includes_time_stamp() {
        use chrono::Utc;
        let now = Utc::now();
        let v: WoopsaValue = 1.into();
        let v = v.with_timestamp(now);
        let json = value_result(&v);
        assert!(json.get("TimeStamp").is_some());
    }
}
