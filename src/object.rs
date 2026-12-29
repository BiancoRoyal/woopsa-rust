//! Default dynamic-tree implementation of [`WoopsaNode`].
//!
//! Built at startup, then shared as `Arc<WoopsaObject>` (interior mutability via
//! `RwLock` where dynamic behaviour is needed, closures for live values). The
//! subscription service and multi-request handler extend this type.

use std::collections::HashMap;
use std::sync::Arc;

use crate::error::WoopsaError;
use crate::node::{
    ArgumentInfo, FallibleGetter, Getter, MethodMeta, PropertyMeta, Setter, WoopsaNode,
};
use crate::value::{WoopsaValue, WoopsaValueType};

/// Method handler closure: receives named arguments, returns a value.
pub type MethodHandler =
    Arc<dyn Fn(&HashMap<String, WoopsaValue>) -> Result<WoopsaValue, WoopsaError> + Send + Sync>;

/// A dynamic WOOPSA object: ordered items, properties and methods.
#[derive(Default)]
pub struct WoopsaObject {
    name: String,
    items: Vec<Arc<dyn WoopsaNode>>,
    properties: Vec<Property>,
    methods: Vec<Method>,
}

struct Property {
    meta: PropertyMeta,
    getter: FallibleGetter,
    setter: Option<Setter>,
}

struct Method {
    meta: MethodMeta,
    handler: MethodHandler,
}

impl WoopsaObject {
    /// New, empty object.
    #[must_use]
    pub fn new(name: impl Into<String>) -> Self {
        WoopsaObject {
            name: name.into(),
            items: Vec::new(),
            properties: Vec::new(),
            methods: Vec::new(),
        }
    }

    /// New root object (empty name, as in the C# demo server: `new WoopsaObject(null, "")`).
    #[must_use]
    pub fn root() -> Self {
        WoopsaObject::new("")
    }

    /// Add a child item; replaces an existing item of the same name.
    pub fn add_item(&mut self, item: Arc<dyn WoopsaNode>) {
        let name = item.name().to_string();
        self.items.retain(|i| i.name() != name);
        self.items.push(item);
    }

    /// Add a read/write property backed by getter and setter closures.
    pub fn add_property(
        &mut self,
        name: impl Into<String>,
        value_type: WoopsaValueType,
        getter: Getter,
        setter: Setter,
    ) {
        let name = name.into();
        self.properties.retain(|p| p.meta.name != name);
        self.properties.push(Property {
            meta: PropertyMeta {
                name,
                value_type,
                read_only: false,
            },
            getter: Box::new(move || Ok(getter())),
            setter: Some(setter),
        });
    }

    /// Add a read-only property backed by a getter closure.
    pub fn add_property_readonly(
        &mut self,
        name: impl Into<String>,
        value_type: WoopsaValueType,
        getter: Getter,
    ) {
        self.add_property_fallible(name, value_type, Box::new(move || Ok(getter())));
    }

    /// Add a read-only property whose value may be unavailable: clients get
    /// the error instead of an outdated value.
    pub fn add_property_fallible(
        &mut self,
        name: impl Into<String>,
        value_type: WoopsaValueType,
        getter: FallibleGetter,
    ) {
        let name = name.into();
        self.properties.retain(|p| p.meta.name != name);
        self.properties.push(Property {
            meta: PropertyMeta {
                name,
                value_type,
                read_only: true,
            },
            getter,
            setter: None,
        });
    }

    /// Like [`add_property_fallible`](Self::add_property_fallible), but clients
    /// can also write the property.
    pub fn add_writable_property_fallible(
        &mut self,
        name: impl Into<String>,
        value_type: WoopsaValueType,
        getter: FallibleGetter,
        setter: Setter,
    ) {
        self.add_property_fallible(name, value_type, getter);
        if let Some(property) = self.properties.last_mut() {
            property.meta.read_only = false;
            property.setter = Some(setter);
        }
    }

    /// Add a constant property (read-only, always returns the same value).
    pub fn add_property_const(&mut self, name: impl Into<String>, value: WoopsaValue) {
        let value_type = value.value_type();
        let value = Arc::new(value);
        let getter = Box::new(move || (*value).clone());
        self.add_property_readonly(name, value_type, getter);
    }

    /// Add a method backed by a handler closure.
    pub fn add_method(
        &mut self,
        name: impl Into<String>,
        return_type: WoopsaValueType,
        argument_infos: Vec<ArgumentInfo>,
        handler: MethodHandler,
    ) {
        let name = name.into();
        self.methods.retain(|m| m.meta.name != name);
        self.methods.push(Method {
            meta: MethodMeta {
                name,
                return_type,
                argument_infos,
            },
            handler,
        });
    }

    /// Property metadata by name.
    #[must_use]
    pub fn property_meta_by_name(&self, name: &str) -> Option<PropertyMeta> {
        self.properties
            .iter()
            .find(|p| p.meta.name == name)
            .map(|p| p.meta.clone())
    }

    /// Method metadata by name.
    #[must_use]
    pub fn method_meta_by_name(&self, name: &str) -> Option<MethodMeta> {
        self.methods
            .iter()
            .find(|m| m.meta.name == name)
            .map(|m| m.meta.clone())
    }
}

