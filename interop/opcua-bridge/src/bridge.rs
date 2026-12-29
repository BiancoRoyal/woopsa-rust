//! Machines of an OPC UA server as WOOPSA machines.

use std::collections::BTreeMap;
use std::sync::{Arc, PoisonError, RwLock};

use opcua::types::{AttributeId, DataValue, NodeClass, NodeId, Variant, WriteValue};
use serde_json::{Value, json};
use tokio::runtime::Handle;
use woopsa::WoopsaError;
use woopsa::machinery::{
    AcknowledgeAnswer, ControlCommand, Current, Encoding, EuInformation, EventLog, Identification,
    JobCapabilities, JobOrder, JobOrderAndState, JobProvider, JobResponse, Limits, LocalizedText,
    Machine, MachineryItemState, Measurement, MeteringPoint, OperationMode, OrderCommand,
    ProcessValue, ProcessValueStatus, Range, Resource, ResultAnswer, ResultData, ResultIdsAnswer,
    ResultProvider, ResultQuery, ReturnStatus, State, Structure,
};

use crate::link::{Error, Link, MACHINERY};

/// The connection that all machines share; none while it is interrupted.
pub struct Connection {
    runtime: Handle,
    link: RwLock<Option<Arc<Link>>>,
}

fn failed(error: impl std::fmt::Display) -> WoopsaError {
    WoopsaError::other(format!("OPC UA: {error}"))
}

/// null means the default, as for a field that has no value.
fn decoded<T: Encoding>(json: &Value) -> Result<T, WoopsaError> {
    if json.is_null() {
        Ok(T::null())
    } else {
        T::from_json(json.clone()).map_err(failed)
    }
}

impl Connection {
    pub fn new(link: Arc<Link>) -> Self {
        Connection {
            runtime: Handle::current(),
            link: RwLock::new(Some(link)),
        }
    }

    pub fn set(&self, link: Option<Arc<Link>>) {
        *self.link.write().unwrap_or_else(PoisonError::into_inner) = link;
    }

    fn link(&self) -> Result<Arc<Link>, WoopsaError> {
        let link = self.link.read().unwrap_or_else(PoisonError::into_inner);
        link.clone().ok_or_else(|| failed("no connection"))
    }
}

/// One machine, seen from WOOPSA. Its methods block, which is what providers
/// may do.
#[derive(Clone)]
struct Remote {
    connection: Arc<Connection>,
    machine: Arc<str>,
}

impl Remote {
    fn call(&self, method: &str, inputs: Value) -> Result<Value, WoopsaError> {
        let link = self.connection.link()?;
        let call = link.call(&self.machine, method, inputs);
        self.connection.runtime.block_on(call).map_err(failed)
    }

    fn read(&self, end: &str) -> Result<Value, WoopsaError> {
        let link = self.connection.link()?;
        let read = link.read_json(&self.machine, end);
        self.connection.runtime.block_on(read).map_err(failed)
    }

    /// Writes a number in the type the variable has and returns what it is
    /// afterwards.
    fn write(&self, end: &str, number: f64) -> Result<f64, WoopsaError> {
        let link = self.connection.link()?;
        let write = async {
            let (_, node) = link
                .find(&self.machine, end)
                .ok_or("there is no such variable")?;
            let kind = link.read(node.id.clone()).await?.scalar_type_id();
            let value = match kind {
                Some(kind) => Variant::from(number).convert(kind),
                None => number.into(),
            };
            let request = WriteValue {
                node_id: node.id.clone(),
                attribute_id: AttributeId::Value as u32,
                index_range: Default::default(),
                value: DataValue::value_only(value),
            };
            match link.session.write(&[request]).await?.first() {
                Some(status) if status.is_good() => {}
                Some(status) => return Err(Error::from(status.to_string())),
                None => return Err("the answer is empty".into()),
            }
            let applied = link.read(node.id.clone()).await?;
            applied
                .as_f64()
                .ok_or_else(|| "the value is no number".into())
        };
        self.connection.runtime.block_on(write).map_err(failed)
    }
}

