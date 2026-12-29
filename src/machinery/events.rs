//! Events of OPC UA as a numbered list.
//!
//! WOOPSA has no events, and a subscription to a property only samples it. So
//! that nothing between two samples goes unnoticed, every event gets a number:
//! clients subscribe to the property `LastEventNumber` and fetch what they have
//! not seen yet with the method `GetEvents`.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use jiff::Timestamp;
use serde_json::{Value, json};

use super::encoding::{DecodeError, Encoding, decode, no_more_fields, object};
use crate::object::WoopsaObject;
use crate::value::WoopsaValueType;

const MAX_EVENTS: usize = 1000;
const MAX_BYTES: usize = 16 << 20;
const MAX_PAGE_EVENTS: usize = 100;
const MAX_PAGE_BYTES: usize = 1 << 20;

/// The latest events: at most 1000, or 16 MiB.
///
/// Numbers increase by one. They start from the current time, so they also
/// increase when a server restarts.
#[derive(Debug)]
pub struct EventLog {
    inner: Mutex<Inner>,
}

#[derive(Debug)]
struct Inner {
    /// Events in JSON, the latest with the number `last`.
    events: VecDeque<Arc<str>>,
    bytes: usize,
    last: i64,
}

impl Default for EventLog {
    fn default() -> Self {
        EventLog::starting_after(Timestamp::now().as_microsecond())
    }
}

impl EventLog {
    fn starting_after(last: i64) -> Self {
        EventLog {
            inner: Mutex::new(Inner {
                events: VecDeque::new(),
                bytes: 0,
                last,
            }),
        }
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Adds an event and returns its number.
    pub fn push(&self, event: &impl Encoding) -> i64 {
        let event = event.to_json();
        let time = Timestamp::now().to_json();
        let mut inner = self.lock();
        inner.last += 1;
        let json = json!({"EventNumber": inner.last, "Time": time, "Event": event}).to_string();
        inner.bytes += json.len();
        inner.events.push_back(json.into());
        while inner.events.len() > MAX_EVENTS || (inner.bytes > MAX_BYTES && inner.events.len() > 1)
        {
            let removed = inner.events.pop_front().map_or(0, |event| event.len());
            inner.bytes -= removed;
        }
        inner.last
    }

    /// Tells clients that events may be missing here, for example because the
    /// connection to the machine was interrupted. Older events are removed.
    pub fn mark_lost(&self) {
        let mut inner = self.lock();
        inner.events.clear();
        inner.bytes = 0;
        inner.last += 1;
    }

    /// Number of the latest event, or the number before the first one.
    #[must_use]
    pub fn last_number(&self) -> i64 {
        self.lock().last
    }

    /// The oldest events after the number `after`; 0 means from the beginning.
    fn page(&self, after: i64) -> String {
        let inner = self.lock();
        let before_first = inner.last - inner.events.len() as i64;
        // Numbers above the latest one come from a server whose clock was ahead.
        let known = (before_first..=inner.last).contains(&after);
        let skip = if known {
            (after - before_first) as usize
        } else {
            0
        };
        let mut bytes = 0;
        let mut events = Vec::new();
        for event in inner.events.iter().skip(skip).take(MAX_PAGE_EVENTS) {
            bytes += event.len();
            if bytes > MAX_PAGE_BYTES && !events.is_empty() {
                break;
            }
            events.push(Arc::clone(event));
        }
        let last = inner.last;
        drop(inner);
        format!(
            r#"{{"Events":[{}],"EventsLost":{},"LastEventNumber":{last}}}"#,
            events.join(","),
            !known && after != 0,
        )
    }

    /// The object `name` with `LastEventNumber` and `GetEvents`.
    pub(crate) fn node(
        name: &str,
        log: impl Fn() -> Arc<EventLog> + Clone + Send + Sync + 'static,
    ) -> WoopsaObject {
        let mut node = WoopsaObject::new(name);
        let source = log.clone();
        node.getter("LastEventNumber", WoopsaValueType::Integer, move || {
            Ok(source().last_number().into())
        });
        node.method(
            "GetEvents",
            WoopsaValueType::JsonData,
            &[("After", WoopsaValueType::Integer)],
            move |arguments| {
                let after = arguments.integer("After")?;
                Ok(crate::WoopsaValue::new_unchecked(
                    log().page(after),
                    WoopsaValueType::JsonData,
                ))
            },
        );
        node
    }
}

/// An event with its number.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct EventRecord<T> {
    /// Number of the event.
    pub number: i64,
    /// When it happened.
    pub time: Timestamp,
    /// What happened.
    pub event: T,
}

