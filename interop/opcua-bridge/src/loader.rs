//! Reads structures that only the server knows.
//!
//! async-opcua 0.20.1 has a loader for this, too, but it takes an array that is
//! null, whose length is -1, for one with 4294967295 items, and it does not know
//! structures with subtyped values, such as the results of machines.

use std::cell::Cell;
use std::io::Read;
use std::sync::Arc;

use opcua::types::custom::{
    DataTypeTree, DynamicStructure, DynamicTypeLoader, ParsedStructureField, StructTypeInfo,
};
use opcua::types::{
    BinaryDecodable, Context, DynEncodable, EncodingResult, Error, ExtensionObject, NodeId,
    StructureType, TypeLoader, TypeLoaderPriority, Variant, VariantScalarTypeId,
};

/// More could not be passed on, as WOOPSA clients read 128 levels of JSON.
const MAX_DEPTH: usize = 100;

const ARRAY: u8 = 0x80;

thread_local! {
    static DEPTH: Cell<usize> = const { Cell::new(0) };
}

pub struct Loader {
    types: Arc<DataTypeTree>,
    /// For unions, which have no arrays that could be null here.
    other: DynamicTypeLoader,
}

impl Loader {
    pub fn new(types: &Arc<DataTypeTree>) -> Self {
        Loader {
            types: Arc::clone(types),
            other: DynamicTypeLoader::new(Arc::clone(types)),
        }
    }

    fn structure(
        &self,
        info: &Arc<StructTypeInfo>,
        stream: &mut dyn Read,
        context: &Context<'_>,
    ) -> EncodingResult<Box<dyn DynEncodable>> {
        let mask = match info.structure_type {
            StructureType::StructureWithOptionalFields => u32::decode(stream, context)?,
            _ => 0,
        };
        let mut bit = 1u32;
        let mut values = Vec::with_capacity(info.fields.len());
        for field in &info.fields {
            let mut exists = true;
            if info.structure_type == StructureType::StructureWithSubtypedValues {
                values.push(if field.is_optional {
                    self.subtyped(field, stream, context)?
                } else {
                    self.field(field, stream, context)?
                });
                continue;
            }
            if field.is_optional {
                exists = mask & bit != 0;
                bit = bit.wrapping_shl(1);
            }
            values.push(if exists {
                self.field(field, stream, context)?
            } else {
                Variant::Empty
            });
        }
        let structure =
            DynamicStructure::new_struct(Arc::clone(info), Arc::clone(&self.types), values)?;
        Ok(Box::new(structure))
    }

    /// In structures "with subtyped values", "optional" means that a field may
    /// have a subtype of its type, and thus says which one it has.
    fn subtyped(
        &self,
        field: &ParsedStructureField,
        stream: &mut dyn Read,
        context: &Context<'_>,
    ) -> EncodingResult<Variant> {
        if field.scalar_type != VariantScalarTypeId::ExtensionObject || field.value_rank >= 1 {
            let error = format!("subtypes of {} are not supported", field.name);
            return Err(Error::decoding(error));
        }
        Ok(ExtensionObject::decode(stream, context)?.into())
    }

    fn field(
        &self,
        field: &ParsedStructureField,
        stream: &mut dyn Read,
        context: &Context<'_>,
    ) -> EncodingResult<Variant> {
        let kind = field.scalar_type;
        let structure = match kind {
            VariantScalarTypeId::ExtensionObject => {
                let info = self.types.get_struct_type(&field.type_id);
                info.filter(|info| !info.is_abstract)
            }
            _ => None,
        };
        match (structure, field.value_rank) {
            (_, 2..) => Err(Error::decoding("multidimensional fields are not supported")),
            (Some(info), 1) => {
                let length = i32::decode(stream, context)?;
                let length = usize::try_from(length).unwrap_or(0);
                if length > context.options().max_array_length {
                    return Err(Error::decoding(format!("{length} items are too many")));
                }
                let mut items = Vec::new();
                for _ in 0..length {
                    let item = context.load_from_binary(&info.node_id, stream, None)?;
                    items.push(Variant::from(item));
                }
                let array = opcua::types::Array::new(kind, items).map_err(Error::decoding)?;
                Ok(Variant::Array(Box::new(array)))
            }
            (Some(info), _) => Ok(context
                .load_from_binary(&info.node_id, stream, None)?
                .into()),
            // Without the array bit, a Variant is encoded like the field.
            (None, rank) if kind == VariantScalarTypeId::Variant && rank != 1 => Ok(
                Variant::Variant(Box::new(Variant::decode(stream, context)?)),
            ),
            // Everything else is encoded as in a Variant, except for the byte
            // that says what it is.
            (None, rank) => {
                let kind = kind.encoding_mask() | if rank == 1 { ARRAY } else { 0 };
                Variant::decode(&mut (&[kind][..]).chain(stream), context)
            }
        }
    }
}

impl TypeLoader for Loader {
    fn load_from_binary(
        &self,
        id: &NodeId,
        stream: &mut dyn Read,
        context: &Context<'_>,
        length: Option<usize>,
    ) -> Option<EncodingResult<Box<dyn DynEncodable>>> {
        let data_type = self.types.encoding_to_data_type().get(id).unwrap_or(id);
        let info = self.types.get_struct_type(data_type)?;
        if matches!(
            info.structure_type,
            StructureType::Union | StructureType::UnionWithSubtypedValues
        ) {
            return self.other.load_from_binary(id, stream, context, length);
        }
        let depth = DEPTH.get();
        if depth >= MAX_DEPTH {
            let error = format!("more than {MAX_DEPTH} levels are not supported");
            return Some(Err(Error::decoding(error)));
        }
        DEPTH.set(depth + 1);
        let result = self.structure(info, stream, context);
        DEPTH.set(depth);
        Some(result)
    }

    fn priority(&self) -> TypeLoaderPriority {
        TypeLoaderPriority::Dynamic(50)
    }
}