pub struct Jobs {
    remote: Remote,
    pub events: Arc<EventLog>,
}

impl JobProvider for Jobs {
    fn submit(
        &self,
        command: OrderCommand,
        order: JobOrder,
        comment: Vec<LocalizedText>,
    ) -> Result<ReturnStatus, WoopsaError> {
        let inputs = json!({"JobOrder": order.to_json(), "Comment": comment.to_json()});
        let method = format!("JobOrderControl/{}", command.name());
        let outputs = self.remote.call(&method, inputs)?;
        decoded(&outputs["ReturnStatus"]).map(ReturnStatus)
    }

    fn control(
        &self,
        command: ControlCommand,
        job_order_id: &str,
        comment: Vec<LocalizedText>,
    ) -> Result<ReturnStatus, WoopsaError> {
        let inputs = json!({"JobOrderID": job_order_id, "Comment": comment.to_json()});
        let method = format!("JobOrderControl/{}", command.name());
        let outputs = self.remote.call(&method, inputs)?;
        decoded(&outputs["ReturnStatus"]).map(ReturnStatus)
    }

    fn job_orders(&self) -> Result<Arc<Vec<JobOrderAndState>>, WoopsaError> {
        let list = self.remote.read("JobOrderControl/JobOrderList")?;
        decoded(&without_types(list)).map(Arc::new)
    }

    fn job_responses(&self) -> Result<Arc<Vec<JobResponse>>, WoopsaError> {
        let list = self.remote.read("JobOrderResults/JobOrderResponseList")?;
        decoded(&without_types(list)).map(Arc::new)
    }

    fn job_response(
        &self,
        job_order_id: &str,
    ) -> Result<(Option<JobResponse>, ReturnStatus), WoopsaError> {
        let method = "JobOrderResults/RequestJobResponseByJobOrderID";
        let outputs = self
            .remote
            .call(method, json!({"JobOrderID": job_order_id}))?;
        let status = ReturnStatus(decoded(&outputs["ReturnStatus"])?);
        let response: Option<JobResponse> = decoded(&outputs["JobResponse"])?;
        // Some servers return an empty structure together with a refusal.
        Ok((response.filter(|_| status.is_success()), status))
    }

    fn job_responses_in(
        &self,
        state: &[State],
    ) -> Result<(Vec<JobResponse>, ReturnStatus), WoopsaError> {
        let method = "JobOrderResults/RequestJobResponseByJobOrderState";
        let state: Value = state.iter().map(State::to_json).collect();
        let outputs = self.remote.call(method, json!({"JobOrderState": state}))?;
        let status = ReturnStatus(decoded(&outputs["ReturnStatus"])?);
        Ok((decoded(&outputs["JobResponses"])?, status))
    }

    fn capabilities(&self) -> Result<JobCapabilities, WoopsaError> {
        let read = |name: &str| self.remote.read(&format!("JobOrderControl/{name}"));
        let mut capabilities = JobCapabilities::default();
        capabilities.work_masters = decoded(&without_types(read("WorkMaster")?))?;
        capabilities.material_class_ids = decoded(&read("MaterialClassID")?)?;
        capabilities.material_definition_ids = decoded(&read("MaterialDefinitionID")?)?;
        capabilities.equipment_ids = decoded(&read("EquipmentID")?)?;
        capabilities.physical_asset_ids = decoded(&read("PhysicalAssetID")?)?;
        capabilities.personnel_ids = decoded(&read("PersonnelID")?)?;
        capabilities.max_job_orders = decoded(&read("MaxDownloadableJobOrders")?)?;
        Ok(capabilities)
    }

    fn events(&self) -> Arc<EventLog> {
        Arc::clone(&self.events)
    }
}

/// Variables name the type of each structure, although it is clear.
fn without_types(mut list: Value) -> Value {
    for item in list.as_array_mut().into_iter().flatten() {
        if let Some(fields) = item.as_object_mut() {
            fields.shift_remove("UaTypeId");
        }
    }
    list
}

