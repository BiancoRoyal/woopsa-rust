//! Publish/Subscribe: the `SubscriptionService` WOOPSA object (native extension).
//!
//! Semantics mirror the C# `WoopsaSubscriptionService`:
//! - `CreateSubscriptionChannel(NotificationQueueSize)` → channel id
//! - `RegisterSubscription(SubscriptionChannel, PropertyLink, MonitorInterval, PublishInterval)` → subscription id
//! - `UnregisterSubscription(SubscriptionChannel, SubscriptionId)` → Logical
//! - `WaitNotification(SubscriptionChannel, LastNotificationId)` → JsonData (blocking ≤ 5 s)
//!
//! Registration immediately publishes the current value (C# `DoMonitor(); DoPublish();`).
//! `MonitorInterval == 0` means *last-published-value-only* (a new value replaces
//! pending ones; sampling then happens at `PublishInterval`).
//! `PublishInterval == 0` with non-zero `MonitorInterval` is rejected.
//! Queue overflow drops the oldest notification and surfaces
//! `WoopsaNotificationsLostException` on the next `WaitNotification`; the client
//! recovers by acknowledging with `LastNotificationId = 0`.

use std::collections::HashMap;
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use chrono::Utc;
use serde_json::{Value, json};

use crate::error::WoopsaError;
use crate::link::WoopsaLink;
use crate::meta::value_result;
use crate::node::{ArgumentInfo, WoopsaNode};
use crate::object::WoopsaObject;
use crate::value::{WoopsaValue, WoopsaValueType};

/// Tunables for the subscription service; defaults follow the C# reference.
#[derive(Debug, Clone)]
pub struct SubscriptionConfig {
    /// How long `WaitNotification` blocks at most. C# default: 5 s.
    pub wait_notification_timeout: Duration,
    /// Channels unused for this long are dropped. C# default: 20 min.
    pub channel_lifetime: Duration,
    /// How often channel timeouts are checked. C# default: 60 s.
    pub channel_lifetime_check_interval: Duration,
}

impl Default for SubscriptionConfig {
    fn default() -> Self {
        SubscriptionConfig {
            wait_notification_timeout: Duration::from_secs(5),
            channel_lifetime: Duration::from_secs(20 * 60),
            channel_lifetime_check_interval: Duration::from_secs(60),
        }
    }
}

/// Notification id range per the C# reference.
pub const MIN_NOTIFICATION_ID: i64 = 1;
pub const MAX_NOTIFICATION_ID: i64 = 1_000_000_000;

/// Wire names (C# `WoopsaSubscriptionServiceConst`).
pub const SERVICE_NAME: &str = "SubscriptionService";
pub const METHOD_CREATE_CHANNEL: &str = "CreateSubscriptionChannel";
pub const METHOD_REGISTER: &str = "RegisterSubscription";
pub const METHOD_UNREGISTER: &str = "UnregisterSubscription";
pub const METHOD_WAIT_NOTIFICATION: &str = "WaitNotification";

/// `MonitorInterval` value meaning "only publish the last value".
pub const MONITOR_INTERVAL_LAST_PUBLISHED_VALUE_ONLY: Duration = Duration::ZERO;
/// `PublishInterval` value meaning "publish immediately".
pub const PUBLISH_INTERVAL_ONCE: Duration = Duration::ZERO;

/// Resolves a property path to (owner node, property name).
pub type PropertyResolver =
    Arc<dyn Fn(&str) -> Option<(Arc<dyn WoopsaNode>, String)> + Send + Sync>;

struct Subscription {
    node: Arc<dyn WoopsaNode>,
    property: String,
    /// Last enqueued value — only changed values are notified (C# `IsSameValue`).
    last_value: Option<WoopsaValue>,
    /// Pending notifications not yet moved into the channel queue.
    pending: Vec<WoopsaValue>,
    /// Whether this subscription runs in last-published-value-only mode.
    last_published_only: bool,
}

struct Channel {
    subscriptions: HashMap<i64, Subscription>,
    queue: Vec<QueuedNotification>,
    capacity: usize,
    overflowed: bool,
    last_used: std::time::Instant,
}

