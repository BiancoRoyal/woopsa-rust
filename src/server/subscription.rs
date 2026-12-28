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
//! Notifications stay queued until acknowledged through `LastNotificationId`, so
//! a lost HTTP response does not lose notifications.
//! Queue overflow drops the oldest notification and makes every `WaitNotification`
//! fail with `WoopsaNotificationsLostException` until the client acknowledges the
//! loss with `LastNotificationId = 0`.
//!
//! Each subscription is sampled by one tokio task that is aborted as soon as the
//! subscription is dropped (unregistered, channel expired, service dropped).

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use jiff::Timestamp;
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
    /// URLs including the route prefix under which clients reach this server,
    /// e.g. `http://plant.example/woopsa`. A `PropertyLink` may name one of
    /// them; links to any other server are rejected. Default: none.
    pub server_urls: Vec<String>,
}

impl Default for SubscriptionConfig {
    fn default() -> Self {
        SubscriptionConfig {
            wait_notification_timeout: Duration::from_secs(5),
            channel_lifetime: Duration::from_secs(20 * 60),
            channel_lifetime_check_interval: Duration::from_secs(60),
            server_urls: Vec::new(),
        }
    }
}

/// Notification id range per the C# reference.
pub const MIN_NOTIFICATION_ID: i64 = 1;
pub const MAX_NOTIFICATION_ID: i64 = 1_000_000_000;

/// Upper bound of notifications per `WaitNotification` response (C# reference).
const MAX_GROUPED_NOTIFICATION_COUNT: usize = 1000;
/// Reset value of `LastNotificationId`: acknowledges lost notifications.
const ID_RESET_LOST_NOTIFICATIONS: i64 = 0;
/// Longer client-supplied intervals are clamped: keeps timer arithmetic from
/// overflowing and is indistinguishable from "never" in practice.
const MAX_INTERVAL: Duration = Duration::from_secs(10 * 365 * 24 * 3600);
/// Fastest sampling/publishing cadence, protects the server from hot loops.
const MIN_INTERVAL: Duration = Duration::from_millis(5);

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
    /// Last sampled value — only changed values are notified (C# `IsSameValue`).
    last_value: Option<WoopsaValue>,
    /// Sampled values waiting for the next publish tick.
    pending: VecDeque<WoopsaValue>,
    /// Whether this subscription runs in last-published-value-only mode.
    last_published_only: bool,
    /// Sampling task; `None` for one-shot subscriptions.
    sampler: Option<tokio::task::AbortHandle>,
}

impl Drop for Subscription {
    fn drop(&mut self) {
        if let Some(sampler) = &self.sampler {
            sampler.abort();
        }
    }
}

struct Channel {
    subscriptions: HashMap<i64, Subscription>,
    queue: VecDeque<QueuedNotification>,
    capacity: usize,
    /// Id of the last notification handed to the client, 0 before the first.
    last_delivered_id: i64,
    /// Set on overflow, cleared only by the client's explicit acknowledgement.
    notifications_lost: bool,
    /// Last *client* activity; publishing does not keep a channel alive.
    last_used: std::time::Instant,
}

struct QueuedNotification {
    subscription_id: i64,
    value: WoopsaValue,
    id: i64,
}

struct Inner {
    channels: HashMap<i64, Channel>,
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
    /// Whether the periodic channel cleanup task has been started.
    sweeper_started: AtomicBool,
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
                next_subscription_id: 1,
                next_notification_id: MIN_NOTIFICATION_ID,
            }),
            cond: Condvar::new(),
        }),
        config,
        resolver,
        sweeper_started: AtomicBool::new(false),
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
    // finite but beyond what Duration can hold: as good as "never"
    Ok(Duration::try_from_secs_f64(seconds).unwrap_or(MAX_INTERVAL))
}