pub struct Results {
    remote: Remote,
    pub events: Arc<EventLog>,
}

impl Results {
    fn answer(outputs: &Value) -> Result<ResultAnswer, WoopsaError> {
        let mut answer = ResultAnswer::default();
        answer.handle = decoded(&outputs["ResultHandle"])?;
        answer.error = decoded(&outputs["Error"])?;
        // Some servers return an empty structure if there is no result.
        let result: Option<ResultData> = decoded(&outputs["Result"])?;
        answer.result = result.filter(|result| !result.result_meta_data.result_id.is_empty());
        Ok(answer)
    }
}

impl ResultProvider for Results {
    fn latest(&self, timeout: i32) -> Result<ResultAnswer, WoopsaError> {
        let method = "ResultManagement/GetLatestResult";
        Self::answer(&self.remote.call(method, json!({"Timeout": timeout}))?)
    }

    fn by_id(&self, result_id: &str, timeout: i32) -> Result<ResultAnswer, WoopsaError> {
        let inputs = json!({"ResultId": result_id, "Timeout": timeout});
        Self::answer(&self.remote.call("ResultManagement/GetResultById", inputs)?)
    }

    fn find(&self, query: &ResultQuery) -> Result<ResultIdsAnswer, WoopsaError> {
        let inputs = json!({
            "Filter": query.filter.to_json(),
            "OrderedBy": query.ordered_by.to_json(),
            "MaxResults": query.max_results,
            "Timeout": query.timeout,
        });
        let outputs = (self.remote).call("ResultManagement/GetResultIdListFiltered", inputs)?;
        let mut answer = ResultIdsAnswer::default();
        answer.handle = decoded(&outputs["ResultHandle"])?;
        answer.result_ids = decoded(&outputs["ResultIdList"])?;
        answer.error = decoded(&outputs["Error"])?;
        Ok(answer)
    }

    fn release(&self, handle: u32) -> Result<i32, WoopsaError> {
        let inputs = json!({"ResultHandle": handle});
        let outputs = (self.remote).call("ResultManagement/ReleaseResultHandle", inputs)?;
        decoded(&outputs["Error"])
    }

    fn acknowledge(&self, result_ids: &[String]) -> Result<AcknowledgeAnswer, WoopsaError> {
        let inputs = json!({"ResultIds": result_ids});
        let outputs = (self.remote).call("ResultManagement/AcknowledgeResults", inputs)?;
        let mut answer = AcknowledgeAnswer::default();
        answer.error_per_result_id = decoded(&outputs["ErrorPerResultId"])?;
        answer.error = decoded(&outputs["Error"])?;
        Ok(answer)
    }

    fn results(&self) -> Result<Vec<Arc<ResultData>>, WoopsaError> {
        let link = self.remote.connection.link()?;
        let machine = &self.remote.machine;
        let Some((folder, _)) = link.find(machine, "ResultManagement/Results") else {
            return Ok(Vec::new());
        };
        let variables = link.nodes.iter().filter(|(path, node)| {
            let name = path
                .strip_prefix(folder)
                .and_then(|path| path.strip_prefix('/'));
            node.class == NodeClass::Variable && name.is_some_and(|name| !name.contains('/'))
        });
        let mut results = Vec::new();
        for (path, node) in variables {
            let value = self
                .remote
                .connection
                .runtime
                .block_on(link.read(node.id.clone()));
            let json = link
                .convert(|converter| converter.json(&value?))
                .map_err(failed)?;
            // The folder has a fixed number of variables, which may be unused.
            if !json.is_null() {
                let mut list = without_types(json!([json]));
                results.push((path, decoded::<ResultData>(&list[0].take())?));
            }
        }
        results.sort_by_key(|(path, _)| (path.len(), path.to_string()));
        Ok(results
            .into_iter()
            .map(|(_, result)| Arc::new(result))
            .collect())
    }