struct QueuedNotification {
    subscription_id: i64,
    value: WoopsaValue,
    id: i64,
}

struct Inner {
    channels: HashMap<i64, Channel>,
    next_channel_id: i64,
    next_subscription_id: i64,
    next_notification_id: i64,
}

struct Shared {
    inner: Mutex<Inner>,
    cond: Condvar,
}

/// The subscription engine. Shared via `Arc<SubscriptionService>`.
pub struct SubscriptionService {
    shared: Arc<Shared>,
    config: SubscriptionConfig,
    resolver: PropertyResolver,
}

/// Build the service and its WOOPSA object with all four methods wired.
#[must_use]
pub fn build(
    resolver: PropertyResolver,
    config: SubscriptionConfig,
) -> (Arc<SubscriptionService>, WoopsaObject) {
    let service = Arc::new(SubscriptionService {
        shared: Arc::new(Shared {
            inner: Mutex::new(Inner {
                channels: HashMap::new(),
                next_channel_id: 1,
                next_subscription_id: 1,
                next_notification_id: MIN_NOTIFICATION_ID,
            }),
            cond: Condvar::new(),
        }),
        config,
        resolver,
    });

    let mut object = WoopsaObject::new(SERVICE_NAME);

    {
        let svc = Arc::clone(&service);
        object.add_method(
            METHOD_CREATE_CHANNEL,
            WoopsaValueType::Integer,
            vec![ArgumentInfo {
                name: "NotificationQueueSize".into(),
                value_type: WoopsaValueType::Integer,
            }],
            Arc::new(move |args| {
                let size = arg_i64(args, "NotificationQueueSize")?;
                Ok(svc.create_channel(size).into())
            }),
        );
    }

    {
        let svc = Arc::clone(&service);
        object.add_method(
            METHOD_REGISTER,
            WoopsaValueType::Integer,
            vec![
                ArgumentInfo {
                    name: "SubscriptionChannel".into(),
                    value_type: WoopsaValueType::Integer,
                },
                ArgumentInfo {
                    name: "PropertyLink".into(),
                    value_type: WoopsaValueType::WoopsaLink,
                },
                ArgumentInfo {
                    name: "MonitorInterval".into(),
                    value_type: WoopsaValueType::TimeSpan,
                },
                ArgumentInfo {
                    name: "PublishInterval".into(),
                    value_type: WoopsaValueType::TimeSpan,
                },
            ],
            Arc::new(move |args| {
                let channel = arg_i64(args, "SubscriptionChannel")?;
                let link = arg_text(args, "PropertyLink")?;
                let monitor = arg_duration(args, "MonitorInterval")?;
                let publish = arg_duration(args, "PublishInterval")?;
                Ok(svc.register(channel, &link, monitor, publish)?.into())
            }),
        );
    }

    {
        let svc = Arc::clone(&service);
        object.add_method(
            METHOD_UNREGISTER,
            WoopsaValueType::Logical,
            vec![
                ArgumentInfo {
                    name: "SubscriptionChannel".into(),
                    value_type: WoopsaValueType::Integer,
                },
                ArgumentInfo {
                    name: "SubscriptionId".into(),
                    value_type: WoopsaValueType::Integer,
                },
            ],
            Arc::new(move |args| {
                let channel = arg_i64(args, "SubscriptionChannel")?;
                let subscription = arg_i64(args, "SubscriptionId")?;
                Ok(svc.unregister(channel, subscription)?.into())
            }),
        );
    }

    {
        let svc = Arc::clone(&service);
        object.add_method(
            METHOD_WAIT_NOTIFICATION,
            WoopsaValueType::JsonData,
            vec![
                ArgumentInfo {
                    name: "SubscriptionChannel".into(),
                    value_type: WoopsaValueType::Integer,
                },
                ArgumentInfo {
                    name: "LastNotificationId".into(),
                    value_type: WoopsaValueType::Integer,
                },
            ],
            Arc::new(move |args| {
                let channel = arg_i64(args, "SubscriptionChannel")?;
                let last = arg_i64(args, "LastNotificationId")?;
                let json = svc.wait_notification_blocking(channel, last)?;
                WoopsaValue::from_json_value(json)
            }),
        );
    }

    (service, object)
}

