//! Operates two machines in the same way and compares everything they answer.
//!
//! ```text
//! compare http://127.0.0.1:8080/woopsa http://127.0.0.1:8081/woopsa [orders.jsonl]
//! ```
//!
//! The first one is the example `machinery_server`, the second one the OPC UA
//! server in `interop/opcua-machinery-server` behind the bridge. Only times and
//! ids that a server makes up are replaced before the comparison.
//!
//! The optional file is what the OPC UA server has written about the job orders
//! it received, in the JSON of its own SDK.

use std::collections::BTreeSet;
use std::time::Duration;

use serde_json::{Value, json};
use woopsa::WoopsaError;
use woopsa::client::WoopsaClient;
use woopsa::machinery::{
    AcknowledgeAnswer, ContentFilter, ControlCommand, Encoding, EventStream, FilterOperator,
    JobEvent, JobOrder, JobState, MachineClient, Measurement, OrderCommand, Parameter, Resource,
    ResultAnswer, ResultIdsAnswer, ResultQuery, State, ordered_by,
};

type Error = Box<dyn std::error::Error + Send + Sync>;

const PAUSE: Duration = Duration::from_millis(20);

/// Where the official .NET packages 2.0.4 answer differently, and why that is
/// no error of the Rust server. Any other difference is a failure.
struct Known {
    /// Beginning of the step
    step: &'static str,
    /// End of the path to the field
    field: &'static str,
    /// The two values as JSON; `None` stands for a missing field
    values: fn(Option<&Value>, Option<&Value>) -> bool,
    reason: &'static str,
}

fn is(value: Option<&Value>, expected: Value) -> bool {
    value == Some(&expected)
}

const KNOWN: &[Known] = &[
    Known {
        step: "",
        field: ".StateText.Locale",
        values: |rust, net| is(rust, json!("en")) && net.is_none(),
        reason: ".NET does not tell the language of the texts of states",
    },
    Known {
        step: "",
        field: ".ReferenceTypeId",
        values: |rust, net| is(rust, json!("i=47")) && is(net, json!("i=117")),
        reason: "both HasComponent and HasSubStateMachine lead to the substates in the NodeSet",
    },
    Known {
        step: "event of",
        field: ".TargetName",
        values: same_name,
        reason: "the names in the status stream of .NET have no namespace, those in its lists do",
    },
    Known {
        step: "responses after clearing",
        field: "",
        values: |rust, net| is(rust, json!([])) && is(net, json!(["job-1", "job-2"])),
        reason: "OPC 10031-4, 6.2.7.1: an order that is removed from JobOrderList \
                 shall also be removed from JobOrderResponseList; .NET keeps it",
    },
    Known {
        step: "release again",
        field: "",
        values: |rust, net| is(rust, json!(-3)) && net.is_some_and(|net| net["fails"].is_string()),
        reason: "own numbers below 0 are allowed; .NET lets the call fail instead",
    },
    Known {
        step: "result unknown",
        field: "[1]",
        values: |rust, net| is(rust, json!(-1)) && is(net, json!(NET_UNKNOWN)),
        reason: "own numbers below 0 are allowed",
    },
    Known {
        step: "acknowledge",
        field: "[0][1]",
        values: |rust, net| is(rust, json!(-1)) && is(net, json!(NET_UNKNOWN)),
        reason: "own numbers below 0 are allowed",
    },
    Known {
        step: "acknowledge",
        field: "[1]",
        values: |rust, net| is(rust, json!(-1)) && is(net, json!(0)),
        reason: "OPC 40001-101, Table 12: Error shall not be 0 if any id was not \
                 acknowledged; .NET returns 0",
    },
    Known {
        step: "acknowledge, second",
        field: "",
        values: |rust, net| is(rust, json!(-1)) && is(net, json!(0)),
        reason: "servers may release results after the first time; .NET keeps them",
    },
    Known {
        step: "find none",
        field: "[2]",
        values: |rust, net| is(rust, json!(true)) && is(net, json!(false)),
        reason: "an empty list may have a handle or none",
    },
    Known {
        step: "find unknown field",
        field: "[1]",
        values: |rust, net| is(rust, json!(-2)) && is(net, json!(0)),
        reason: "Rust reports a field that does not exist, .NET finds nothing",
    },
];

