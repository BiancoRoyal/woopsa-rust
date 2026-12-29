//! OPC UA values as the JSON that WOOPSA uses for machines, and back.
//!
//! Which fields a structure has is read from the server, so any structure can
//! be converted, including those that only this server knows.

use std::io::Cursor;
use std::sync::Arc;

use jiff::Timestamp;
use opcua::types::custom::{
    DataTypeTree, DynamicStructure, ParsedStructureField, StructTypeInfo, TypeInfoRef,
};
use opcua::types::{
    Array, ByteString, ContextOwned, DataTypeId, DateTime, DynEncodable, ExpandedNodeId,
    ExtensionObject, LocalizedText, NodeId, QualifiedName, StatusCode, StructureType, TypeLoader,
    UAString, Variant, VariantScalarTypeId,
};
use serde_json::{Map, Value, json};

use crate::link::{Error, Link};
use crate::loader::Loader;

/// 100 nanoseconds from 1601 to 1970.
const UNIX_EPOCH: i64 = 116_444_736_000_000_000;
const EARLIEST: &str = "0001-01-01T00:00:00Z";
const LATEST: &str = "9999-12-31T23:59:59Z";

pub struct Converter<'a> {
    pub types: &'a Arc<DataTypeTree>,
    pub namespaces: &'a [String],
    pub context: &'a ContextOwned,
}

fn text(value: &UAString) -> Value {
    // WOOPSA does not distinguish null and empty strings.
    value.as_ref().into()
}

fn float(value: f64) -> Value {
    if value.is_nan() {
        "NaN".into()
    } else if value.is_infinite() {
        if value > 0.0 { "Infinity" } else { "-Infinity" }.into()
    } else {
        value.into()
    }
}

fn time(value: &DateTime) -> Value {
    let ticks = value.checked_ticks();
    if ticks <= 0 {
        return EARLIEST.into();
    }
    if ticks >= DateTime::endtimes_ticks() {
        return LATEST.into();
    }
    let nanoseconds = i128::from(ticks - UNIX_EPOCH) * 100;
    Timestamp::from_nanosecond(nanoseconds).map_or(LATEST.into(), |time| time.to_string().into())
}

fn time_from(value: &str) -> Result<DateTime, Error> {
    if value.starts_with("9999-12-31") {
        return Ok(DateTime::endtimes());
    }
    let nanoseconds = value.parse::<Timestamp>()?.as_nanosecond();
    let ticks = i64::try_from(nanoseconds.div_euclid(100))? + UNIX_EPOCH;
    Ok(if ticks <= 0 {
        DateTime::null()
    } else {
        ticks.into()
    })
}

fn localized(value: &LocalizedText) -> Value {
    let mut map = Map::new();
    for (name, part) in [("Locale", &value.locale), ("Text", &value.text)] {
        if !part.is_empty() {
            map.insert(name.into(), text(part));
        }
    }
    map.into()
}

fn string(value: &Value) -> Result<&str, Error> {
    match value {
        Value::Null => Ok(""),
        Value::String(text) => Ok(text),
        other => Err(format!("{other} is no string").into()),
    }
}

/// Integers may be numbers or strings, enumerations also `Name_1`.
fn integer<T: TryFrom<i128>>(value: &Value) -> Result<T, Error> {
    let number = match value {
        Value::Null => Some(0),
        Value::String(text) => text.rsplit('_').next().and_then(|text| text.parse().ok()),
        other => other.to_string().parse::<i128>().ok(),
    };
    (number.and_then(|number| T::try_from(number).ok()))
        .ok_or_else(|| format!("{value} is no integer of the expected size").into())
}

fn number(value: &Value) -> Result<f64, Error> {
    match value {
        Value::Null => Ok(0.0),
        Value::String(text) if matches!(&**text, "NaN" | "Infinity" | "-Infinity") => {
            Ok(text.parse()?)
        }
        other => (other.as_f64()).ok_or_else(|| format!("{other} is no number").into()),
    }
}