    fn events(&self) -> Arc<EventLog> {
        Arc::clone(&self.events)
    }
}

/// Takes over the value of a variable; `None` if it is not known any more.
type Update = Box<dyn Fn(Option<&Value>) + Send + Sync>;

pub struct Feed {
    /// End of the path of the variable.
    pub end: String,
    pub update: Update,
}

/// What has to be kept up to date for a machine.
pub struct Bridged {
    pub name: Arc<str>,
    pub feeds: Vec<Feed>,
    pub jobs: Option<Arc<Jobs>>,
    pub results: Option<Arc<Results>>,
}

fn feed<T>(end: impl Into<String>, target: &Arc<T>, update: fn(&T, Option<&Value>)) -> Feed
where
    T: Send + Sync + 'static,
{
    let target = Arc::clone(target);
    Feed {
        end: end.into(),
        update: Box::new(move |value| update(&target, value)),
    }
}

/// The states of the state machines have fixed node ids.
fn state<T: Copy>(states: &[(u32, T)], value: Option<&Value>) -> Option<T> {
    let id = value?.as_str()?;
    let number = id.strip_prefix(&format!("nsu={MACHINERY};i="))?;
    let number: u32 = number.parse().ok()?;
    let found = states.iter().find(|(state, _)| *state == number);
    found.map(|(_, state)| *state)
}

const ITEM_STATES: &[(u32, MachineryItemState)] = &[
    (5004, MachineryItemState::OutOfService),
    (5005, MachineryItemState::NotAvailable),
    (5006, MachineryItemState::Executing),
    (5007, MachineryItemState::NotExecuting),
];
const OPERATION_MODES: &[(u32, OperationMode)] = &[
    (5024, OperationMode::None),
    (5025, OperationMode::Maintenance),
    (5026, OperationMode::Processing),
    (5027, OperationMode::Setup),
];

/// Finds the building blocks of a machine.
pub async fn discover(
    connection: &Arc<Connection>,
    link: &Link,
    name: &str,
) -> Result<(Machine, Bridged), Error> {
    let remote = Remote {
        connection: Arc::clone(connection),
        machine: name.into(),
    };
    let mut feeds = Vec::new();
    let mut nameplate = serde_json::Map::new();
    for (field, _, _) in Identification::fields() {
        let end = format!("Identification/{field}");
        if link.find(name, &end).is_some() {
            nameplate.insert(field.into(), link.read_json(name, &end).await?);
        }
    }
    let mut machine = Machine::new(name, &Identification::from_json(nameplate.into())?)?;

    let end = "MachineryItemState/CurrentState/Id";
    if link.find(name, end).is_some() {
        let current = Arc::new(Current::default());
        machine = machine.with_state(&current);
        feeds.push(feed(end, &current, |current, value| {
            current.set(state(ITEM_STATES, value));
        }));
    }
    let end = "MachineryOperationMode/CurrentState/Id";
    if link.find(name, end).is_some() {
        let current = Arc::new(Current::default());
        machine = machine.with_operation_mode(&current);
        feeds.push(feed(end, &current, |current, value| {
            current.set(state(OPERATION_MODES, value));
        }));
    }

    for (value_name, path) in process_values(link, name) {
        match process_value(&remote, link, &path).await {
            Ok(value) => {
                let value = Arc::new(value);
                machine = machine.with_process_value(&value_name, &value)?;
                process_value_feeds(&mut feeds, link, name, &path, &value);
            }
            Err(error) => eprintln!("{name}: the process value {value_name} is left out: {error}"),
        }
    }

    for ((resource, point), measurements) in metering_points(link, name).await? {
        let end = format!("Consumption/{}/{point}", resource.name());
        let tag = link.read_json(name, &format!("{end}/ApplicationTag")).await;
        let tag: String = decoded(&tag.unwrap_or_default())?;
        let metering = Arc::new(MeteringPoint::new(resource, point, tag, &measurements));
        machine = machine.with_metering_point(&metering)?;
        for measurement in measurements {
            let target = Arc::clone(&metering);
            feeds.push(Feed {
                end: format!("{end}/{}", measurement.name()),
                update: Box::new(move |value| {
                    let number = value.and_then(Value::as_f64);
                    // Only numbers of JSON get here, and those are finite.
                    let _ = target.set(measurement, number);
                }),
            });
        }
    }

    let mut bridged = Bridged {
        name: name.into(),
        feeds,
        jobs: None,
        results: None,
    };
    if link.find(name, "JobOrderControl/JobOrderList").is_some() {
        let jobs = Arc::new(Jobs {
            remote: remote.clone(),
            events: Arc::default(),
        });
        machine = machine.with_jobs(jobs.clone());
        bridged.jobs = Some(jobs);
    }
    if link
        .find(name, "ResultManagement/GetLatestResult")
        .is_some()
    {
        let results = Arc::new(Results {
            remote,
            events: Arc::default(),
        });
        machine = machine.with_results(results.clone());
        bridged.results = Some(results);
    }
    Ok((machine, bridged))
}

