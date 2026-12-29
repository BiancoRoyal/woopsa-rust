//! Access to a machine through a WOOPSA client.

use std::collections::HashMap;
use std::marker::PhantomData;
use std::time::Duration;

use serde_json::{Map, Value};

use super::encoding::{DecodeError, Encoding, LocalizedText, Structure, decode, object};
use super::events::EventPage;
use super::jobs::{ControlCommand, OrderCommand, status_from};
use super::monitoring::{
    Identification, MachineryItemState, Measurement, NO_VALUE, OperationMode, ProcessValueStatus,
    Resource,
};
use super::nodes::{decoded, encoded};
use super::results::{AcknowledgeAnswer, ResultAnswer, ResultIdsAnswer, ResultQuery};
use super::types::{
    EuInformation, JobEvent, JobOrder, JobOrderAndState, JobResponse, Range, ResultEvent,
    ReturnStatus, State,
};
use crate::client::{SubscriptionChannel, WoopsaClient};
use crate::error::WoopsaError;
use crate::value::{WoopsaValue, WoopsaValueType};

const JOB_CONTROL: &str = "JobManagement/JobOrderControl";
const JOB_RESULTS: &str = "JobManagement/JobOrderResults";
const JOB_EVENTS: &str = "JobManagement/JobOrderStatusEvents";
const RESULTS: &str = "ResultManagement";
const RESULT_EVENTS: &str = "ResultManagement/ResultReadyEvents";

/// Operates a machine that a WOOPSA server provides.
///
/// ```no_run
/// use woopsa::client::WoopsaClient;
/// use woopsa::machinery::{JobOrder, MachineClient, OrderCommand};
///
/// # async fn example() -> Result<(), woopsa::WoopsaError> {
/// let client = WoopsaClient::new("http://localhost:8081/woopsa")?;
/// let press = MachineClient::new(&client, "Machines/Press");
/// let status = press
///     .submit(OrderCommand::StoreAndStart, &JobOrder::new("4711"), &[])
///     .await?;
/// println!("The machine says: {status}");
/// # Ok(())
/// # }
/// ```
#[derive(Debug, Clone)]
pub struct MachineClient {
    client: WoopsaClient,
    path: String,
}

/// A process value as it was read.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct ProcessValueReading {
    /// Unique name in the plant.
    pub signal_tag: String,
    /// The current value; `None` if the machine does not know it.
    pub value: Option<f64>,
    /// Unit of the value.
    pub unit: EuInformation,
    /// What the value is in normal operation.
    pub range: Range,
    /// Which limit is reached.
    pub status: ProcessValueStatus,
    /// What the value should be.
    pub setpoint: Option<f64>,
}

fn take<T: Encoding>(map: &mut Map<String, Value>, name: &str) -> Result<T, DecodeError> {
    decode(map.remove(name).unwrap_or_default()).map_err(|e: DecodeError| e.within(name))
}

fn names(meta: &Value, kind: &str) -> Vec<String> {
    let entries = meta[kind].as_array().map_or(&[][..], Vec::as_slice);
    (entries.iter())
        .filter_map(|entry| entry["Name"].as_str().or(entry.as_str()))
        .map(str::to_string)
        .collect()
}

impl MachineClient {
    /// A machine at a path such as `Machines/Press`.
    #[must_use]
    pub fn new(client: &WoopsaClient, path: &str) -> Self {
        MachineClient {
            client: client.clone(),
            path: format!("{}/MachineryBuildingBlocks", path.trim_matches('/')),
        }
    }

    /// Names of the machines of a server.
    pub async fn machines(client: &WoopsaClient) -> Result<Vec<String>, WoopsaError> {
        Ok(names(&client.meta("Machines").await?, "Items"))
    }

    fn at(&self, path: &str) -> String {
        format!("{}/{path}", self.path)
    }

    async fn read(&self, path: &str) -> Result<WoopsaValue, WoopsaError> {
        self.client.read(&self.at(path)).await
    }

    async fn invoke(
        &self,
        path: &str,
        arguments: impl IntoIterator<Item = (&str, WoopsaValue)>,
    ) -> Result<WoopsaValue, WoopsaError> {
        let arguments: HashMap<_, _> = (arguments.into_iter())
            .map(|(name, value)| (name.to_string(), value))
            .collect();
        self.client.invoke(&self.at(path), &arguments).await
    }