/// Data types that OPC 40001-3, Table 1 demands: `UInt32`, `Double` and an
/// enumeration.
const RESPONSE_TYPES: [(&str, i32); 3] =
    [("RunsCompleted", 7), ("GoodQuantity", 11), ("JobResult", 6)];

/// Both servers could make the same mistake.
fn check_types(response: &Value) -> Result<(), Error> {
    let data = response["JobResponseData"]
        .as_array()
        .ok_or("there is no data")?;
    for (id, expected) in RESPONSE_TYPES {
        let entry = data.iter().find(|entry| entry["ID"] == id);
        let entry = entry.ok_or_else(|| format!("{id} is missing"))?;
        if entry["Value"]["UaType"] != expected {
            return Err(format!("{id} has the wrong type: {entry}").into());
        }
    }
    Ok(())
}

/// Uses every field of every structure.
const FULL_ORDER: &str = include_str!("../../full_order.json");

/// `BadNotFound` as a signed number
const NET_UNKNOWN: i64 = -2143420416;

fn same_name(rust: Option<&Value>, net: Option<&Value>) -> bool {
    let (rust, net) = (rust.and_then(Value::as_str), net.and_then(Value::as_str));
    let name = rust.and_then(|rust| rust.rsplit(';').next());
    name.is_some() && name == net
}

type Difference<'a> = (String, Option<&'a Value>, Option<&'a Value>);

/// All fields that differ, with the path to each.
fn differences<'a>(path: &str, one: &'a Value, two: &'a Value, found: &mut Vec<Difference<'a>>) {
    match (one, two) {
        (Value::Object(first), Value::Object(second)) => {
            for name in first.keys().chain(second.keys()).collect::<BTreeSet<_>>() {
                let path = format!("{path}.{name}");
                match (first.get(name), second.get(name)) {
                    (Some(one), Some(two)) => differences(&path, one, two, found),
                    (one, two) => found.push((path, one, two)),
                }
            }
        }
        (Value::Array(first), Value::Array(second)) if first.len() == second.len() => {
            for (index, (one, two)) in first.iter().zip(second).enumerate() {
                differences(&format!("{path}[{index}]"), one, two, found);
            }
        }
        _ if one != two => found.push((path.to_string(), Some(one), Some(two))),
        _ => {}
    }
}

struct Run {
    machine: MachineClient,
    trace: Vec<(String, Value)>,
}

/// Replaces what cannot be the same.
fn normalized(mut value: Value) -> Value {
    fn walk(value: &mut Value) {
        match value {
            Value::Object(map) => {
                for (name, value) in map.iter_mut() {
                    match &**name {
                        "StartTime" | "EndTime" | "CreationTime" if value.is_string() => {
                            // Times of the full order are in 2026-12-29T10.
                            if !value.as_str().unwrap().starts_with("2026-12-29T10:00:00") {
                                *value = "<time>".into();
                            }
                        }
                        "JobResponseID" => *value = "<id>".into(),
                        _ => walk(value),
                    }
                }
            }
            Value::Array(values) => values.iter_mut().for_each(walk),
            _ => {}
        }
    }
    walk(&mut value);
    value
}

/// A call that fails is an answer as well.
fn outcome<T>(result: Result<T, WoopsaError>, json: impl FnOnce(T) -> Value) -> Value {
    result.map_or_else(|error| json!({"fails": error.to_string()}), json)
}

impl Run {
    fn note(&mut self, what: impl Into<String>, value: Value) {
        self.trace.push((what.into(), normalized(value)));
    }

    async fn state(&self, id: &str) -> Result<Option<Vec<State>>, Error> {
        let orders = self.machine.job_orders().await?;
        let order = orders
            .into_iter()
            .find(|order| order.job_order.job_order_id == id);
        Ok(order.map(|order| order.state))
    }

    async fn wait_for(&self, id: &str, state: JobState) -> Result<(), Error> {
        for _ in 0..500 {
            if (self.state(id).await?).is_some_and(|now| State::job_state(&now) == Some(state)) {
                return Ok(());
            }
            tokio::time::sleep(PAUSE).await;
        }
        Err(format!("{id} is never {state:?}").into())
    }