impl Converter<'_> {
    fn prefix(&self, namespace: u16) -> Result<String, Error> {
        match namespace {
            0 => Ok(String::new()),
            index => match self.namespaces.get(usize::from(index)) {
                Some(uri) => Ok(format!("nsu={uri};")),
                None => Err(format!("there is no namespace {index}").into()),
            },
        }
    }

    /// The index of the namespace and what follows it.
    fn split<'b>(&self, text: &'b str) -> Result<(u16, &'b str), Error> {
        let Some(rest) = text.strip_prefix("nsu=") else {
            return Ok((0, text));
        };
        let (uri, rest) = rest.split_once(';').ok_or("a namespace ends with ;")?;
        let index = self.namespaces.iter().position(|known| known == uri);
        let index = index.ok_or_else(|| format!("the server has no namespace {uri}"))?;
        Ok((index.try_into()?, rest))
    }

    fn node_id(&self, id: &NodeId) -> Result<Value, Error> {
        let prefix = self.prefix(id.namespace)?;
        Ok(format!("{prefix}{}", id.identifier).into())
    }

    pub fn node_id_from(&self, text: &str) -> Result<NodeId, Error> {
        if text.is_empty() {
            return Ok(NodeId::null());
        }
        let (namespace, rest) = self.split(text)?;
        let identifier = rest.parse().map_err(|_| format!("{text} is no node id"))?;
        Ok(NodeId {
            namespace,
            identifier,
        })
    }

    /// A value without its type.
    pub fn json(&self, value: &Variant) -> Result<Value, Error> {
        Ok(match value {
            Variant::Empty => Value::Null,
            Variant::Boolean(value) => (*value).into(),
            Variant::SByte(value) => (*value).into(),
            Variant::Byte(value) => (*value).into(),
            Variant::Int16(value) => (*value).into(),
            Variant::UInt16(value) => (*value).into(),
            Variant::Int32(value) => (*value).into(),
            Variant::UInt32(value) => (*value).into(),
            Variant::Int64(value) => value.to_string().into(),
            Variant::UInt64(value) => value.to_string().into(),
            // The shortest number that is read as the same Float.
            Variant::Float(value) => float(value.to_string().parse()?),
            Variant::Double(value) => float(*value),
            Variant::String(value) => text(value),
            Variant::DateTime(value) => time(value),
            Variant::Guid(value) => value.to_string().into(),
            Variant::ByteString(value) => value.as_base64().into(),
            Variant::XmlElement(value) => value.to_string().into(),
            Variant::NodeId(value) => self.node_id(value)?,
            Variant::ExpandedNodeId(value) if value.namespace_uri.is_empty() => {
                self.node_id(&value.node_id)?
            }
            Variant::ExpandedNodeId(value) => {
                format!("nsu={};{}", value.namespace_uri, value.node_id.identifier).into()
            }
            Variant::StatusCode(value) => {
                json!({"Code": value.bits(), "Symbol": value.to_string()})
            }
            Variant::QualifiedName(value) => {
                format!("{}{}", self.prefix(value.namespace_index)?, value.name).into()
            }
            Variant::LocalizedText(value) => localized(value),
            Variant::ExtensionObject(value) => self.extension_object(value)?,
            Variant::Variant(value) => self.variant(value)?,
            Variant::Array(array) => {
                let values = array.values.iter().enumerate().map(|(index, value)| {
                    self.json(value)
                        .map_err(|error| format!("[{index}]: {error}").into())
                });
                values.collect::<Result<_, Error>>()?
            }
            Variant::DataValue(_) | Variant::DiagnosticInfo(_) => {
                return Err("DataValue and DiagnosticInfo are not supported".into());
            }
        })
    }

    /// A value with its type.
    pub fn variant(&self, value: &Variant) -> Result<Value, Error> {
        let (built_in_type, dimensions) = match value {
            Variant::Empty => return Ok(Value::Null),
            Variant::Array(array) => (array.value_type, array.dimensions.clone()),
            scalar => match scalar.scalar_type_id() {
                Some(built_in_type) => (built_in_type, None),
                None => return Ok(Value::Null),
            },
        };
        let mut json = json!({"UaType": built_in_type as u8, "Value": self.json(value)?});
        if let Some(dimensions) = dimensions.filter(|dimensions| dimensions.len() > 1) {
            json["Dimensions"] = dimensions.into();
        }
        Ok(json)
    }

    /// A structure with its type.
    fn extension_object(&self, value: &ExtensionObject) -> Result<Value, Error> {
        let Some(body) = &value.body else {
            return Ok(Value::Null);
        };
        let (type_id, fields) = self.structure(&**body)?;
        let mut map = Map::from_iter([("UaTypeId".to_string(), self.node_id(&type_id)?)]);
        map.extend(fields);
        Ok(map.into())
    }

    fn structure(&self, body: &dyn DynEncodable) -> Result<(NodeId, Map<String, Value>), Error> {
        if let Some(structure) = body.as_dyn_any_ref().downcast_ref::<DynamicStructure>() {
            let type_id = structure_type(structure);
            let info = self.info(&type_id)?;
            let mut map = Map::new();
            for (value, field) in structure.values().iter().zip(&info.fields) {
                if field.is_optional && matches!(value, Variant::Empty) {
                    continue;
                }
                let json = self.field(value, field);
                let json = json.map_err(|error| format!("{}: {error}", field.name))?;
                map.insert(field.name.clone(), json);
            }
            return Ok((type_id, map));
        }
        // One of the types that async-opcua knows itself: read it once more
        // like any other.
        let context = self.context.context();
        let mut bytes = Vec::with_capacity(body.byte_len_dyn(&context));
        body.encode_binary(&mut bytes, &context)?;
        let type_id = body.data_type_id().node_id;
        let length = Some(bytes.len());
        let mut stream = Cursor::new(bytes);
        let loader = Loader::new(self.types);
        let dynamic = loader.load_from_binary(&type_id, &mut stream, &context, length);
        let dynamic = dynamic.ok_or_else(|| format!("the type {type_id} is unknown"))??;
        if !dynamic.as_dyn_any_ref().is::<DynamicStructure>() {
            return Err(format!("the type {type_id} is not supported").into());
        }
        self.structure(&*dynamic)
    }

    fn info(&self, type_id: &NodeId) -> Result<&Arc<StructTypeInfo>, Error> {
        let info = self.types.get_struct_type(type_id);
        let info = info.ok_or_else(|| format!("the server does not describe {type_id}"))?;
        if matches!(
            info.structure_type,
            StructureType::Union | StructureType::UnionWithSubtypedValues
        ) {
            return Err(format!("{} is a union", info.name).into());
        }
        Ok(info)
    }

    /// An output of a method: structures of a known type do not name it.
    pub fn output(&self, data_type: &NodeId, value: &Variant) -> Result<Value, Error> {
        let known = self.types.get_struct_type(data_type);
        let known = known.is_some_and(|info| !info.is_abstract);
        let json = |value: &Variant| match value {
            Variant::ExtensionObject(ExtensionObject { body: Some(body) }) if known => {
                Ok(self.structure(&**body)?.1.into())
            }
            other => self.json(other),
        };
        match value {
            Variant::Array(array) => array.values.iter().map(json).collect(),
            scalar => json(scalar),
        }
    }

    fn field(&self, value: &Variant, field: &ParsedStructureField) -> Result<Value, Error> {
        if field.value_rank > 1 {
            return Err("multidimensional fields are not supported".into());
        }
        if let Some(TypeInfoRef::Enum(info)) = self.types.get_type(&field.type_id) {
            let name = |value: &Variant| {
                let Variant::Int32(number) = value else {
                    return self.json(value);
                };
                Ok(match info.variants.get(&i64::from(*number)) {
                    Some(field) => format!("{}_{number}", field.name).into(),
                    None => number.to_string().into(),
                })
            };
            return match value {
                Variant::Array(array) => array.values.iter().map(name).collect(),
                scalar => name(scalar),
            };
        }
        let has_type = field.scalar_type == VariantScalarTypeId::ExtensionObject
            && !self.info(&field.type_id)?.is_abstract;
        let without_type = |value: &Variant| match value {
            Variant::ExtensionObject(ExtensionObject { body: Some(body) }) if has_type => {
                let (type_id, fields) = self.structure(&**body)?;
                if type_id != field.type_id {
                    return self.json(value);
                }
                Ok(fields.into())
            }
            other => self.json(other),
        };
        match value {
            Variant::Array(array) => {
                let values = array.values.iter().enumerate().map(|(index, value)| {
                    without_type(value).map_err(|error| format!("[{index}]: {error}").into())
                });
                values.collect()
            }
            scalar => without_type(scalar),
        }
    }

    /// Reads a value with its type.
    pub fn variant_from(&self, json: &Value) -> Result<Variant, Error> {
        if json["Value"].is_null() {
            return Ok(Variant::Empty);
        }
        let number: u8 = integer(&json["UaType"])?;
        let built_in_type = VariantScalarTypeId::from_encoding_mask(number)
            .ok_or_else(|| format!("there is no built-in type {number}"))?;
        let Value::Array(items) = &json["Value"] else {
            return self.scalar_from(built_in_type, None, &json["Value"]);
        };
        let values = items
            .iter()
            .map(|item| self.scalar_from(built_in_type, None, item));
        let values = values.collect::<Result<Vec<_>, _>>()?;
        let array = match json["Dimensions"].as_array() {
            Some(dimensions) if dimensions.len() > 1 => {
                let dimensions = dimensions
                    .iter()
                    .map(integer)
                    .collect::<Result<Vec<u32>, _>>()?;
                Array::new_multi(built_in_type, values, dimensions)
            }
            _ => Array::new(built_in_type, values),
        };
        Ok(Variant::Array(Box::new(
            array.map_err(|error| error.to_string())?,
        )))
    }

    /// Reads a value of a data type. `value_rank` is as in OPC UA: 1 for an
    /// array, -1 for a scalar.
    pub fn typed_from(
        &self,
        data_type: &NodeId,
        value_rank: i32,
        json: &Value,
    ) -> Result<Variant, Error> {
        let built_in_type = self.types.parent_ids().get_builtin_type(data_type);
        let built_in_type = built_in_type.ok_or_else(|| format!("{data_type} is unknown"))?;
        let read = |json| self.scalar_from(built_in_type, Some(data_type), json);
        match value_rank {
            1 => {
                let items = match json {
                    Value::Null => &[],
                    Value::Array(items) => &items[..],
                    other => return Err(format!("{other} is no array").into()),
                };
                let values = items.iter().enumerate().map(|(index, item)| {
                    read(item).map_err(|error| Error::from(format!("[{index}]: {error}")))
                });
                let array = Array::new(built_in_type, values.collect::<Result<Vec<_>, _>>()?);
                Ok(Variant::Array(Box::new(
                    array.map_err(|error| error.to_string())?,
                )))
            }
            ..=0 => read(json),
            _ => Err("multidimensional values are not supported".into()),
        }
    }

    fn scalar_from(
        &self,
        built_in_type: VariantScalarTypeId,
        data_type: Option<&NodeId>,
        json: &Value,
    ) -> Result<Variant, Error> {
        use VariantScalarTypeId as T;
        Ok(match built_in_type {
            T::Boolean => match json {
                Value::Null => false.into(),
                Value::Bool(value) => (*value).into(),
                other => return Err(format!("{other} is not true or false").into()),
            },
            T::SByte => integer::<i8>(json)?.into(),
            T::Byte => integer::<u8>(json)?.into(),
            T::Int16 => integer::<i16>(json)?.into(),
            T::UInt16 => integer::<u16>(json)?.into(),
            T::Int32 => integer::<i32>(json)?.into(),
            T::UInt32 => integer::<u32>(json)?.into(),
            T::Int64 => integer::<i64>(json)?.into(),
            T::UInt64 => integer::<u64>(json)?.into(),
            #[allow(clippy::cast_possible_truncation)]
            T::Float => (number(json)? as f32).into(),
            T::Double => number(json)?.into(),
            T::String => UAString::from(string(json)?).into(),
            T::DateTime if json.is_null() => DateTime::null().into(),
            T::DateTime => time_from(string(json)?)?.into(),
            T::Guid => {
                let guid = string(json)?.parse::<opcua::types::Guid>();
                guid.map_err(|_| format!("{json} is no Guid"))?.into()
            }
            T::ByteString => {
                let bytes = ByteString::from_base64(string(json)?);
                bytes.ok_or_else(|| format!("{json} is not base64"))?.into()
            }
            T::XmlElement => opcua::types::XmlElement::from(string(json)?).into(),
            T::NodeId => self.node_id_from(string(json)?)?.into(),
            T::ExpandedNodeId => ExpandedNodeId::from(self.node_id_from(string(json)?)?).into(),
            T::StatusCode => StatusCode::from(integer::<u32>(&json["Code"])?).into(),
            T::QualifiedName => {
                let (namespace, name) = self.split(string(json)?)?;
                QualifiedName::new(namespace, name).into()
            }
            T::LocalizedText => {
                let part = |name: &str| match string(&json[name]) {
                    Ok("") => Ok(UAString::null()),
                    other => other.map(UAString::from),
                };
                let (locale, text) = (part("Locale")?, part("Text")?);
                LocalizedText { locale, text }.into()
            }
            T::Variant => Variant::Variant(Box::new(self.variant_from(json)?)),
            T::ExtensionObject => self.extension_object_from(data_type, json)?.into(),
            T::DataValue | T::DiagnosticInfo => {
                return Err("DataValue and DiagnosticInfo are not supported".into());
            }
        })
    }

    /// The type is in the JSON, unless it is clear from the context.
    fn extension_object_from(
        &self,
        data_type: Option<&NodeId>,
        json: &Value,
    ) -> Result<ExtensionObject, Error> {
        let empty = Map::new();
        let fields = match json {
            Value::Object(fields) => fields,
            Value::Null => &empty,
            other => return Err(format!("{other} is no structure").into()),
        };
        let named = fields
            .get("UaTypeId")
            .map(|id| self.node_id_from(string(id)?));
        let base = NodeId::from(DataTypeId::Structure);
        let type_id = match (named.transpose()?, data_type) {
            (Some(type_id), _) => type_id,
            (None, Some(type_id)) if *type_id != base => type_id.clone(),
            // null
            _ if fields.is_empty() => return Ok(ExtensionObject::null()),
            _ => return Err("the structure has no UaTypeId".into()),
        };
        let info = self.info(&type_id)?;
        if !info.is_supported() {
            return Err(format!("{} cannot be sent", info.name).into());
        }
        for name in fields.keys() {
            if name != "UaTypeId" && !info.index_by_name.contains_key(name) {
                return Err(format!("{} has no field {name}", info.name).into());
            }
        }
        let values = info.fields.iter().map(|field| {
            let json = fields.get(&field.name).unwrap_or(&Value::Null);
            if field.is_optional && json.is_null() {
                return Ok(Variant::Empty);
            }
            let value = self.typed_from(&field.type_id, field.value_rank, json);
            value.map_err(|error| Error::from(format!("{}: {error}", field.name)))
        });
        let values = values.collect::<Result<Vec<_>, _>>()?;
        let structure =
            DynamicStructure::new_struct(Arc::clone(info), Arc::clone(self.types), values)?;
        Ok(ExtensionObject::new(structure))
    }
}

