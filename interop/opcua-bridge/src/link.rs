//! The connection to an OPC UA server and what was found there.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use opcua::client::custom_types::DataTypeTreeBuilder;
use opcua::client::{ClientBuilder, IdentityToken, Session};
use opcua::types::custom::{DataTypeTree, EncodingIds, StructTypeInfo, TypeInfo};
use opcua::types::{
    Argument, AttributeId, BrowseDescription, BrowseDirection, DataTypeId, MessageSecurityMode,
    NodeClass, NodeId, ObjectId, ReadValueId, ReferenceTypeId, StatusCode, StructureType,
    TimestampsToReturn, VariableId, Variant,
};
use serde_json::Value;
use tokio::task::JoinHandle;

use crate::loader::Loader;

pub const MACHINERY: &str = "http://opcfoundation.org/UA/Machinery/";

pub type Error = Box<dyn std::error::Error + Send + Sync>;

pub struct Node {
    pub id: NodeId,
    pub class: NodeClass,
}

/// One session. After an interruption there is a new one, because a server
/// that was restarted may number its nodes and namespaces differently.
pub struct Link {
    pub session: Arc<Session>,
    pub types: Arc<DataTypeTree>,
    /// The position is the index of the namespace.
    pub namespaces: Vec<String>,
    /// All nodes below `Machines`, by their names as in `Press/…/JobOrderList`.
    pub nodes: HashMap<String, Node>,
    signatures: Mutex<HashMap<NodeId, Arc<Signature>>>,
}

impl Link {
    /// Connects without encryption. The task ends with the connection.
    pub async fn open(url: &str) -> Result<(Self, JoinHandle<StatusCode>), Error> {
        let mut client = ClientBuilder::new()
            .application_name("WOOPSA bridge")
            .application_uri("urn:woopsa-bridge")
            .product_uri("urn:woopsa-bridge")
            // As much as WOOPSA clients accept.
            .max_message_size(64 << 20)
            .max_chunk_count(2048)
            .max_array_length(1 << 20)
            .max_string_length(16 << 20)
            .max_byte_string_length(16 << 20)
            // Certificates are not used, but there has to be a folder.
            .pki_dir(std::env::temp_dir().join("woopsa-bridge-pki"))
            .session_retry_limit(0)
            .request_timeout(Duration::from_secs(10))
            .client()
            .map_err(|errors| errors.join(", "))?;
        let endpoints = client.get_server_endpoints_from_url(url).await?;
        let mut endpoint = (endpoints.into_iter())
            .find(|endpoint| endpoint.security_mode == MessageSecurityMode::None)
            .ok_or("the server has no endpoint without encryption")?;
        // Servers often announce a name that is not known here.
        endpoint.endpoint_url = url.into();
        let (session, event_loop) =
            client.connect_to_endpoint_directly(endpoint, IdentityToken::Anonymous)?;
        let task = event_loop.spawn();
        let connected =
            tokio::time::timeout(Duration::from_secs(10), session.wait_for_connection());
        if !connected.await.unwrap_or(false) {
            task.abort();
            return Err("no connection".into());
        }
        let mut types = DataTypeTreeBuilder::new(|_| true).build(&session).await?;
        // The server does not describe the base type of all structures, without
        // which async-opcua cannot send fields that hold any structure.
        let base = NodeId::from(DataTypeId::Structure);
        if types.get_struct_type(&base).is_none() {
            let any = StructTypeInfo {
                structure_type: StructureType::Structure,
                fields: Vec::new(),
                index_by_name: HashMap::new(),
                encoding_ids: EncodingIds::default(),
                is_abstract: true,
                node_id: base.clone(),
                name: "Structure".into(),
            };
            types.add_type(base, TypeInfo::Struct(Arc::new(any)));
        }
        let types = Arc::new(types);
        session.add_type_loader(Arc::new(Loader::new(&types)));
        let mut link = Link {
            session,
            types,
            namespaces: Vec::new(),
            nodes: HashMap::new(),
            signatures: Mutex::default(),
        };
        let array = VariableId::Server_NamespaceArray;
        if let Variant::Array(array) = link.read(array.into()).await? {
            link.namespaces = array.values.iter().map(ToString::to_string).collect();
        }
        link.explore().await?;
        Ok((link, task))
    }

