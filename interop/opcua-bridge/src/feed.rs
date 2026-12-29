//! Keeps the values and events of the bridged machines up to date.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use opcua::client::SubscriptionCallbacks;
use opcua::types::{
    AttributeId, EventFilter, ExtensionObject, MonitoredItemCreateRequest, MonitoringMode,
    MonitoringParameters, NodeId, NumericRange, ObjectTypeId, QualifiedName, ReadValueId,
    SimpleAttributeOperand, TimestampsToReturn, Variant,
};
use serde_json::json;
use tokio::sync::Notify;
use woopsa::machinery::{Encoding, EventLog, JobEvent, ResultEvent};

use crate::bridge::{Bridged, notifier};
use crate::link::{Error, Link};

const JOBS: &str = "http://opcfoundation.org/UA/ISA95-JOBCONTROL_V2/";
const RESULT: &str = "http://opcfoundation.org/UA/Machinery/Result/";

#[derive(Clone, Copy)]
enum Kind {
    Job,
    Result,
}

/// Fields of an event with the numbers of their data types.
const JOB_FIELDS: &[(&str, u32)] = &[
    ("JobOrder", 3008),
    ("JobState", 3006),
    ("JobResponse", 3013),
];
const RESULT_FIELDS: &[(&str, u32)] = &[("Result", 3008)];

