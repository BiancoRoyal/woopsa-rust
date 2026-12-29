//! The server-side object-model contract.
//!
//! The WOOPSA specification describes an interface hierarchy
//! (`IWoopsaElement` → `IWoopsaContainer`/`IWoopsaObject`), but on the wire only
//! flat JSON exists and only objects are ever instantiated. In Rust the whole
//! hierarchy therefore collapses into **one trait**: name, items, properties and
//! methods, all addressed by name. A parent/`Owner` back-reference is not needed —
//! paths are resolved top-down from the root (see `woopsa::server`).

use std::collections::HashMap;
use std::sync::Arc;

use crate::error::WoopsaError;
use crate::value::{WoopsaValue, WoopsaValueType};

/// Static metadata of a property, as published by the `meta` verb.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PropertyMeta {
    /// Property name.
    pub name: String,
    /// Value type of the property.
    pub value_type: WoopsaValueType,
    /// Whether write attempts are rejected with `WoopsaInvalidOperationException`.
    pub read_only: bool,
}

/// Metadata of a single method argument, as published by the `meta` verb.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArgumentInfo {
    /// Argument name (named arguments on the wire).
    pub name: String,
    /// Value type of the argument.
    pub value_type: WoopsaValueType,
}

/// Static metadata of a method, as published by the `meta` verb.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MethodMeta {
    /// Method name.
    pub name: String,
    /// Return type (Null for void methods).
    pub return_type: WoopsaValueType,
    /// Named argument definitions, in declaration order.
    pub argument_infos: Vec<ArgumentInfo>,
}

/// Type of a property getter closure.
pub type Getter = Box<dyn Fn() -> WoopsaValue + Send + Sync>;
/// Type of a property getter closure that may have no value to return.
pub type FallibleGetter = Box<dyn Fn() -> Result<WoopsaValue, WoopsaError> + Send + Sync>;
/// Type of a property setter closure. Returns the value that was applied, e.g.
/// the clamped one: the client receives it as the answer to `write`.
pub type Setter = Box<dyn Fn(WoopsaValue) -> Result<WoopsaValue, WoopsaError> + Send + Sync>;

/// The collapsed WOOPSA object-model contract.
///
/// Implement this for your own types to expose them through a WOOPSA server —
/// **without inheritance**: a plain Rust struct plus accessor closures is enough
/// (see `examples/weather_station.rs`). The default dynamic tree implementation
/// [`crate::object::WoopsaObject`] covers the classic build-a-tree-at-startup case.
pub trait WoopsaNode: Send + Sync {
    /// Element name (must be unique within its parent).
    fn name(&self) -> &str;

    /// Names of child items (containers), in insertion order.
    fn item_names(&self) -> Vec<String>;

    /// Child item by name.
    fn item(&self, name: &str) -> Option<Arc<dyn WoopsaNode>>;

    /// Names of properties, in insertion order.
    fn property_names(&self) -> Vec<String>;

    /// Read a property value.
    fn read_property(&self, name: &str) -> Result<WoopsaValue, WoopsaError>;

    /// Static metadata of a property.
    fn property_meta(&self, name: &str) -> Option<PropertyMeta>;

    /// Write a property value (checked against the declared type beforehand).
    fn write_property(&self, name: &str, value: WoopsaValue) -> Result<WoopsaValue, WoopsaError>;

    /// Names of methods, in insertion order.
    fn method_names(&self) -> Vec<String>;

    /// Static metadata of a method.
    fn method_meta(&self, name: &str) -> Option<MethodMeta>;

    /// Invoke a method with named arguments (validated beforehand).
    fn invoke_method(
        &self,
        name: &str,
        arguments: &HashMap<String, WoopsaValue>,
    ) -> Result<WoopsaValue, WoopsaError>;
}