    pub fn namespace(&self, uri: &str) -> Option<u16> {
        let index = self.namespaces.iter().position(|known| known == uri)?;
        index.try_into().ok()
    }

    pub async fn read(&self, node: NodeId) -> Result<Variant, Error> {
        let request = [ReadValueId::new_value(node.clone())];
        let values = self
            .session
            .read(&request, TimestampsToReturn::Neither, 0.0);
        let value = values.await?.pop().ok_or("the answer is empty")?;
        match value.status {
            Some(status) if status.is_bad() => Err(format!("{node}: {status}").into()),
            _ => Ok(value.value.unwrap_or_default()),
        }
    }

    async fn attribute(&self, node: &NodeId, attribute: AttributeId) -> Result<u8, Error> {
        let request = [ReadValueId::new(node.clone(), attribute)];
        let values = self
            .session
            .read(&request, TimestampsToReturn::Neither, 0.0);
        match values.await?.pop().and_then(|value| value.value) {
            Some(Variant::Byte(bits)) => Ok(bits),
            _ => Err(format!("{node} has no {attribute:?}").into()),
        }
    }

    pub async fn access_level(&self, node: &NodeId) -> Result<u8, Error> {
        self.attribute(node, AttributeId::UserAccessLevel).await
    }

    pub async fn event_notifier(&self, node: &NodeId) -> Result<u8, Error> {
        self.attribute(node, AttributeId::EventNotifier).await
    }

    async fn children(&self, node: &NodeId) -> Result<Vec<(String, Node)>, Error> {
        let request = BrowseDescription {
            node_id: node.clone(),
            browse_direction: BrowseDirection::Forward,
            reference_type_id: ReferenceTypeId::HierarchicalReferences.into(),
            include_subtypes: true,
            node_class_mask: 0,
            result_mask: 63,
        };
        let mut children = Vec::new();
        let mut result = self.session.browse(&[request], 0, None).await?.pop();
        while let Some(page) = result {
            if page.status_code.is_bad() {
                return Err(format!("{node}: {}", page.status_code).into());
            }
            for reference in page.references.into_iter().flatten() {
                let name = reference.browse_name.name.to_string();
                let id = reference.node_id.node_id;
                let class = reference.node_class;
                children.push((name, Node { id, class }));
            }
            if page.continuation_point.is_null() {
                break;
            }
            let points = [page.continuation_point];
            result = self.session.browse_next(false, &points).await?.pop();
        }
        Ok(children)
    }

    /// Finds everything below `Machines`, a folder with a fixed number.
    async fn explore(&mut self) -> Result<(), Error> {
        let index = (self.namespace(MACHINERY)).ok_or("the server knows no Machinery")?;
        const DEPTH: usize = 9;
        const NODES: usize = 100_000;
        let mut level = vec![(String::new(), NodeId::new(index, 1001u32))];
        for _ in 0..DEPTH {
            let mut next = Vec::new();
            for (path, id) in level {
                for (name, node) in self.children(&id).await? {
                    // Results refer to the server, which has everything.
                    if node.id == ObjectId::Server || self.nodes.len() >= NODES {
                        continue;
                    }
                    let path = if path.is_empty() {
                        name
                    } else {
                        format!("{path}/{name}")
                    };
                    if node.class != NodeClass::Method {
                        next.push((path.clone(), node.id.clone()));
                    }
                    self.nodes.insert(path, node);
                }
            }
            level = next;
        }
        Ok(())
    }

    /// The node of a machine whose path ends like this. Servers may put the
    /// building blocks in several places; the shortest path wins.
    pub fn find(&self, machine: &str, end: &str) -> Option<(&str, &Node)> {
        let nodes = self.nodes.iter().filter(|(path, _)| {
            let inner = path
                .strip_prefix(machine)
                .and_then(|path| path.strip_prefix('/'));
            let before = inner.and_then(|path| path.strip_suffix(end));
            before.is_some_and(|before| before.is_empty() || before.ends_with('/'))
        });
        let (path, node) = nodes.min_by_key(|(path, _)| (path.len(), path.as_str()))?;
        Some((path, node))
    }