impl Kind {
    fn definition(self) -> (&'static str, u32, &'static [(&'static str, u32)]) {
        match self {
            Kind::Job => (JOBS, 1006, JOB_FIELDS),
            Kind::Result => (RESULT, 1002, RESULT_FIELDS),
        }
    }

    fn log(self, machine: &Bridged) -> Option<&Arc<EventLog>> {
        match self {
            Kind::Job => machine.jobs.as_ref().map(|jobs| &jobs.events),
            Kind::Result => machine.results.as_ref().map(|results| &results.events),
        }
    }

    fn filter(self, link: &Link) -> Result<EventFilter, Error> {
        let (namespace, number, fields) = self.definition();
        let index = link.namespace(namespace).ok_or("the events are unknown")?;
        let select = |event_type: NodeId, name: QualifiedName| SimpleAttributeOperand {
            type_definition_id: event_type,
            browse_path: Some(vec![name]),
            attribute_id: AttributeId::Value as u32,
            index_range: NumericRange::None,
        };
        let mut clauses = vec![select(
            ObjectTypeId::BaseEventType.into(),
            QualifiedName::new(0, "EventType"),
        )];
        clauses.extend(
            fields.iter().map(|(name, _)| {
                select(NodeId::new(index, number), QualifiedName::new(index, *name))
            }),
        );
        Ok(EventFilter {
            select_clauses: Some(clauses),
            where_clause: Default::default(),
        })
    }

    fn receive(self, link: &Link, log: &EventLog, values: &[Variant]) -> Result<(), Error> {
        const OVERFLOW: ObjectTypeId = ObjectTypeId::EventQueueOverflowEventType;
        if let Some(Variant::NodeId(event_type)) = values.first()
            && **event_type == OVERFLOW
        {
            return Err("the server had to drop events".into());
        }
        let (namespace, _, fields) = self.definition();
        let index = link.namespace(namespace).ok_or("the events are unknown")?;
        let mut event = json!({});
        for ((name, number), value) in fields.iter().zip(values.iter().skip(1)) {
            let data_type = NodeId::new(index, *number);
            event[*name] = link.convert(|converter| converter.output(&data_type, value))?;
        }
        // The same objects may also report other events.
        if event[fields[0].0].is_null() {
            return Ok(());
        }
        match self {
            Kind::Job => log.push(&JobEvent::from_json(event)?),
            Kind::Result => log.push(&ResultEvent::from_json(event)?),
        };
        Ok(())
    }
}

/// Reads all values once and subscribes to their changes and to the events.
/// `lost` is notified when the server ends the subscription.
pub async fn start(
    link: &Arc<Link>,
    machines: &Arc<Vec<Bridged>>,
    lost: &Arc<Notify>,
) -> Result<(), Error> {
    let mut items = Vec::new();
    let mut variables = HashMap::<NodeId, Vec<(usize, usize)>>::new();
    let mut notifiers = HashMap::<NodeId, (usize, Kind)>::new();
    let item = |node: &NodeId, attribute, queue_size, filter| MonitoredItemCreateRequest {
        item_to_monitor: ReadValueId::new(node.clone(), attribute),
        monitoring_mode: MonitoringMode::Reporting,
        requested_parameters: MonitoringParameters {
            client_handle: 0,
            sampling_interval: 0.0,
            queue_size,
            discard_oldest: true,
            filter,
        },
    };
    for (index, machine) in machines.iter().enumerate() {
        for (position, feed) in machine.feeds.iter().enumerate() {
            let value = link.read_json(&machine.name, &feed.end).await;
            (feed.update)(value.as_ref().ok());
            if let Some((_, node)) = link.find(&machine.name, &feed.end) {
                let known = variables.entry(node.id.clone()).or_default();
                if known.is_empty() {
                    items.push(item(
                        &node.id,
                        AttributeId::Value,
                        1,
                        ExtensionObject::null(),
                    ));
                }
                known.push((index, position));
            }
        }
        let sources = [
            (
                Kind::Job,
                ["JobOrderResults", "JobOrderControl", "JobManagement"],
            ),
            (Kind::Result, ["ResultManagement"; 3]),
        ];
        for (kind, candidates) in sources {
            if kind.log(machine).is_none() {
                continue;
            }
            let Some(node) = notifier(link, &machine.name, &candidates).await else {
                eprintln!("{}: {} has no events", machine.name, candidates[0]);
                continue;
            };
            let filter = ExtensionObject::new(kind.filter(link)?);
            items.push(item(&node, AttributeId::EventNotifier, 10_000, filter));
            notifiers.insert(node, (index, kind));
        }
    }

    let (data_link, event_link) = (Arc::downgrade(link), Arc::downgrade(link));
    let (data_machines, event_machines) = (Arc::clone(machines), Arc::clone(machines));
    let ended = Arc::clone(lost);
    let callbacks = SubscriptionCallbacks::new(
        move |change| {
            eprintln!("The subscription has ended: {}", change.status);
            ended.notify_one();
        },
        move |data, item| {
            let Some(link) = data_link.upgrade() else {
                return;
            };
            let value = match (data.value, data.status) {
                (_, Some(status)) if status.is_bad() => None,
                (Some(value), _) => link.convert(|converter| converter.json(&value)).ok(),
                (None, _) => None,
            };
            let feeds = variables.get(&item.item_to_monitor().node_id);
            for (machine, feed) in feeds.into_iter().flatten() {
                (data_machines[*machine].feeds[*feed].update)(value.as_ref());
            }
        },
        move |values, item| {
            let Some(link) = event_link.upgrade() else {
                return;
            };
            let source = notifiers.get(&item.item_to_monitor().node_id);
            let Some((machine, kind)) = source else {
                return;
            };
            let machine = &event_machines[*machine];
            let Some(log) = kind.log(machine) else { return };
            if let Err(error) = kind.receive(&link, log, &values.unwrap_or_default()) {
                eprintln!("{}: an event is lost: {error}", machine.name);
                log.mark_lost();
            }
        },
    );
    let publishing_interval = Duration::from_millis(50);
    let session = &link.session;
    let subscription = session
        .create_subscription(publishing_interval, 1200, 100, 0, 0, true, callbacks)
        .await?;
    let created = session
        .create_monitored_items(subscription, TimestampsToReturn::Neither, items)
        .await?;
    for item in created {
        if item.result.status_code.is_bad() {
            return Err(format!("no subscription: {}", item.result.status_code).into());
        }
    }
    Ok(())
}