fn arg_i64(args: &HashMap<String, WoopsaValue>, name: &str) -> Result<i64, WoopsaError> {
    args.get(name)
        .ok_or_else(|| WoopsaError::invalid_operation(format!("Missing argument {name}")))?
        .as_i64()
}

fn arg_text(args: &HashMap<String, WoopsaValue>, name: &str) -> Result<String, WoopsaError> {
    Ok(args
        .get(name)
        .ok_or_else(|| WoopsaError::invalid_operation(format!("Missing argument {name}")))?
        .as_text()
        .to_string())
}

fn arg_duration(args: &HashMap<String, WoopsaValue>, name: &str) -> Result<Duration, WoopsaError> {
    let seconds = args
        .get(name)
        .ok_or_else(|| WoopsaError::invalid_operation(format!("Missing argument {name}")))?
        .as_time_span_seconds()?;
    if seconds < 0.0 {
        return Err(WoopsaError::invalid_operation(format!(
            "Negative interval {name}: {seconds}s"
        )));
    }
    Ok(Duration::from_secs_f64(seconds))
}

impl SubscriptionService {
    /// CreateSubscriptionChannel(NotificationQueueSize) → Integer.
    pub fn create_channel(&self, notification_queue_size: i64) -> i64 {
        let mut inner = self.shared.inner.lock().unwrap();
        let id = inner.next_channel_id;
        inner.next_channel_id += 1;
        inner.channels.insert(
            id,
            Channel {
                subscriptions: HashMap::new(),
                queue: Vec::new(),
                capacity: notification_queue_size.max(1) as usize,
                overflowed: false,
                last_used: std::time::Instant::now(),
            },
        );
        id
    }

    /// RegisterSubscription(...) → Integer subscription id.
    pub fn register(
        &self,
        channel_id: i64,
        property_link: &str,
        monitor_interval: Duration,
        publish_interval: Duration,
    ) -> Result<i64, WoopsaError> {
        // C# rule: publish interval 0 with a non-zero monitor interval is not allowed.
        if publish_interval == PUBLISH_INTERVAL_ONCE
            && monitor_interval != MONITOR_INTERVAL_LAST_PUBLISHED_VALUE_ONLY
        {
            return Err(WoopsaError::invalid_operation(
                "A publish interval of 0 with a non-zero monitor interval is not allowed",
            ));
        }

        let link = WoopsaLink::parse(property_link)?;
        let (node, property) = (self.resolver)(&link.path).ok_or_else(|| {
            WoopsaError::not_found(format!("Woopsa element not found : {property_link}"))
        })?;

        let last_published_only = monitor_interval == MONITOR_INTERVAL_LAST_PUBLISHED_VALUE_ONLY;

        let subscription_id = {
            let mut inner = self.shared.inner.lock().unwrap();
            let id = inner.next_subscription_id;
            inner.next_subscription_id += 1;
            let channel = inner
                .channels
                .get_mut(&channel_id)
                .ok_or_else(|| invalid_channel(channel_id))?;
            channel.last_used = std::time::Instant::now();
            channel.subscriptions.insert(
                id,
                Subscription {
                    node: Arc::clone(&node),
                    property: property.clone(),
                    last_value: None,
                    pending: Vec::new(),
                    last_published_only,
                },
            );
            id
        };

        // C# monitor ctor: force immediate publishing of the current value.
        sample_and_enqueue(&self.shared, channel_id, subscription_id, true);

        if !last_published_only || publish_interval > PUBLISH_INTERVAL_ONCE {
            self.spawn_sampler(
                channel_id,
                subscription_id,
                node,
                property,
                monitor_interval,
                publish_interval,
            );
        }
        Ok(subscription_id)
    }