    /// Reads a variable as JSON without its type.
    pub async fn read_json(&self, machine: &str, end: &str) -> Result<Value, Error> {
        let (_, node) = self
            .find(machine, end)
            .ok_or_else(|| format!("there is no {end}"))?;
        let value = self.read(node.id.clone()).await?;
        self.convert(|converter| converter.json(&value))
    }

    async fn signature(&self, method: &NodeId) -> Result<Arc<Signature>, Error> {
        let known = |signatures: &Mutex<HashMap<NodeId, Arc<Signature>>>| {
            let signatures = signatures.lock().unwrap_or_else(PoisonError::into_inner);
            signatures.get(method).cloned()
        };
        if let Some(signature) = known(&self.signatures) {
            return Ok(signature);
        }
        let mut signature = Signature::default();
        for (name, node) in self.children(method).await? {
            let arguments = match &*name {
                "InputArguments" => &mut signature.inputs,
                "OutputArguments" => &mut signature.outputs,
                _ => continue,
            };
            let value = self.read(node.id).await?;
            for argument in value.as_array().into_iter().flatten() {
                if let Variant::ExtensionObject(argument) = argument
                    && let Some(argument) = argument.inner_as::<Argument>()
                {
                    arguments.push(argument.clone());
                }
            }
        }
        let signature = Arc::new(signature);
        let mut signatures = self
            .signatures
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        signatures.insert(method.clone(), Arc::clone(&signature));
        Ok(signature)
    }

    /// Calls a method of a machine. Arguments have the names they have in OPC
    /// UA; all are needed, and there may be no others.
    pub async fn call(&self, machine: &str, end: &str, inputs: Value) -> Result<Value, Error> {
        let missing = || format!("there is no {end}");
        let (path, method) = self.find(machine, end).ok_or_else(missing)?;
        let (object, _) = path.rsplit_once('/').ok_or_else(missing)?;
        let object = self.nodes.get(object).ok_or_else(missing)?;
        let signature = self.signature(&method.id).await?;
        let given = inputs.as_object().map_or(0, serde_json::Map::len);
        if given != signature.inputs.len() {
            let expected = signature.inputs.len();
            return Err(format!("{end} takes {expected} arguments, not {given}").into());
        }
        let arguments = self.convert(|converter| {
            let arguments = signature.inputs.iter().map(|argument| {
                let name = argument.name.as_ref();
                let json = inputs
                    .get(name)
                    .ok_or_else(|| format!("{end} needs {name}"))?;
                let value = converter.typed_from(&argument.data_type, argument.value_rank, json);
                value.map_err(|error| Error::from(format!("{name}: {error}")))
            });
            arguments.collect::<Result<Vec<_>, _>>()
        })?;
        let request = (object.id.clone(), method.id.clone(), Some(arguments));
        let result = self.session.call_one(request).await?;
        // Refusals are "uncertain" and have outputs that tell why.
        if result.status_code.is_bad() {
            // The server may tell which arguments it does not like.
            let details = result.input_argument_results.unwrap_or_default();
            let details = signature.inputs.iter().zip(details);
            let details = details.filter(|(_, status)| status.is_bad());
            let details: String = details
                .map(|(argument, status)| format!(", {}: {status}", argument.name))
                .collect();
            return Err(format!("{end}: {}{details}", result.status_code).into());
        }
        let outputs = result.output_arguments.unwrap_or_default();
        if outputs.len() != signature.outputs.len() {
            return Err(format!("{end}: {} without an answer", result.status_code).into());
        }
        self.convert(|converter| {
            let outputs = signature
                .outputs
                .iter()
                .zip(&outputs)
                .map(|(argument, value)| {
                    let json = converter.output(&argument.data_type, value);
                    let name = argument.name.to_string();
                    Ok((
                        name.clone(),
                        json.map_err(|error| format!("{name}: {error}"))?,
                    ))
                });
            outputs.collect()
        })
    }
}

#[derive(Default)]
struct Signature {
    inputs: Vec<Argument>,
    outputs: Vec<Argument>,
}