impl WoopsaNode for WoopsaObject {
    fn name(&self) -> &str {
        &self.name
    }

    fn item_names(&self) -> Vec<String> {
        self.items.iter().map(|i| i.name().to_string()).collect()
    }

    fn item(&self, name: &str) -> Option<Arc<dyn WoopsaNode>> {
        self.items.iter().find(|i| i.name() == name).cloned()
    }

    fn property_names(&self) -> Vec<String> {
        self.properties
            .iter()
            .map(|p| p.meta.name.clone())
            .collect()
    }

    fn property_meta(&self, name: &str) -> Option<PropertyMeta> {
        self.property_meta_by_name(name)
    }

    fn read_property(&self, name: &str) -> Result<WoopsaValue, WoopsaError> {
        match self.properties.iter().find(|p| p.meta.name == name) {
            Some(p) => (p.getter)(),
            None => Err(WoopsaError::not_found(name)),
        }
    }

    fn write_property(&self, name: &str, value: WoopsaValue) -> Result<WoopsaValue, WoopsaError> {
        match self.properties.iter().find(|p| p.meta.name == name) {
            Some(p) => match &p.setter {
                Some(setter) => setter(value),
                None => Err(WoopsaError::invalid_operation(format!(
                    "Cannot write a read-only Woopsa property {name}"
                ))),
            },
            None => Err(WoopsaError::not_found(name)),
        }
    }

    fn method_names(&self) -> Vec<String> {
        self.methods.iter().map(|m| m.meta.name.clone()).collect()
    }

    fn method_meta(&self, name: &str) -> Option<MethodMeta> {
        self.method_meta_by_name(name)
    }

    fn invoke_method(
        &self,
        name: &str,
        arguments: &HashMap<String, WoopsaValue>,
    ) -> Result<WoopsaValue, WoopsaError> {
        match self.methods.iter().find(|m| m.meta.name == name) {
            Some(m) => (m.handler)(arguments),
            None => Err(WoopsaError::not_found(name)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn weather() -> WoopsaObject {
        let mut station = WoopsaObject::new("WeatherStation");
        station.add_property_const("Temperature", 24.2.into());
        station.add_property_readonly("City", WoopsaValueType::Text, Box::new(|| "Geneva".into()));
        let altitude = Arc::new(std::sync::Mutex::new(430i64));
        let reader = Arc::clone(&altitude);
        let writer = Arc::clone(&altitude);
        station.add_property(
            "Altitude",
            WoopsaValueType::Integer,
            Box::new(move || (*reader.lock().unwrap()).into()),
            Box::new(move |v| {
                let mut g = writer.lock().unwrap();
                *g = v.as_i64()?;
                Ok(v)
            }),
        );
        let mut thermostat = WoopsaObject::new("Thermostat");
        thermostat.add_property_const("SetPoint", 24.0.into());
        station.add_item(Arc::new(thermostat));
        station
    }

    #[test]
    fn builds_tree_and_reads() {
        let root = weather();
        assert_eq!(root.name(), "WeatherStation");
        assert_eq!(root.item_names(), vec!["Thermostat"]);
        assert_eq!(
            root.property_names(),
            vec!["Temperature", "City", "Altitude"]
        );
        let t = root.read_property("Temperature").unwrap();
        assert_eq!(t.as_text(), "24.2");
        assert_eq!(t.value_type(), WoopsaValueType::Real);
        assert_eq!(root.read_property("City").unwrap().as_text(), "Geneva");
        assert_eq!(root.read_property("Altitude").unwrap().as_text(), "430");
    }

    #[test]
    fn write_round_trip_and_readonly_rejected() {
        let root = weather();
        let written = WoopsaNode::write_property(&root, "Altitude", 500.into()).unwrap();
        assert_eq!(written.as_text(), "500");
        assert_eq!(root.read_property("Altitude").unwrap().as_text(), "500");
        let err = WoopsaNode::write_property(&root, "City", "Bern".into()).unwrap_err();
        assert!(matches!(err, WoopsaError::InvalidOperation(_)));
        let err = WoopsaNode::write_property(&root, "Nope", 1.into()).unwrap_err();
        assert!(matches!(err, WoopsaError::NotFound(_)));
    }

    #[test]
    fn a_getter_can_report_that_there_is_no_value() {
        let mut sensor = WoopsaObject::new("Sensor");
        sensor.add_property_fallible(
            "Temperature",
            WoopsaValueType::Real,
            Box::new(|| Err(WoopsaError::other("the sensor does not answer"))),
        );
        let error = sensor.read_property("Temperature").unwrap_err();
        assert!(error.to_string().contains("does not answer"));
        assert!(sensor.property_meta("Temperature").unwrap().read_only);
    }

    #[test]
    fn nested_items_resolve() {
        let root = weather();
        let thermostat = root.item("Thermostat").unwrap();
        assert_eq!(thermostat.name(), "Thermostat");
        assert_eq!(
            WoopsaNode::read_property(&*thermostat, "SetPoint")
                .unwrap()
                .as_text(),
            "24"
        );
    }
}