    /// Names of the building blocks that the machine has.
    pub async fn building_blocks(&self) -> Result<Vec<String>, WoopsaError> {
        Ok(names(&self.client.meta(&self.path).await?, "Items"))
    }

    /// The nameplate.
    pub async fn identification(&self) -> Result<Identification, WoopsaError> {
        let meta = self.client.meta(&self.at("Identification")).await?;
        let mut fields = Map::new();
        for (name, data_type, _) in Identification::fields() {
            if !names(&meta, "Properties").iter().any(|known| known == name) {
                continue;
            }
            let value = self.read(&format!("Identification/{name}")).await?;
            let json = match data_type.as_str() {
                "String" | "DateTime" => value.as_text().into(),
                _ => serde_json::from_str(value.as_text())?,
            };
            fields.insert(name.into(), json);
        }
        Ok(Identification::from_json(fields.into())?)
    }

    async fn number(&self, path: &str) -> Result<i32, WoopsaError> {
        let number = self.read(path).await?.as_i64()?;
        i32::try_from(number).map_err(|_| WoopsaError::other(format!("{path} is {number}")))
    }

    /// What the machine is doing.
    pub async fn state(&self) -> Result<MachineryItemState, WoopsaError> {
        let number = self
            .number("MachineryItemState/CurrentState/Number")
            .await?;
        MachineryItemState::from_number(number)
            .ok_or_else(|| WoopsaError::other(format!("There is no MachineryItemState {number}")))
    }

    /// What the machine is being used for.
    pub async fn operation_mode(&self) -> Result<OperationMode, WoopsaError> {
        let path = "MachineryOperationMode/CurrentState/Number";
        let number = self.number(path).await?;
        OperationMode::from_number(number)
            .ok_or_else(|| WoopsaError::other(format!("There is no OperationMode {number}")))
    }

    /// Names of the process values.
    pub async fn process_values(&self) -> Result<Vec<String>, WoopsaError> {
        let meta = self.client.meta(&self.at("Monitoring/Process")).await?;
        Ok(names(&meta, "Items"))
    }

    /// Everything about a process value except for its limits.
    pub async fn process_value(&self, name: &str) -> Result<ProcessValueReading, WoopsaError> {
        let at = |path: &str| format!("Monitoring/Process/{name}/{path}");
        let status = self.number(&at("Status/Value")).await?;
        let meta = self.client.meta(&self.at(&at(""))).await?;
        let has_setpoint =
            (names(&meta, "Items").iter()).any(|item| item == "ProcessValueSetpoint");
        Ok(ProcessValueReading {
            signal_tag: self.read(&at("SignalTag")).await?.as_text().to_string(),
            value: self.known(&at("AnalogSignal/Value")).await?,
            unit: decoded(&self.read(&at("AnalogSignal/EngineeringUnits")).await?)?,
            range: decoded(&self.read(&at("AnalogSignal/EURange")).await?)?,
            status: ProcessValueStatus::from_number(status)
                .ok_or_else(|| WoopsaError::other(format!("There is no status {status}")))?,
            setpoint: if has_setpoint {
                self.known(&at("ProcessValueSetpoint/Value")).await?
            } else {
                None
            },
        })
    }

    /// A number, or `None` if the server answers that it has no value.
    async fn known(&self, path: &str) -> Result<Option<f64>, WoopsaError> {
        match self.read(path).await {
            Ok(value) if value.value_type() == WoopsaValueType::Null => Ok(None),
            Ok(value) => value.as_f64().map(Some),
            // Any other error says nothing about the value.
            Err(WoopsaError::Other(why)) if why == NO_VALUE => Ok(None),
            Err(error) => Err(error),
        }
    }

    /// Changes the setpoint of a process value; returns what was applied.
    pub async fn set_setpoint(&self, name: &str, value: f64) -> Result<f64, WoopsaError> {
        let path = format!("Monitoring/Process/{name}/ProcessValueSetpoint/Value");
        self.client
            .write(&self.at(&path), &value.into())
            .await?
            .as_f64()
    }