    async fn submit(&self, command: OrderCommand, id: &str, runs: u32) -> Result<u64, Error> {
        let mut order = JobOrder::new(id);
        order.job_order_parameters = Some(vec![Parameter::new("RunsPlanned", runs)]);
        Ok(self.machine.submit(command, &order, &[]).await?.0)
    }

    async fn control(&self, command: ControlCommand, id: &str) -> Result<u64, Error> {
        Ok(self.machine.control(command, id, &[]).await?.0)
    }

    /// What is seen of a machine that does nothing.
    async fn description(&mut self) -> Result<(), Error> {
        let machine = self.machine.clone();
        self.note("identification", machine.identification().await?.to_json());
        self.note("blocks", json!(machine.building_blocks().await?));
        self.note("state", json!(format!("{:?}", machine.state().await?)));
        self.note(
            "mode",
            json!(format!("{:?}", machine.operation_mode().await?)),
        );
        self.note("process values", json!(machine.process_values().await?));
        let pressure = machine.process_value("Pressure").await?;
        self.note("pressure", json!(format!("{pressure:?}")));
        let power = Measurement::AcActivePowerTotal;
        let power = machine
            .measurement(Resource::Electricity, "Main", power)
            .await?;
        self.note("power", json!(power));
        for value in [150.5, 180.0] {
            let set = machine.set_setpoint("Pressure", value).await?;
            let read = machine.process_value("Pressure").await?.setpoint;
            self.note(format!("setpoint {value}"), json!([set, read]));
        }
        Ok(())
    }

    /// All fields of all structures there and back.
    async fn full_order(&mut self) -> Result<(), Error> {
        let sent: Value = serde_json::from_str(FULL_ORDER)?;
        let order = JobOrder::from_json(sent)?;
        let id = order.job_order_id.clone();
        for attempt in ["first", "same id again"] {
            let status = self
                .machine
                .submit(OrderCommand::Store, &order, &[])
                .await?;
            self.note(format!("full order, {attempt}"), json!(status.0));
        }
        let orders = self.machine.job_orders().await?;
        let kept = orders
            .into_iter()
            .find(|kept| kept.job_order.job_order_id == id);
        let kept = kept.ok_or("the full order is missing")?;
        if kept.job_order != order {
            self.note("the full order has changed", kept.job_order.to_json());
        }
        self.note("full order", kept.to_json());
        self.note(
            "cancel full order",
            json!(self.control(ControlCommand::Cancel, &id).await?),
        );
        Ok(())
    }

    /// Every method in every state: what it returns and what comes of it.
    async fn state_machine(&mut self) -> Result<(), Error> {
        const STATES: [&str; 7] = [
            "unknown",
            "NotAllowedToStart",
            "AllowedToStart",
            "Running",
            "Interrupted",
            "Ended",
            "Aborted",
        ];
        let orders = OrderCommand::ALL.iter().map(|command| command.name());
        let controls = ControlCommand::ALL.iter().map(|command| command.name());
        let commands: Vec<_> = orders.chain(controls).collect();
        for state in STATES {
            // Orders may only wait while the machine is busy.
            if state == "AllowedToStart" {
                self.submit(OrderCommand::StoreAndStart, "busy", 100_000)
                    .await?;
                self.wait_for("busy", JobState::Running).await?;
            }
            for command in &commands {
                let id = format!("{state}-{command}");
                self.reach(state, &id).await?;
                let order = OrderCommand::ALL
                    .iter()
                    .find(|known| known.name() == *command);
                let control = ControlCommand::ALL
                    .iter()
                    .find(|known| known.name() == *command);
                let status = match (order, control) {
                    (Some(order), _) => self.submit(*order, &id, 100_000).await?,
                    (_, Some(control)) => self.control(*control, &id).await?,
                    _ => unreachable!(),
                };
                // The machine may begin at once. That is a race, not a result.
                let begins =
                    state != "AllowedToStart" && matches!(*command, "Start" | "StoreAndStart");
                if begins && status == 1 {
                    self.wait_for(&id, JobState::Running).await?;
                }
                let after = self.state(&id).await?;
                self.note(
                    format!("{state} + {command}"),
                    json!({"status": status, "after": after.map(|after| after.to_json())}),
                );
                self.remove(&id).await?;
            }
            if state == "AllowedToStart" {
                self.remove("busy").await?;
            }
        }
        Ok(())
    }

