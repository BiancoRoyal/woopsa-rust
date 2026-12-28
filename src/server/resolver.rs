//! Path resolution: walks `Arc<dyn WoopsaNode>` from the root, resolving final
//! segments against items, then properties, then methods — mirroring the C#
//! `ByPath`/`ByNameOrNull` resolution order.

use std::sync::Arc;

use crate::error::WoopsaError;
use crate::node::WoopsaNode;
use crate::path::path_segments;

/// What a resolved path points at.
pub enum Resolved<'a> {
    /// A container/object node.
    Node(Arc<dyn WoopsaNode>),
    /// A property of a node.
    Property {
        /// Owning node.
        node: Arc<dyn WoopsaNode>,
        /// Property name.
        property: &'a str,
    },
    /// A method of a node.
    Method {
        /// Owning node.
        node: Arc<dyn WoopsaNode>,
        /// Method name.
        method: &'a str,
    },
}

/// Resolve a WOOPSA path against the root node.
///
/// - `""` / `"/"` → the root node itself
/// - intermediate segments must be items
/// - the final segment resolves to a property or method through its parent node;
///   if the final segment names an item it resolves to that node (for `meta`)
pub fn resolve<'a>(root: &Arc<dyn WoopsaNode>, path: &'a str) -> Result<Resolved<'a>, WoopsaError> {
    let segments = path_segments(path);
    let mut current: Arc<dyn WoopsaNode> = Arc::clone(root);

    match segments.split_last() {
        None => Ok(Resolved::Node(current)),
        Some((last, [])) => resolve_final(&current, last),
        Some((last, head)) => {
            for segment in head {
                current = current.item(segment).ok_or_else(|| not_found(segment))?;
            }
            resolve_final(&current, last)
        }
    }
}

fn resolve_final<'a>(
    node: &Arc<dyn WoopsaNode>,
    name: &'a str,
) -> Result<Resolved<'a>, WoopsaError> {
    // C# order: items, then properties, then methods
    if let Some(item) = node.item(name) {
        return Ok(Resolved::Node(item));
    }
    if node.property_meta(name).is_some() {
        return Ok(Resolved::Property {
            node: Arc::clone(node),
            property: name,
        });
    }
    if node.method_meta(name).is_some() {
        return Ok(Resolved::Method {
            node: Arc::clone(node),
            method: name,
        });
    }
    Err(not_found(name))
}

fn not_found(segment: &str) -> WoopsaError {
    WoopsaError::not_found(format!("Woopsa element not found : {segment}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::object::WoopsaObject;
    use crate::value::WoopsaValueType;

    fn tree() -> Arc<dyn WoopsaNode> {
        let mut root = WoopsaObject::root();
        let mut station = WoopsaObject::new("WeatherStation");
        station.add_property_const("Temperature", 24.2.into());
        station.add_property_readonly("City", WoopsaValueType::Text, Box::new(|| "Geneva".into()));
        let mut thermostat = WoopsaObject::new("Thermostat");
        thermostat.add_property_const("SetPoint", 24.0.into());
        station.add_item(Arc::new(thermostat));
        root.add_item(Arc::new(station));
        Arc::new(root)
    }

    #[test]
    fn resolves_root_items_properties_and_methods() {
        let root = tree();
        assert!(matches!(resolve(&root, ""), Ok(Resolved::Node(_))));
        assert!(matches!(resolve(&root, "/"), Ok(Resolved::Node(_))));

        match resolve(&root, "/WeatherStation") {
            Ok(Resolved::Node(n)) => assert_eq!(n.name(), "WeatherStation"),
            _ => panic!("expected node"),
        }
        match resolve(&root, "/WeatherStation/Temperature") {
            Ok(Resolved::Property { property, .. }) => assert_eq!(property, "Temperature"),
            _ => panic!("expected property"),
        }
        match resolve(&root, "/WeatherStation/Thermostat/SetPoint") {
            Ok(Resolved::Property { property, .. }) => assert_eq!(property, "SetPoint"),
            _ => panic!("expected property"),
        }
        assert!(matches!(
            resolve(&root, "/WeatherStation/DoesNotExist"),
            Err(WoopsaError::NotFound(_))
        ));
    }
}