    /// What is measured at a metering point such as `Main`.
    pub async fn measurement(
        &self,
        resource: Resource,
        metering_point: &str,
        measurement: Measurement,
    ) -> Result<f64, WoopsaError> {
        let (resource, measurement) = (resource.name(), measurement.name());
        let path =
            format!("Monitoring/Consumption/{resource}/{metering_point}/{measurement}/Value");
        self.read(&path).await?.as_f64()
    }

    /// Adds or replaces a job order.
    pub async fn submit(
        &self,
        command: OrderCommand,
        order: &JobOrder,
        comment: &[LocalizedText],
    ) -> Result<ReturnStatus, WoopsaError> {
        let path = format!("{JOB_CONTROL}/{}", command.name());
        let comment = encoded(&comment.to_vec());
        let arguments = [("JobOrder", encoded(order)), ("Comment", comment)];
        status_from(&self.invoke(&path, arguments).await?)
    }

    /// Changes the state of a job order.
    pub async fn control(
        &self,
        command: ControlCommand,
        job_order_id: &str,
        comment: &[LocalizedText],
    ) -> Result<ReturnStatus, WoopsaError> {
        let path = format!("{JOB_CONTROL}/{}", command.name());
        let comment = encoded(&comment.to_vec());
        let arguments = [("JobOrderID", job_order_id.into()), ("Comment", comment)];
        status_from(&self.invoke(&path, arguments).await?)
    }

    /// All job orders in the order of their execution.
    pub async fn job_orders(&self) -> Result<Vec<JobOrderAndState>, WoopsaError> {
        decoded(&self.read(&format!("{JOB_CONTROL}/JobOrderList")).await?)
    }

    /// The responses of all job orders whose execution has begun.
    pub async fn job_responses(&self) -> Result<Vec<JobResponse>, WoopsaError> {
        decoded(
            &self
                .read(&format!("{JOB_RESULTS}/JobOrderResponseList"))
                .await?,
        )
    }

    /// The response of one job order.
    pub async fn job_response(
        &self,
        job_order_id: &str,
    ) -> Result<(Option<JobResponse>, ReturnStatus), WoopsaError> {
        let path = format!("{JOB_RESULTS}/RequestJobResponseByJobOrderID");
        let arguments = [("JobOrderID", job_order_id.into())];
        let mut answer = object(self.invoke(&path, arguments).await?.as_json()?)?;
        let status = ReturnStatus(take(&mut answer, "ReturnStatus")?);
        Ok((take(&mut answer, "JobResponse")?, status))
    }

    /// The responses of all job orders in a state, see [`State::entries`].
    pub async fn job_responses_in(
        &self,
        state: &[State],
    ) -> Result<(Vec<JobResponse>, ReturnStatus), WoopsaError> {
        let path = format!("{JOB_RESULTS}/RequestJobResponseByJobOrderState");
        let arguments = [("JobOrderState", encoded(&state.to_vec()))];
        let mut answer = object(self.invoke(&path, arguments).await?.as_json()?)?;
        let status = ReturnStatus(take(&mut answer, "ReturnStatus")?);
        Ok((take(&mut answer, "JobResponses")?, status))
    }

    /// Every change of the state of a job order from now on.
    pub async fn job_events(&self) -> Result<EventStream<JobEvent>, WoopsaError> {
        EventStream::open(self, JOB_EVENTS).await
    }

    fn result_answer(value: &WoopsaValue) -> Result<ResultAnswer, WoopsaError> {
        let mut answer = object(value.as_json()?)?;
        Ok(ResultAnswer {
            handle: take(&mut answer, "ResultHandle")?,
            result: take(&mut answer, "Result")?,
            error: take(&mut answer, "Error")?,
        })
    }

    /// The result that was created last. `timeout` tells how many milliseconds
    /// it will be needed.
    pub async fn latest_result(&self, timeout: i32) -> Result<ResultAnswer, WoopsaError> {
        let path = format!("{RESULTS}/GetLatestResult");
        let arguments = [("Timeout", timeout.into())];
        Self::result_answer(&self.invoke(&path, arguments).await?)
    }

    /// One result. `timeout` tells how many milliseconds it will be needed.
    pub async fn result(&self, result_id: &str, timeout: i32) -> Result<ResultAnswer, WoopsaError> {
        let path = format!("{RESULTS}/GetResultById");
        let arguments = [("ResultId", result_id.into()), ("Timeout", timeout.into())];
        Self::result_answer(&self.invoke(&path, arguments).await?)
    }