    async fn reach(&self, state: &str, id: &str) -> Result<(), Error> {
        match state {
            "unknown" => {}
            "NotAllowedToStart" => _ = self.submit(OrderCommand::Store, id, 100_000).await?,
            "Aborted" => {
                self.submit(OrderCommand::Store, id, 100_000).await?;
                self.control(ControlCommand::Abort, id).await?;
            }
            _ => {
                _ = self
                    .submit(OrderCommand::StoreAndStart, id, 100_000)
                    .await?
            }
        }
        if ["Running", "Interrupted", "Ended"].contains(&state) {
            self.wait_for(id, JobState::Running).await?;
            match state {
                "Interrupted" => _ = self.control(ControlCommand::Pause, id).await?,
                "Ended" => _ = self.control(ControlCommand::Stop, id).await?,
                _ => {}
            }
        }
        let now = self.state(id).await?;
        let now = now.and_then(|now| State::job_state(&now));
        if state != "unknown" && now.map(|now| format!("{now:?}")).as_deref() != Some(state) {
            return Err(format!("{id} is {now:?}, not {state}").into());
        }
        Ok(())
    }

    async fn remove(&self, id: &str) -> Result<(), Error> {
        self.control(ControlCommand::Abort, id).await?;
        self.control(ControlCommand::Clear, id).await?;
        match self.state(id).await? {
            None => Ok(()),
            Some(state) => Err(format!("{id} is still there: {state:?}").into()),
        }
    }

    /// All events of a job until it is over.
    async fn events(&mut self, id: &str, events: &mut EventStream<JobEvent>) -> Result<(), Error> {
        loop {
            let page = events.next().await?;
            if page.lost {
                return Err("events are lost".into());
            }
            for event in page.events.into_iter().map(|record| record.event) {
                if event.job_order.job_order_id != id {
                    continue;
                }
                let state = State::job_state(&event.job_state);
                // How many parts are done by then depends on the network.
                let mut json = event.to_json();
                if matches!(state, Some(JobState::Interrupted | JobState::Running))
                    && let Some(response) = json["JobResponse"].as_object_mut()
                {
                    response.remove("JobResponseData");
                }
                self.note(format!("event of {id}"), json);
                match state {
                    Some(JobState::Running) if self.count("Interrupted") == 0 => {
                        let status = self.control(ControlCommand::Pause, id).await?;
                        self.note("pause", json!(status));
                    }
                    Some(JobState::Interrupted) => {
                        self.note(
                            "busy while paused",
                            json!(format!("{:?}", self.machine.state().await?)),
                        );
                        let status = self.control(ControlCommand::Resume, id).await?;
                        self.note("resume", json!(status));
                    }
                    Some(JobState::Ended | JobState::Aborted) => return Ok(()),
                    _ => {}
                }
            }
        }
    }

    /// The bridge gets measurements some milliseconds later than answers, so
    /// this waits until the value does not change any more.
    async fn settled(&self, measurement: Measurement) -> Result<f64, Error> {
        let mut last = f64::NAN;
        for _ in 0..20 {
            let read = (self.machine).measurement(Resource::Electricity, "Main", measurement);
            let now = read.await?;
            if now == last {
                return Ok(now);
            }
            last = now;
            tokio::time::sleep(Duration::from_millis(300)).await;
        }
        Err("the measurement does not settle".into())
    }

    fn count(&self, text: &str) -> usize {
        let event = |(what, value): &&(String, Value)| {
            what.starts_with("event") && value.to_string().contains(text)
        };
        self.trace.iter().filter(event).count()
    }