/// Everything with an `AnalogSignal`, wherever the server has put it: its name
/// and its path below the machine.
fn process_values(link: &Link, machine: &str) -> BTreeMap<String, String> {
    let mut found = BTreeMap::<String, String>::new();
    for path in link.nodes.keys() {
        let inner = path
            .strip_prefix(machine)
            .and_then(|path| path.strip_prefix('/'));
        let Some(value) = inner.and_then(|path| path.strip_suffix("/AnalogSignal")) else {
            continue;
        };
        let name = value.rsplit('/').next().unwrap_or(value).to_string();
        let known = found.entry(name).or_insert_with(|| value.into());
        if (value.len(), value) < (known.len(), known) {
            *known = value.into();
        }
    }
    found
}

async fn limits(link: &Link, machine: &str, path: &str, suffix: &str) -> Result<Limits, Error> {
    let mut limits = Limits::default();
    for (name, limit) in [
        ("LowLow", &mut limits.low_low),
        ("Low", &mut limits.low),
        ("High", &mut limits.high),
        ("HighHigh", &mut limits.high_high),
    ] {
        let end = format!("{path}/{name}{suffix}");
        if link.find(machine, &end).is_some() {
            *limit = link.read_json(machine, &end).await?.as_f64();
        }
    }
    Ok(limits)
}

async fn process_value(remote: &Remote, link: &Link, path: &str) -> Result<ProcessValue, Error> {
    let machine = &*remote.machine;
    let read = async |name: &str| link.read_json(machine, &format!("{path}/{name}")).await;
    let tag: String = decoded(&read("SignalTag").await.unwrap_or_default())?;
    let unit: EuInformation = structure(read("AnalogSignal/EngineeringUnits").await?)?;
    let range: Range = structure(read("AnalogSignal/EURange").await?)?;
    let mut value = ProcessValue::new(tag, unit, range)?
        .with_limits(limits(link, machine, &format!("{path}/AnalogSignal"), "Limit").await?)?;
    let setpoint = format!("{path}/ProcessValueSetpoint");
    let Some((_, node)) = link.find(machine, &setpoint) else {
        return Ok(value);
    };
    let current = link.read_json(machine, &setpoint).await?.as_f64();
    value = value.with_setpoint(current.unwrap_or_default())?;
    let deviations = limits(link, machine, &setpoint, "Deviation").await?;
    if deviations != Limits::default() {
        let mut in_percent = false;
        for name in ["LowLow", "Low", "High", "HighHigh"] {
            let unit = format!("ProcessValueSetpoint/{name}Deviation/EngineeringUnits");
            if let Ok(unit) = read(&unit).await {
                let unit: EuInformation = structure(unit)?;
                in_percent |= unit.unit_id == EuInformation::unece("P1", "%", "percent").unit_id;
            }
        }
        value = if in_percent {
            value.with_deviations_in_percent(deviations)?
        } else {
            value.with_deviations(deviations)?
        };
    }
    const CURRENT_WRITE: u8 = 2;
    if link.access_level(&node.id).await? & CURRENT_WRITE != 0 {
        let remote = remote.clone();
        value = value.with_setpoint_writer(move |number| remote.write(&setpoint, number))?;
    }
    Ok(value)
}