    /// UnregisterSubscription(SubscriptionChannel, SubscriptionId) → Logical.
    pub fn unregister(&self, channel_id: i64, subscription_id: i64) -> Result<bool, WoopsaError> {
        let mut inner = self.shared.inner.lock().unwrap();
        let channel = inner
            .channels
            .get_mut(&channel_id)
            .ok_or_else(|| invalid_channel(channel_id))?;
        channel.last_used = std::time::Instant::now();
        Ok(channel.subscriptions.remove(&subscription_id).is_some())
    }

    /// WaitNotification(SubscriptionChannel, LastNotificationId) → JsonData.
    ///
    /// Blocking with timeout (Condvar) — wrap in `spawn_blocking` from async.
    /// An overdue overflow surfaces as `WoopsaNotificationsLostException`
    /// before any notifications are delivered; the client then calls with
    /// `LastNotificationId = 0` to acknowledge and re-sync.
    pub fn wait_notification_blocking(
        &self,
        channel_id: i64,
        last_notification_id: i64,
    ) -> Result<Value, WoopsaError> {
        let deadline = std::time::Instant::now() + self.config.wait_notification_timeout;
        let mut guard = self.shared.inner.lock().unwrap();

        loop {
            let channel = guard
                .channels
                .get_mut(&channel_id)
                .ok_or_else(|| invalid_channel(channel_id))?;
            channel.last_used = std::time::Instant::now();

            // Overflow is reported before delivering anything.
            if channel.overflowed {
                channel.overflowed = false;
                return Err(WoopsaError::notifications_lost(
                    "Notification queue overflow: some notifications were lost",
                ));
            }

            let batch: Vec<Value> = channel
                .queue
                .iter()
                .filter(|n| n.id > last_notification_id)
                .map(|n| {
                    json!({
                        "Value": value_result(&n.value),
                        "SubscriptionId": n.subscription_id,
                        "Id": n.id,
                    })
                })
                .collect();
            if !batch.is_empty() {
                channel.queue.retain(|n| n.id <= last_notification_id);
                return Ok(Value::Array(batch));
            }

            let now = std::time::Instant::now();
            if now >= deadline {
                return Ok(Value::Array(Vec::new()));
            }
            let (new_guard, _) = self
                .shared
                .cond
                .wait_timeout(guard, deadline - now)
                .unwrap();
            guard = new_guard;
        }
    }

    /// Drop channels unused beyond their lifetime (call periodically).
    pub fn sweep_expired_channels(&self) {
        let mut inner = self.shared.inner.lock().unwrap();
        let lifetime = self.config.channel_lifetime;
        inner
            .channels
            .retain(|_, ch| ch.last_used.elapsed() < lifetime);
    }

    /// Spawn the sampling/publishing loop for one subscription.
    fn spawn_sampler(
        &self,
        channel_id: i64,
        subscription_id: i64,
        node: Arc<dyn WoopsaNode>,
        property: String,
        monitor_interval: Duration,
        publish_interval: Duration,
    ) {
        let shared = Arc::clone(&self.shared);
        let last_published_only = monitor_interval == MONITOR_INTERVAL_LAST_PUBLISHED_VALUE_ONLY;

        // Sampling cadence: monitor interval, or the publish interval in
        // last-published-value-only mode (C# DoPublish → DoMonitor).
        let sample_interval = if last_published_only {
            publish_interval
        } else {
            monitor_interval
        };
        let publish_spacing = if last_published_only {
            Duration::ZERO
        } else {
            publish_interval
        };

        tokio::spawn(async move {
            let mut last_publish =
                tokio::time::Instant::now() - (publish_spacing + Duration::from_millis(1));
            let mut interval = tokio::time::interval(sample_interval.max(Duration::from_millis(5)));
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                interval.tick().await;
                keep_watching(&node, &property);
                sample_and_enqueue(&shared, channel_id, subscription_id, false);
                if publish_spacing.is_zero() || last_publish.elapsed() >= publish_spacing {
                    publish_pending(&shared, channel_id);
                    last_publish = tokio::time::Instant::now();
                }
            }
        });
    }
}

fn keep_watching(_node: &Arc<dyn WoopsaNode>, _property: &str) {
    // Hook reserved for future re-resolution of moved properties;
    // reading happens under the shared lock in sample_and_enqueue.
}