    /// A job from the beginning to its result.
    async fn execution(&mut self) -> Result<(), Error> {
        let machine = self.machine.clone();
        let mut events = machine.job_events().await?;
        let mut result_events = machine.result_events().await?;
        let energy = Measurement::AcActiveEnergyTotalImportHp;
        let before = self.settled(energy).await?;
        for id in ["job-1", "job-2"] {
            let status = self.submit(OrderCommand::StoreAndStart, id, 3).await?;
            self.note(format!("submit {id}"), json!(status));
            self.events(id, &mut events).await?;
            let (response, status) = machine.job_response(id).await?;
            check_types(&response.to_json())?;
            self.note(
                format!("response of {id}"),
                json!([response.to_json(), status.0]),
            );
        }
        let after = self.settled(energy).await?;
        self.note("energy", json!(format!("{:.3}", after - before)));
        let (response, status) = machine.job_response("unknown").await?;
        self.note("response of unknown", json!([response.to_json(), status.0]));
        for state in [JobState::Ended, JobState::Aborted] {
            let (responses, status) = machine
                .job_responses_in(&State::entries(state, None))
                .await?;
            let ids: BTreeSet<_> = (responses.into_iter())
                .map(|response| response.job_order_id)
                .filter(|id| id.starts_with("job-"))
                .collect();
            self.note(format!("responses in {state:?}"), json!([ids, status.0]));
        }
        let mut responses = machine.job_responses().await?;
        responses.retain(|response| response.job_order_id.starts_with("job-"));
        self.note("all responses", responses.to_json());

        let mut seen = 0;
        while seen < 2 {
            for record in result_events.next().await?.events {
                self.note("result event", record.event.to_json());
                seen += 1;
            }
        }
        self.results(&machine).await?;
        for id in ["job-1", "job-2"] {
            self.note(
                format!("clear {id}"),
                json!(self.control(ControlCommand::Clear, id).await?),
            );
        }
        self.note("orders at the end", machine.job_orders().await?.to_json());
        let responses = machine.job_responses().await?.into_iter();
        let ids = responses.map(|response| response.job_order_id);
        let ids: Vec<_> = ids.filter(|id| id.starts_with("job-")).collect();
        self.note("responses after clearing", json!(ids));
        Ok(())
    }

    async fn results(&mut self, machine: &MachineClient) -> Result<(), Error> {
        let latest = machine.latest_result(1000).await?;
        self.note(
            "latest result",
            json!([latest.result.to_json(), latest.error, latest.handle != 0]),
        );
        self.note(
            "release",
            outcome(machine.release_result(latest.handle).await, Value::from),
        );
        self.note(
            "release again",
            outcome(machine.release_result(latest.handle).await, Value::from),
        );
        for id in ["job-1-result", "unknown"] {
            let answer = machine.result(id, 1000).await;
            let json = |answer: ResultAnswer| {
                json!([answer.result.to_json(), answer.error, answer.handle != 0])
            };
            self.note(format!("result {id}"), outcome(answer, json));
        }
        let field = |name: &str, operator, value: &str| ContentFilter::field(name, operator, value);
        let filters = [
            ("all", ContentFilter::default()),
            ("equal", field("JobId", FilterOperator::Equals, "job-2")),
            (
                "like",
                field("ResultId", FilterOperator::Like, "job-_-res%"),
            ),
            ("none", field("JobId", FilterOperator::Equals, "job-3")),
            (
                "unknown field",
                field("Colour", FilterOperator::Equals, "red"),
            ),
        ];
        for (name, filter) in filters {
            for maximum in [0, 1] {
                let mut query = ResultQuery::new(filter.clone());
                query.ordered_by = vec![ordered_by("CreationTime")];
                query.max_results = maximum;
                query.timeout = 1000;
                let found = machine.find_results(&query).await;
                let json = |found: ResultIdsAnswer| {
                    json!([found.result_ids, found.error, found.handle != 0])
                };
                let what = format!("find {name}, at most {maximum}");
                self.note(what, outcome(found, json));
            }
        }
        let ids = ["job-1-result", "unknown", "job-2-result"].map(str::to_string);
        for attempt in ["first", "second"] {
            let answer = machine.acknowledge_results(&ids).await;
            let json =
                |answer: AcknowledgeAnswer| json!([answer.error_per_result_id, answer.error]);
            self.note(format!("acknowledge, {attempt}"), outcome(answer, json));
        }
        Ok(())
    }