/// A structure as the value of a variable, which names its type.
fn structure<T: Encoding>(json: Value) -> Result<T, Error> {
    Ok(decoded(&without_types(json!([json]))[0])?)
}

fn process_value_feeds(
    feeds: &mut Vec<Feed>,
    link: &Link,
    machine: &str,
    path: &str,
    value: &Arc<ProcessValue>,
) {
    // Values that are not finite are as good as unknown: JSON has none.
    let end = format!("{path}/AnalogSignal");
    feeds.push(feed(end, value, |target, value| {
        match value.and_then(Value::as_f64) {
            Some(number) if target.set(number).is_ok() => {}
            _ => target.clear(),
        }
    }));
    let end = format!("{path}/ProcessValueSetpoint");
    if link.find(machine, &end).is_some() {
        feeds.push(feed(end, value, |target, value| {
            match value.and_then(Value::as_f64) {
                Some(number) if target.set_setpoint(number).is_ok() => {}
                _ => target.clear_setpoint(),
            }
        }));
    }
    let end = format!("{path}/Status");
    if link.find(machine, &end).is_some() {
        feeds.push(feed(end, value, |target, value| {
            let number = value.and_then(Value::as_i64);
            let number = number.and_then(|number| i32::try_from(number).ok());
            target.set_status(number.and_then(ProcessValueStatus::from_number));
        }));
    }
}

type Points = BTreeMap<(usize, String), Vec<Measurement>>;

/// `Consumption/<resource>/<metering point>/<measurement>` with names and units
/// of the specification.
async fn metering_points(
    link: &Link,
    machine: &str,
) -> Result<Vec<((Resource, String), Vec<Measurement>)>, Error> {
    let mut points = Points::new();
    let prefix = format!("{machine}/");
    for path in link.nodes.keys().filter(|path| path.starts_with(&prefix)) {
        let names: Vec<&str> = path.split('/').collect();
        let [.., "Consumption", resource, point, measurement] = names[..] else {
            continue;
        };
        let resource = Resource::ALL
            .iter()
            .position(|known| known.name() == resource);
        let measurement = Measurement::ALL
            .iter()
            .find(|known| known.name() == measurement);
        let (Some(resource), Some(measurement)) = (resource, measurement) else {
            continue;
        };
        let end = format!("{}/EngineeringUnits", names[1..].join("/"));
        let unit = link.read_json(machine, &end).await;
        // The specification demands one unit. A guess could be wrong by a
        // factor of 1000.
        match unit.and_then(structure::<EuInformation>) {
            Ok(unit) if unit.unit_id == measurement.unit().unit_id => {}
            Ok(unit) => {
                let unit = unit.display_name.text;
                eprintln!("{path} is left out, because its unit is {unit:?}");
                continue;
            }
            Err(error) => {
                eprintln!("{path} is left out, because its unit is unknown: {error}");
                continue;
            }
        }
        let known = points.entry((resource, point.into())).or_default();
        if !known.contains(measurement) {
            known.push(*measurement);
        }
    }
    let mut result = Vec::new();
    for ((resource, point), mut measurements) in points {
        measurements.sort_by_key(|measurement| measurement.name());
        result.push(((Resource::ALL[resource], point), measurements));
    }
    Ok(result)
}

/// Where the events of a building block can be subscribed to.
pub async fn notifier(link: &Link, machine: &str, candidates: &[&str]) -> Option<NodeId> {
    for end in candidates {
        if let Some((_, node)) = link.find(machine, end)
            && link
                .event_notifier(&node.id)
                .await
                .is_ok_and(|bits| bits & 1 != 0)
        {
            return Some(node.id.clone());
        }
    }
    None
}