/// Sample one subscription; enqueue when the value changed.
/// `is_initial` enqueues unconditionally (registration-time force publish).
fn sample_and_enqueue(shared: &Shared, channel_id: i64, subscription_id: i64, is_initial: bool) {
    let mut inner = shared.inner.lock().unwrap();
    let (value, last_published_only) = {
        let Some(channel) = inner.channels.get_mut(&channel_id) else {
            return;
        };
        let Some(subscription) = channel.subscriptions.get_mut(&subscription_id) else {
            return;
        };
        let Ok(value) = subscription.node.read_property(&subscription.property) else {
            return;
        };
        let changed = is_initial
            || match &subscription.last_value {
                None => true,
                Some(prev) => {
                    prev.as_text() != value.as_text() || prev.value_type() != value.value_type()
                }
            };
        if !changed {
            return;
        }
        (value, subscription.last_published_only)
    };

    // C# stamps the value at enqueue time when it carries no time stamp.
    let value = if value.timestamp().is_none() {
        value.with_timestamp(Utc::now())
    } else {
        value
    };

    if let Some(channel) = inner.channels.get_mut(&channel_id) {
        if let Some(subscription) = channel.subscriptions.get_mut(&subscription_id) {
            subscription.last_value = Some(value.clone());
            if last_published_only {
                subscription.pending.clear();
            }
            subscription.pending.push(value);
        }
    }
    drop(inner);
    publish_pending(shared, channel_id);
}

/// Move all pending notifications into the channel queue, respecting capacity.
fn publish_pending(shared: &Shared, channel_id: i64) {
    let mut inner = shared.inner.lock().unwrap();

    let drained: Vec<(i64, WoopsaValue)> = {
        let Some(channel) = inner.channels.get_mut(&channel_id) else {
            return;
        };
        let mut drained = Vec::new();
        for (sub_id, subscription) in &mut channel.subscriptions {
            for value in std::mem::take(&mut subscription.pending) {
                drained.push((*sub_id, value));
            }
        }
        drained
    };
    if drained.is_empty() {
        return;
    }

    let ids: Vec<i64> = drained
        .iter()
        .map(|_| alloc_notification_id(&mut inner.next_notification_id))
        .collect();

    let mut moved = false;
    if let Some(channel) = inner.channels.get_mut(&channel_id) {
        channel.last_used = std::time::Instant::now();
        for ((sub_id, value), id) in drained.into_iter().zip(ids) {
            if channel.queue.len() >= channel.capacity {
                channel.queue.remove(0);
                channel.overflowed = true;
            }
            channel.queue.push(QueuedNotification {
                subscription_id: sub_id,
                value,
                id,
            });
            moved = true;
        }
    }
    if moved {
        drop(inner);
        shared.cond.notify_all();
    }
}

fn alloc_notification_id(next: &mut i64) -> i64 {
    let id = *next;
    *next = if id >= MAX_NOTIFICATION_ID {
        MIN_NOTIFICATION_ID
    } else {
        id + 1
    };
    id
}