/// Some events in the order they happened.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct EventPage<T> {
    /// The events; none if there is nothing new.
    pub events: Vec<EventRecord<T>>,
    /// Whether events before these are no longer available: too many have
    /// happened since, or the server was restarted.
    pub lost: bool,
    /// Number of the latest event, which may belong to a later page.
    pub last_number: i64,
}

fn field<T: Encoding>(
    map: &mut serde_json::Map<String, Value>,
    name: &str,
) -> Result<T, DecodeError> {
    decode(map.remove(name).unwrap_or_default()).map_err(|e: DecodeError| e.within(name))
}

impl<T: Encoding> Encoding for EventRecord<T> {
    fn data_type() -> String {
        T::data_type()
    }
    fn null() -> Self {
        EventRecord {
            number: 0,
            time: Encoding::null(),
            event: T::null(),
        }
    }
    fn to_json(&self) -> Value {
        json!({
            "EventNumber": self.number,
            "Time": self.time.to_json(),
            "Event": self.event.to_json(),
        })
    }
    fn from_json(json: Value) -> Result<Self, DecodeError> {
        let mut map = object(json)?;
        let record = EventRecord {
            number: field(&mut map, "EventNumber")?,
            time: field(&mut map, "Time")?,
            event: field(&mut map, "Event")?,
        };
        no_more_fields(&map)?;
        Ok(record)
    }
}

impl<T: Encoding> EventPage<T> {
    /// Reads what `GetEvents` returned.
    pub fn from_json(json: Value) -> Result<Self, DecodeError> {
        let mut map = object(json)?;
        let page = EventPage {
            events: field(&mut map, "Events")?,
            lost: field(&mut map, "EventsLost")?,
            last_number: field(&mut map, "LastEventNumber")?,
        };
        no_more_fields(&map)?;
        Ok(page)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(log: &EventLog, after: i64) -> EventPage<String> {
        EventPage::from_json(serde_json::from_str(&log.page(after)).unwrap()).unwrap()
    }

    fn numbers(page: &EventPage<String>) -> Vec<i64> {
        page.events.iter().map(|event| event.number).collect()
    }

    #[test]
    fn events_are_read_in_pages() {
        let log = EventLog::starting_after(1000);
        assert_eq!(read(&log, 0).events, []);
        for text in 0..250 {
            log.push(&text.to_string());
        }
        let mut after = 1000;
        let mut all = Vec::new();
        loop {
            let page = read(&log, after);
            assert!(!page.lost);
            assert_eq!(page.last_number, 1250);
            let Some(last) = page.events.last() else {
                break;
            };
            after = last.number;
            all.extend(page.events.into_iter().map(|event| event.event));
        }
        assert_eq!(all, (0..250).map(|n| n.to_string()).collect::<Vec<_>>());
    }

    #[test]
    fn lost_events_are_reported() {
        let log = EventLog::starting_after(0);
        for _ in 0..MAX_EVENTS + 5 {
            log.push(&String::new());
        }
        // 5 is the last one that has been dropped
        assert!(!read(&log, 5).lost);
        assert!(read(&log, 4).lost);
        assert_eq!(numbers(&read(&log, 4))[0], 6);
        // Who asks for everything there is does not miss anything.
        assert!(!read(&log, 0).lost);
    }

    #[test]
    fn a_restart_is_noticed() {
        let restarted = EventLog::starting_after(5000);
        assert!(!read(&restarted, 5000).lost);
        assert!(read(&restarted, 4000).lost);
        // also when the clock was set back
        restarted.push(&"new".to_string());
        let page = read(&restarted, 9000);
        assert!(page.lost);
        assert_eq!(numbers(&page), [5001]);
    }

    #[test]
    fn a_gap_is_noticed_once() {
        let log = EventLog::starting_after(10);
        let first = log.push(&"a".to_string());
        log.mark_lost();
        let page = read(&log, first);
        assert!(page.lost && page.events.is_empty());
        log.push(&"b".to_string());
        let page = read(&log, page.last_number);
        assert!(!page.lost);
        assert_eq!(page.events[0].event, "b");
        assert!(read(&log, first).lost);
    }

    #[test]
    fn memory_is_limited() {
        let log = EventLog::starting_after(0);
        let large = "x".repeat(MAX_BYTES / 4);
        for _ in 0..20 {
            log.push(&large);
        }
        assert!(log.lock().bytes <= MAX_BYTES);
        assert_eq!(log.lock().events.len(), 3);
        // A page has at least one event, however large.
        assert_eq!(read(&log, 0).events.len(), 1);
        log.push(&"x".repeat(MAX_BYTES + 1));
        assert_eq!(read(&log, 20).events.len(), 1);
    }
}