fn structure_type(structure: &DynamicStructure) -> NodeId {
    use opcua::types::ExpandedMessageInfo;
    structure.full_data_type_id().node_id
}

impl Link {
    /// Converts with the types and namespaces of this server.
    pub fn convert<T>(
        &self,
        action: impl FnOnce(&Converter<'_>) -> Result<T, Error>,
    ) -> Result<T, Error> {
        let context = self.session.context();
        let context = context.read();
        action(&Converter {
            types: &self.types,
            namespaces: &self.namespaces,
            context: &context,
        })
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use opcua::types::custom::{EncodingIds, ParentIds, TypeInfo};
    use opcua::types::{
        BinaryDecodable, BinaryEncodable, DecodingOptions, NamespaceMap, TypeLoaderCollection,
    };

    use super::*;

    const URI: &str = "urn:test";

    /// Knows a structure `Part` that has every kind of field.
    struct Server {
        types: Arc<DataTypeTree>,
        namespaces: Vec<String>,
        context: ContextOwned,
    }

    fn part() -> NodeId {
        NodeId::new(1, 1)
    }

    impl Server {
        fn new() -> Self {
            let mut parents = ParentIds::new();
            parents.add_type(part(), DataTypeId::Structure.into());
            let mut types = DataTypeTree::new(parents);
            let field = |name: &str, type_id: NodeId, value_rank, is_optional| {
                let scalar_type = types.parent_ids().get_builtin_type(&type_id).unwrap();
                ParsedStructureField {
                    name: name.into(),
                    type_id,
                    value_rank,
                    array_dimensions: None,
                    is_optional,
                    scalar_type,
                }
            };
            let fields = vec![
                field("Name", DataTypeId::String.into(), -1, false),
                field("Numbers", DataTypeId::Int64.into(), 1, false),
                field("Parts", part(), 1, true),
                field("Best", part(), -1, true),
                field("Any", DataTypeId::BaseDataType.into(), -1, true),
                field("Texts", DataTypeId::LocalizedText.into(), 1, true),
            ];
            let index = fields.iter().enumerate();
            let info = StructTypeInfo {
                structure_type: StructureType::StructureWithOptionalFields,
                index_by_name: index
                    .map(|(index, field)| (field.name.clone(), index))
                    .collect::<HashMap<_, _>>(),
                fields,
                encoding_ids: EncodingIds {
                    binary_id: NodeId::new(1, 2),
                    ..EncodingIds::default()
                },
                is_abstract: false,
                node_id: part(),
                name: "Part".into(),
            };
            types.add_type(part(), TypeInfo::Struct(Arc::new(info)));
            let types = Arc::new(types);
            let mut loaders = TypeLoaderCollection::new();
            loaders.add_type_loader(Loader::new(&types));
            let namespaces = vec!["http://opcfoundation.org/UA/".into(), URI.into()];
            let mut map = NamespaceMap::new();
            map.add_namespace(URI);
            Server {
                types,
                namespaces,
                context: ContextOwned::new(map, loaders, DecodingOptions::default()),
            }
        }

        fn converter(&self) -> Converter<'_> {
            Converter {
                types: &self.types,
                namespaces: &self.namespaces,
                context: &self.context,
            }
        }

        /// To OPC UA, as bytes to somebody else, and back to JSON.
        fn there_and_back(&self, json: &Value) -> Value {
            let converter = self.converter();
            let context = self.context.context();
            let bytes = converter
                .variant_from(json)
                .unwrap()
                .encode_to_vec(&context);
            let value = Variant::decode(&mut Cursor::new(bytes), &context).unwrap();
            converter.variant(&value).unwrap()
        }
    }

    #[test]
    fn values_of_all_types_survive() {
        let server = Server::new();
        for (kind, value) in [
            (1, json!(true)),
            (2, json!(-128)),
            (3, json!(255)),
            (4, json!(-32768)),
            (5, json!(65535)),
            (6, json!(i32::MIN)),
            (7, json!(u32::MAX)),
            (8, json!(i64::MIN.to_string())),
            (9, json!(u64::MAX.to_string())),
            (10, json!(0.1)),
            (11, json!(0.1 + 0.2)),
            (11, json!("NaN")),
            (10, json!("-Infinity")),
            (12, json!("日本 \u{1F600}\n\"")),
            (13, json!("2026-01-31T12:00:00.1234567Z")),
            (13, json!("1601-01-01T00:00:00.0000001Z")),
            (13, json!(EARLIEST)),
            (13, json!(LATEST)),
            (14, json!("72962b91-fa75-4ae6-8d28-b404dc7daf63")),
            (15, json!("AAECAw==")),
            (17, json!("nsu=urn:test;s=a;b=c")),
            (17, json!("i=2253")),
            (
                19,
                json!({"Code": 0x8034_0000_u32, "Symbol": "BadNodeIdUnknown"}),
            ),
            (20, json!("nsu=urn:test;Name")),
            (21, json!({"Locale": "de", "Text": "Prüfung"})),
            (21, json!({"Text": "x"})),
        ] {
            for value in [value.clone(), json!([value, value]), json!([])] {
                let json = json!({"UaType": kind, "Value": value});
                assert_eq!(server.there_and_back(&json), json);
            }
        }
        let matrix = json!({"UaType": 6, "Value": [1, 2, 3, 4, 5, 6], "Dimensions": [2, 3]});
        assert_eq!(server.there_and_back(&matrix), matrix);
        assert_eq!(server.there_and_back(&Value::Null), Value::Null);
    }

    #[test]
    fn nested_structures_survive() {
        let server = Server::new();
        let inner = json!({"Name": "inner", "Numbers": ["-1"], "Texts": [{"Text": "t"}]});
        let part = json!({
            "UaTypeId": "nsu=urn:test;i=1",
            "Name": "outer",
            "Numbers": [i64::MAX.to_string(), "0"],
            "Parts": [inner, {"Name": "", "Numbers": [], "Parts": []}],
            "Best": inner,
            "Any": {"UaType": 11, "Value": [1.5]},
        });
        let json = json!({"UaType": 22, "Value": [part, part]});
        assert_eq!(server.there_and_back(&json), json);
    }

    /// The length of an array that is null is -1.
    #[test]
    fn arrays_that_are_null_are_empty() {
        let server = Server::new();
        let context = server.context.context();
        let null = (-1_i32).to_le_bytes();
        // Only Parts of the optional fields exists.
        let mut bytes = 1_u32.to_le_bytes().to_vec();
        bytes.extend(1_u32.to_le_bytes());
        bytes.push(b'n');
        bytes.extend([null, null].concat());
        let mut stream = Cursor::new(bytes);
        let value = context
            .load_from_binary(&part(), &mut stream, None)
            .unwrap();
        let json = server.converter().output(&part(), &value.into()).unwrap();
        assert_eq!(json, json!({"Name": "n", "Numbers": [], "Parts": []}));
    }

    #[test]
    fn errors_say_where_they_are() {
        let server = Server::new();
        let part = |mut fields: Value| {
            fields["UaTypeId"] = "nsu=urn:test;i=1".into();
            json!({"UaType": 22, "Value": fields})
        };
        for (json, expected) in [
            (part(json!({"Colour": 1})), "Part has no field Colour"),
            (part(json!({"Numbers": ["1", "x"]})), "Numbers: [1]: "),
            (
                part(json!({"Parts": [{"Best": {"Name": 5}}]})),
                "Parts: [0]: Best: Name: 5 is no string",
            ),
            (json!({"UaType": 3, "Value": 256}), "256 is no integer"),
            (json!({"UaType": 99, "Value": 1}), "no built-in type 99"),
            (
                json!({"UaType": 22, "Value": {"UaTypeId": "nsu=urn:other;i=1"}}),
                "no namespace urn:other",
            ),
            (
                json!({"UaType": 22, "Value": {"UaTypeId": "nsu=urn:test;i=7"}}),
                "does not describe",
            ),
            (json!({"UaType": 22, "Value": {"Name": "x"}}), "no UaTypeId"),
        ] {
            let error = server.converter().variant_from(&json).unwrap_err();
            assert!(error.to_string().contains(expected), "{json}: {error}");
        }
    }
}