fn invalid_channel(channel_id: i64) -> WoopsaError {
    WoopsaError::invalid_subscription_channel(format!(
        "Tried to call WaitNotification on channel with id={channel_id} that does not exist"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::object::WoopsaObject;
    use crate::server::{Resolved, resolve};

    fn counter_tree() -> (Arc<Mutex<i64>>, Arc<dyn WoopsaNode>) {
        let counter = Arc::new(Mutex::new(0i64));
        let read = Arc::clone(&counter);
        let write_ctr = Arc::clone(&counter);

        let mut root = WoopsaObject::root();
        let mut device = WoopsaObject::new("Device");
        device.add_property(
            "Count",
            WoopsaValueType::Integer,
            Box::new(move || (*read.lock().unwrap()).into()),
            Box::new(move |v| {
                *write_ctr.lock().unwrap() = v.as_i64()?;
                Ok(v)
            }),
        );
        root.add_item(Arc::new(device));
        (counter, Arc::new(root))
    }

    fn resolver_for(root: &Arc<dyn WoopsaNode>) -> PropertyResolver {
        let root = Arc::clone(root);
        Arc::new(move |path: &str| match resolve(&root, path) {
            Ok(Resolved::Property { node, property }) => Some((node, property.to_string())),
            _ => None,
        })
    }

    fn test_config() -> SubscriptionConfig {
        SubscriptionConfig {
            wait_notification_timeout: Duration::from_millis(150),
            ..SubscriptionConfig::default()
        }
    }

    #[test]
    fn register_rejects_publish_once_with_monitor_interval() {
        let (_c, root) = counter_tree();
        let (service, _obj) = build(resolver_for(&root), test_config());
        let channel = service.create_channel(10);
        let err = service
            .register(
                channel,
                "/Device/Count",
                Duration::from_millis(100),
                PUBLISH_INTERVAL_ONCE,
            )
            .unwrap_err();
        assert!(matches!(err, WoopsaError::InvalidOperation(_)));
    }

    #[tokio::test]
    async fn initial_value_published_and_follows_changes() {
        let (counter, root) = counter_tree();
        *counter.lock().unwrap() = 42;
        let (service, _obj) = build(resolver_for(&root), test_config());
        let channel = service.create_channel(10);
        let sub = service
            .register(
                channel,
                "/Device/Count",
                Duration::from_millis(10),
                Duration::from_millis(10),
            )
            .unwrap();
        assert_eq!(sub, 1);

        let batch = service.wait_notification_blocking(channel, 0).unwrap();
        let arr = batch.as_array().unwrap();
        assert_eq!(arr.len(), 1);
        assert_eq!(arr[0]["Value"]["Value"], 42);
        assert_eq!(arr[0]["SubscriptionId"], 1);
        let first_id = arr[0]["Id"].as_i64().unwrap();
        assert!((MIN_NOTIFICATION_ID..=MAX_NOTIFICATION_ID).contains(&first_id));

        *counter.lock().unwrap() = 43;
        tokio::time::sleep(Duration::from_millis(150)).await;
        let batch = service
            .wait_notification_blocking(channel, first_id)
            .unwrap();
        let arr = batch.as_array().unwrap();
        assert_eq!(arr.len(), 1);
        assert_eq!(arr[0]["Value"]["Value"], 43);
        assert!(arr[0]["Id"].as_i64().unwrap() > first_id);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn overflow_reports_loss_then_recovers() {
        let (counter, root) = counter_tree();
        let (service, _obj) = build(resolver_for(&root), test_config());
        let channel = service.create_channel(2);
        service
            .register(
                channel,
                "/Device/Count",
                Duration::from_millis(5),
                Duration::from_millis(5),
            )
            .unwrap();

        // Fill the queue well beyond capacity without draining.
        for i in 1..=12 {
            *counter.lock().unwrap() = i;
            tokio::time::sleep(Duration::from_millis(15)).await;
        }

        let err = service.wait_notification_blocking(channel, 0).unwrap_err();
        assert!(matches!(err, WoopsaError::NotificationsLost(_)));

        // Acknowledge with 0 and receive whatever is left.
        let batch = service.wait_notification_blocking(channel, 0).unwrap();
        let arr = batch.as_array().unwrap();
        assert!(!arr.is_empty() && arr.len() <= 2);
    }

    #[test]
    fn invalid_channel_is_reported() {
        let (_c, root) = counter_tree();
        let (service, _obj) = build(resolver_for(&root), test_config());
        let err = service.wait_notification_blocking(999, 0).unwrap_err();
        assert!(matches!(err, WoopsaError::InvalidSubscriptionChannel(_)));
    }

    #[test]
    fn unregister_reports_missing() {
        let (_c, root) = counter_tree();
        let (service, _obj) = build(resolver_for(&root), test_config());
        let channel = service.create_channel(5);
        assert!(!service.unregister(channel, 7).unwrap());
        let err = service.unregister(99, 1).unwrap_err();
        assert!(matches!(err, WoopsaError::InvalidSubscriptionChannel(_)));
    }
}