    async fn all(&mut self) -> Result<(), Error> {
        self.description().await?;
        self.full_order().await?;
        self.state_machine().await?;
        self.execution().await
    }
}

/// Whether the OPC UA server has understood the full order as it was meant.
fn compare_received(lines: &str) -> Result<usize, Error> {
    let sent: Value = serde_json::from_str(FULL_ORDER)?;
    for line in lines.lines() {
        let order = &serde_json::from_str::<Value>(line)?["JobOrder"];
        if order["JobOrderID"] != sent["JobOrderID"] {
            continue;
        }
        let mut found = Vec::new();
        differences("", &sent, order, &mut found);
        for (path, sent, received) in &found {
            println!("RECEIVED DIFFERENTLY: {path}\n  sent: {sent:?}\n  received: {received:?}");
        }
        println!(
            "full order as the OPC UA server has received it: {} differences",
            found.len()
        );
        return Ok(found.len());
    }
    Err("the OPC UA server has not received the full order".into())
}

async fn run(url: String) -> Result<Vec<(String, Value)>, (String, Error)> {
    let work = async {
        let client = WoopsaClient::new(&url)?;
        let machine = MachineClient::new(&client, "Machines/Press");
        let mut run = Run {
            machine,
            trace: Vec::new(),
        };
        let result = run.all().await;
        if let Err(error) = result {
            for (what, value) in run.trace.iter().rev().take(3).rev() {
                eprintln!("{url}: {what}: {value}");
            }
            return Err(error);
        }
        Ok(run.trace)
    };
    let limited = tokio::time::timeout(Duration::from_secs(120), work).await;
    let result = limited.unwrap_or_else(|_| Err("this takes too long".into()));
    result.map_err(|error| (url, error))
}

#[tokio::main]
async fn main() -> Result<(), Error> {
    let mut urls: Vec<String> = std::env::args().skip(1).collect();
    let received = (urls.len() == 3).then(|| urls.remove(2));
    let [first, second] =
        <[String; 2]>::try_from(urls).map_err(|_| "usage: compare <url> <url>")?;
    let (first, second) = tokio::join!(run(first), run(second));
    let describe = |(url, error)| Error::from(format!("{url}: {error}"));
    let (first, second) = (first.map_err(describe)?, second.map_err(describe)?);

    let steps = |trace: &[(String, Value)]| -> Vec<String> {
        trace.iter().map(|(what, _)| what.clone()).collect()
    };
    if steps(&first) != steps(&second) {
        println!("1: {:?}\n2: {:?}", steps(&first), steps(&second));
        return Err("the machines do not take the same steps".into());
    }
    let mut unexpected = 0;
    if let Some(received) = received {
        unexpected += compare_received(&std::fs::read_to_string(received)?)?;
    }
    let mut known = vec![0; KNOWN.len()];
    for ((what, one), (_, two)) in first.iter().zip(&second) {
        let mut found = Vec::new();
        differences("", one, two, &mut found);
        for (path, one, two) in found {
            let reason = KNOWN.iter().position(|known| {
                what.starts_with(known.step)
                    && path.ends_with(known.field)
                    && (known.values)(one, two)
            });
            match reason {
                Some(index) => known[index] += 1,
                None => {
                    unexpected += 1;
                    let text = |value: Option<&Value>| value.map_or("-".into(), Value::to_string);
                    println!(
                        "DIFFERENT: {what}, {path}\n  1: {}\n  2: {}",
                        text(one),
                        text(two)
                    );
                }
            }
        }
    }
    println!("{} steps compared; known differences:", first.len());
    for (known, count) in KNOWN.iter().zip(known) {
        // One that is gone would hide the next change.
        if count == 0 {
            unexpected += 1;
            println!("GONE: {} {}", known.step, known.field);
        }
        println!("  {count}x {}{}: {}", known.step, known.field, known.reason);
    }
    if unexpected > 0 {
        return Err(format!("{unexpected} unexpected differences").into());
    }
    println!("ALL OK");
    Ok(())
}