    /// The ids of some results.
    pub async fn find_results(&self, query: &ResultQuery) -> Result<ResultIdsAnswer, WoopsaError> {
        let path = format!("{RESULTS}/GetResultIdListFiltered");
        let arguments = [
            ("Filter", encoded(&query.filter)),
            ("OrderedBy", encoded(&query.ordered_by)),
            ("MaxResults", i64::from(query.max_results).into()),
            ("Timeout", query.timeout.into()),
        ];
        let mut answer = object(self.invoke(&path, arguments).await?.as_json()?)?;
        Ok(ResultIdsAnswer {
            handle: take(&mut answer, "ResultHandle")?,
            result_ids: take(&mut answer, "ResultIdList")?,
            error: take(&mut answer, "Error")?,
        })
    }

    /// Tells the machine that a result is not needed any more. Returns 0 for
    /// success.
    pub async fn release_result(&self, handle: u32) -> Result<i64, WoopsaError> {
        let path = format!("{RESULTS}/ReleaseResultHandle");
        let arguments = [("ResultHandle", i64::from(handle).into())];
        self.invoke(&path, arguments).await?.as_i64()
    }

    /// Tells the machine that results have been stored, so it can remove them.
    pub async fn acknowledge_results(
        &self,
        result_ids: &[String],
    ) -> Result<AcknowledgeAnswer, WoopsaError> {
        let path = format!("{RESULTS}/AcknowledgeResults");
        let arguments = [("ResultIds", encoded(&result_ids.to_vec()))];
        let mut answer = object(self.invoke(&path, arguments).await?.as_json()?)?;
        Ok(AcknowledgeAnswer {
            error_per_result_id: take(&mut answer, "ErrorPerResultId")?,
            error: take(&mut answer, "Error")?,
        })
    }

    /// Every new result from now on.
    pub async fn result_events(&self) -> Result<EventStream<ResultEvent>, WoopsaError> {
        EventStream::open(self, RESULT_EVENTS).await
    }
}

/// Events of a machine as they happen.
///
/// Nothing is missed when the connection breaks for a while: the events are
/// fetched by their number afterwards.
#[derive(Debug)]
pub struct EventStream<T> {
    machine: MachineClient,
    path: &'static str,
    channel: SubscriptionChannel,
    after: i64,
    events: PhantomData<fn() -> T>,
}

const INTERVAL: Duration = Duration::from_millis(100);

impl<T: Encoding> EventStream<T> {
    async fn open(machine: &MachineClient, path: &'static str) -> Result<Self, WoopsaError> {
        let latest = format!("{path}/LastEventNumber");
        let after = machine.read(&latest).await?.as_i64()?;
        let mut channel = SubscriptionChannel::create(&machine.client, 10).await?;
        (channel.register(&machine.at(&latest), INTERVAL, INTERVAL)).await?;
        Ok(EventStream {
            machine: machine.clone(),
            path,
            channel,
            after,
            events: PhantomData,
        })
    }

    /// Continues after the event with this number, which an earlier stream has
    /// returned; 0 starts with the oldest event the machine still has.
    #[must_use]
    pub fn starting_after(mut self, number: i64) -> Self {
        self.after = number;
        self
    }

    /// Waits for the next events. [`EventPage::lost`] tells whether there were
    /// others before them that are no longer available, for example because the
    /// server was restarted; only then the page may be empty.
    ///
    /// Dropping the future, e.g. in `select!`, loses no events.
    pub async fn next(&mut self) -> Result<EventPage<T>, WoopsaError> {
        loop {
            let path = format!("{}/GetEvents", self.path);
            let arguments = [("After", self.after.into())];
            let page = self.machine.invoke(&path, arguments).await?.as_json()?;
            let page = EventPage::from_json(page)?;
            if let Some(last) = page.events.last() {
                self.after = last.number;
                return Ok(page);
            }
            if page.lost {
                self.after = page.last_number;
                return Ok(page);
            }
            match self.channel.wait_notifications().await {
                // Notifications only tell that it is time to have a look.
                Ok(_) | Err(WoopsaError::NotificationsLost(_)) => {}
                Err(error) => return Err(error),
            }
        }
    }
}