impl SubscriptionService {
    /// CreateSubscriptionChannel(NotificationQueueSize) → Integer.
    pub fn create_channel(&self, notification_queue_size: i64) -> i64 {
        self.start_sweeper();
        let mut inner = self.shared.inner.lock().unwrap();
        let id = std::iter::repeat_with(random_channel_id)
            .find(|id| !inner.channels.contains_key(id))
            .expect("the iterator is infinite");
        inner.channels.insert(
            id,
            Channel {
                subscriptions: HashMap::new(),
                queue: VecDeque::new(),
                capacity: notification_queue_size.max(1) as usize,
                last_delivered_id: 0,
                notifications_lost: false,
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
        // Ignoring the server part would deliver the values of another property.
        if link.server_url.is_some_and(|url| !self.is_own_url(&url)) {
            return Err(WoopsaError::invalid_operation(format!(
                "Cannot subscribe to a property of another server: {property_link}"
            )));
        }
        let (node, property) = (self.resolver)(&link.path).ok_or_else(|| {
            WoopsaError::not_found(format!("Woopsa element not found : {property_link}"))
        })?;

        let last_published_only = monitor_interval == MONITOR_INTERVAL_LAST_PUBLISHED_VALUE_ONLY;
        let one_shot = last_published_only && publish_interval == PUBLISH_INTERVAL_ONCE;
        let runtime = if one_shot {
            None
        } else {
            Some(tokio::runtime::Handle::try_current().map_err(|_| {
                WoopsaError::other("RegisterSubscription needs a running tokio runtime")
            })?)
        };

        // User code runs outside the lock: it may be slow or panic.
        let initial = node.read_property(&property).ok().map(stamped);

        let mut inner = self.shared.inner.lock().unwrap();
        if !inner.channels.contains_key(&channel_id) {
            return Err(invalid_channel(channel_id));
        }
        let id = inner.next_subscription_id;
        inner.next_subscription_id += 1;

        // The task cannot touch the subscription before the lock is released.
        let sampler = runtime.map(|runtime| {
            runtime
                .spawn(run_sampler(
                    Arc::downgrade(&self.shared),
                    SampledProperty {
                        channel_id,
                        subscription_id: id,
                        node,
                        property,
                    },
                    (!last_published_only)
                        .then(|| monitor_interval.clamp(MIN_INTERVAL, MAX_INTERVAL)),
                    publish_interval.clamp(MIN_INTERVAL, MAX_INTERVAL),
                ))
                .abort_handle()
        });

        if let Some(channel) = inner.channels.get_mut(&channel_id) {
            channel.last_used = std::time::Instant::now();
            channel.subscriptions.insert(
                id,
                Subscription {
                    last_value: initial.clone(),
                    pending: initial.into_iter().collect(),
                    last_published_only,
                    sampler,
                },
            );
        }
        // C# monitor ctor: force immediate publishing of the current value.
        if publish_pending(&mut inner, channel_id, id) {
            self.shared.cond.notify_all();
        }
        Ok(id)
    }

    fn is_own_url(&self, url: &str) -> bool {
        let same = |own: &String| {
            own.trim_end_matches('/')
                .eq_ignore_ascii_case(url.trim_end_matches('/'))
        };
        self.config.server_urls.iter().any(same)
    }

    /// UnregisterSubscription(SubscriptionChannel, SubscriptionId) → Logical.
    pub fn unregister(&self, channel_id: i64, subscription_id: i64) -> Result<bool, WoopsaError> {
        let mut inner = self.shared.inner.lock().unwrap();
        let channel = inner
            .channels
            .get_mut(&channel_id)
            .ok_or_else(|| invalid_channel(channel_id))?;
        channel.last_used = std::time::Instant::now();
        let found = channel.subscriptions.remove(&subscription_id).is_some();
        channel
            .queue
            .retain(|n| n.subscription_id != subscription_id);
        Ok(found)
    }

    /// WaitNotification(SubscriptionChannel, LastNotificationId) → JsonData.
    ///
    /// Blocking with timeout (Condvar) — wrap in `spawn_blocking` from async.
    /// `last_notification_id` acknowledges everything up to that id; delivered
    /// notifications are repeated until acknowledged. After an overflow every
    /// call fails with `WoopsaNotificationsLostException` until the client
    /// acknowledges the loss with `LastNotificationId = 0`.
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

            if last_notification_id == ID_RESET_LOST_NOTIFICATIONS {
                channel.notifications_lost = false;
            } else if channel.notifications_lost {
                return Err(WoopsaError::notifications_lost(
                    "Notifications have been lost because the queue was full. Acknowledge the \
                     error by calling WaitNotification with LastNotificationId = 0",
                ));
            } else if is_acknowledged(last_notification_id, channel.last_delivered_id) {
                // Only what was delivered can be acknowledged; any other id
                // would delete notifications the client has never seen.
                while channel
                    .queue
                    .front()
                    .is_some_and(|n| is_acknowledged(n.id, last_notification_id))
                {
                    channel.queue.pop_front();
                }
            }

            if !channel.queue.is_empty() {
                let delivered = &mut channel.last_delivered_id;
                let batch = channel
                    .queue
                    .iter()
                    .take(MAX_GROUPED_NOTIFICATION_COUNT)
                    .inspect(|n| *delivered = n.id)
                    .map(|n| {
                        json!({
                            "Value": value_result(&n.value),
                            "SubscriptionId": n.subscription_id,
                            "Id": n.id,
                        })
                    })
                    .collect();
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

    /// Drop channels unused beyond their lifetime. Runs automatically every
    /// `channel_lifetime_check_interval` once a channel has been created.
    pub fn sweep_expired_channels(&self) {
        sweep(&self.shared, self.config.channel_lifetime);
    }

    /// Start the periodic cleanup on first use inside a runtime. Deferred from
    /// `build`, which may legitimately run before the runtime exists.
    fn start_sweeper(&self) {
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        if self.sweeper_started.swap(true, Ordering::Relaxed) {
            return;
        }
        let shared = Arc::downgrade(&self.shared);
        let lifetime = self.config.channel_lifetime;
        let period = self
            .config
            .channel_lifetime_check_interval
            .clamp(MIN_INTERVAL, MAX_INTERVAL);
        runtime.spawn(async move {
            loop {
                tokio::time::sleep(period).await;
                let Some(shared) = shared.upgrade() else {
                    return;
                };
                sweep(&shared, lifetime);
            }
        });
    }
}

fn sweep(shared: &Shared, lifetime: Duration) {
    let mut inner = shared.inner.lock().unwrap();
    inner
        .channels
        .retain(|_, ch| ch.last_used.elapsed() < lifetime);
}

/// What a sampling task watches, and for whom.
struct SampledProperty {
    channel_id: i64,
    subscription_id: i64,
    node: Arc<dyn WoopsaNode>,
    property: String,
}

/// Sampling/publishing loop of one subscription. `monitor_interval == None`
/// means last-published-value-only: sample right before publishing.
async fn run_sampler(
    shared: std::sync::Weak<Shared>,
    target: SampledProperty,
    monitor_interval: Option<Duration>,
    publish_interval: Duration,
) {
    let ticker = |period: Duration| {
        let mut ticker = tokio::time::interval_at(tokio::time::Instant::now() + period, period);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        ticker
    };
    let mut monitor = ticker(monitor_interval.unwrap_or(MAX_INTERVAL));
    let mut publish = ticker(publish_interval);
    loop {
        let publishing = tokio::select! {
            _ = monitor.tick(), if monitor_interval.is_some() => false,
            _ = publish.tick() => true,
        };
        let Some(shared) = shared.upgrade() else {
            return;
        };
        if !publishing || monitor_interval.is_none() {
            sample(&shared, &target);
        }
        if publishing {
            let mut inner = shared.inner.lock().unwrap();
            if publish_pending(&mut inner, target.channel_id, target.subscription_id) {
                shared.cond.notify_all();
            }
        }
    }
}

/// C# stamps the value at enqueue time when it carries no time stamp.
fn stamped(value: WoopsaValue) -> WoopsaValue {
    if value.timestamp().is_none() {
        value.with_timestamp(Timestamp::now())
    } else {
        value
    }
}

/// Read the property and remember the value for publishing if it changed.
fn sample(shared: &Shared, target: &SampledProperty) {
    // User code runs outside the lock: it may be slow or panic.
    let Ok(value) = target.node.read_property(&target.property) else {
        return;
    };
    let mut inner = shared.inner.lock().unwrap();
    let Some(channel) = inner.channels.get_mut(&target.channel_id) else {
        return;
    };
    let Some(subscription) = channel.subscriptions.get_mut(&target.subscription_id) else {
        return;
    };
    let unchanged = subscription.last_value.as_ref().is_some_and(|last| {
        last.as_text() == value.as_text() && last.value_type() == value.value_type()
    });
    if unchanged {
        return;
    }
    let value = stamped(value);
    subscription.last_value = Some(value.clone());
    if subscription.last_published_only {
        subscription.pending.clear();
    } else if subscription.pending.len() >= channel.capacity {
        // It would not fit into the queue either; do not collect it until then.
        subscription.pending.pop_front();
        channel.notifications_lost = true;
    }
    subscription.pending.push_back(value);
}

/// Move the pending values of one subscription into the channel queue,
/// respecting its capacity. Returns whether anything was published.
fn publish_pending(inner: &mut Inner, channel_id: i64, subscription_id: i64) -> bool {
    let Some(channel) = inner.channels.get_mut(&channel_id) else {
        return false;
    };
    let Some(subscription) = channel.subscriptions.get_mut(&subscription_id) else {
        return false;
    };
    let values = std::mem::take(&mut subscription.pending);
    if values.is_empty() {
        return false;
    }
    if subscription.last_published_only {
        // only the last value matters: replace what was not acknowledged yet
        channel
            .queue
            .retain(|n| n.subscription_id != subscription_id);
    }
    for value in values {
        if channel.queue.len() >= channel.capacity {
            channel.queue.pop_front();
            channel.notifications_lost = true;
        }
        channel.queue.push_back(QueuedNotification {
            subscription_id,
            value,
            id: alloc_notification_id(&mut inner.next_notification_id),
        });
    }
    true
}

/// Whether acknowledging `last` covers notification `id`. Ids wrap around at
/// [`MAX_NOTIFICATION_ID`], hence the comparison on the id circle.
fn is_acknowledged(id: i64, last: i64) -> bool {
    (MIN_NOTIFICATION_ID..=MAX_NOTIFICATION_ID).contains(&last)
        && (last - id).rem_euclid(MAX_NOTIFICATION_ID) < MAX_NOTIFICATION_ID / 2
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

/// Channel ids are random, not counted: after a server restart a client that
/// still uses its old id must not hit the new channel of another client.
/// Positive `Int32` values, which every reference client can handle.
fn random_channel_id() -> i64 {
    use std::hash::{BuildHasher, RandomState};
    let random = RandomState::new().hash_one(std::time::Instant::now());
    1 + (random % (i32::MAX as u64)) as i64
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

        let err = service.wait_notification_blocking(channel, 1).unwrap_err();
        assert!(matches!(err, WoopsaError::NotificationsLost(_)));

        // Acknowledge with 0 and receive whatever is left.
        let batch = service.wait_notification_blocking(channel, 0).unwrap();
        let arr = batch.as_array().unwrap();
        assert!(!arr.is_empty() && arr.len() <= 2);
    }

    #[test]
    fn acknowledgement_survives_id_wrap_around() {
        assert!(is_acknowledged(5, 5));
        assert!(is_acknowledged(4, 5));
        assert!(!is_acknowledged(6, 5));
        assert!(is_acknowledged(MAX_NOTIFICATION_ID, 2));
        assert!(!is_acknowledged(2, MAX_NOTIFICATION_ID));
        assert!(!is_acknowledged(1, 0));
        assert!(!is_acknowledged(1, i64::MIN));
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
