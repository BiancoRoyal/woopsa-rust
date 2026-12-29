//! Publish/Subscribe: the `SubscriptionService` WOOPSA object (native extension).
//!
//! Semantics mirror the C# `WoopsaSubscriptionService`:
//! - `CreateSubscriptionChannel(NotificationQueueSize)` → channel id
//! - `RegisterSubscription(SubscriptionChannel, PropertyLink, MonitorInterval, PublishInterval)` → subscription id
//! - `UnregisterSubscription(SubscriptionChannel, SubscriptionId)` → Logical
//! - `WaitNotification(SubscriptionChannel, LastNotificationId)` → JsonData (waits ≤ 5 s)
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
//! When the reading of a property fails or panics, its value is `Null`: a
//! subscriber would otherwise take the last one for current, for example of a
//! broken sensor. A getter that hangs reports nothing.
//!
//! The readings of a subscription end as soon as it is dropped (unregistered,
//! channel expired, service dropped); see `sampling` for their timing.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use jiff::Timestamp;
use serde_json::{Value, json};

use crate::error::WoopsaError;
use crate::link::WoopsaLink;
use crate::meta::value_result;
use crate::node::{ArgumentInfo, WoopsaNode};
use crate::object::WoopsaObject;
use crate::server::multirequest::{MAX_READ_DEPTH, check_depth};
use crate::server::sampling::{Sampled, Sampler};
use crate::value::{WoopsaValue, WoopsaValueType};

/// Tunables for the subscription service; defaults follow the C# reference.
///
/// ```
/// let mut config = woopsa::server::SubscriptionConfig::default();
/// config.max_channels = 100;
/// ```
#[derive(Debug, Clone)]
#[non_exhaustive]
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
    /// Channels that may exist at the same time. Default: 10 000.
    pub max_channels: usize,
    /// Subscriptions that may exist at the same time, over all channels.
    /// Default: 100 000.
    pub max_subscriptions: usize,
    /// Memory for the values kept for all subscriptions, in bytes. When it is
    /// used up, new values are dropped and reported as lost. Default: 256 MiB.
    pub max_memory: usize,
    /// The same for a single channel, so that a client that does not fetch its
    /// notifications cannot use up the memory of the others. Default: 32 MiB.
    pub max_channel_memory: usize,
    /// Subscriptions that want shorter intervals get this one. The processor
    /// time that clients can cause is about `max_subscriptions` divided by it;
    /// a core manages several 100 000 readings of simple getters per second.
    /// Default and least: 5 ms.
    pub min_interval: Duration,
}

impl Default for SubscriptionConfig {
    fn default() -> Self {
        SubscriptionConfig {
            wait_notification_timeout: Duration::from_secs(5),
            channel_lifetime: Duration::from_secs(20 * 60),
            channel_lifetime_check_interval: Duration::from_secs(60),
            server_urls: Vec::new(),
            max_channels: 10_000,
            max_subscriptions: 100_000,
            max_memory: 256 * 1024 * 1024,
            max_channel_memory: 32 * 1024 * 1024,
            min_interval: MIN_INTERVAL,
        }
    }
}

/// Notification id range of the specification.
pub const MIN_NOTIFICATION_ID: i64 = 1;
pub const MAX_NOTIFICATION_ID: i64 = 1_000_000_000;

/// Upper bound of notifications per `WaitNotification` response.
const MAX_GROUPED_NOTIFICATION_COUNT: usize = 1000;
/// Upper bound of one response as JSON; a larger single value is sent alone.
const MAX_GROUPED_BYTES: usize = 16 * 1024 * 1024;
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

/// Memory for values, in bytes.
struct Budget {
    used: AtomicUsize,
    limit: usize,
}

impl Budget {
    fn new(limit: usize) -> Arc<Self> {
        Arc::new(Budget {
            used: AtomicUsize::new(0),
            limit,
        })
    }
}

/// A value kept for subscribers. Shared, not copied, between the last sampled
/// value, the queue and responses; counts towards both budgets while it lives.
struct KeptValue {
    value: WoopsaValue,
    bytes: usize,
    /// Upper bound of its size as JSON.
    encoded: usize,
    /// Of the channel and of the whole server.
    budgets: [Arc<Budget>; 2],
}

impl KeptValue {
    /// What a value needs besides its text, roughly; in JSON as well.
    const OVERHEAD: usize = 128;

    /// `None` if one of the budgets is used up.
    fn new(value: WoopsaValue, budgets: [Arc<Budget>; 2]) -> Option<Arc<Self>> {
        let text = value.as_text();
        let bytes = text.len() + Self::OVERHEAD;
        let encoded = text.bytes().map(encoded_length).sum::<usize>() + Self::OVERHEAD;
        let mut fits = true;
        for budget in &budgets {
            fits &= budget.used.fetch_add(bytes, Ordering::Relaxed) + bytes <= budget.limit;
        }
        // Created in any case: dropping it gives the bytes back.
        let kept = Arc::new(KeptValue {
            value,
            bytes,
            encoded,
            budgets,
        });
        fits.then_some(kept)
    }
}

impl Drop for KeptValue {
    fn drop(&mut self) {
        for budget in &self.budgets {
            budget.used.fetch_sub(self.bytes, Ordering::Relaxed);
        }
    }
}

/// Length of a byte of text within a JSON string.
fn encoded_length(byte: u8) -> usize {
    match byte {
        b'"' | b'\\' | b'\n' | b'\r' | b'\t' | 0x08 | 0x0C => 2,
        0..0x20 => 6,
        _ => 1,
    }
}

struct Subscription {
    /// Last sampled value — only changed values are notified (C# `IsSameValue`).
    last_value: Arc<KeptValue>,
    /// Sampled values waiting for the next publish tick.
    pending: VecDeque<Arc<KeptValue>>,
    /// Whether this subscription runs in last-published-value-only mode.
    last_published_only: bool,
    /// Keeps the readings going; `None` for one-shot subscriptions.
    _property: Option<Arc<SampledProperty>>,
}

struct Channel {
    subscriptions: HashMap<i64, Subscription>,
    queue: VecDeque<QueuedNotification>,
    capacity: usize,
    /// Counted per channel: with a common counter, the ids of a quiet channel
    /// could lag so far behind that new ones look already acknowledged.
    next_notification_id: i64,
    /// Id of the last notification handed to the client, 0 before the first.
    last_delivered_id: i64,
    loss: Loss,
    memory: Arc<Budget>,
    /// Wakes the clients waiting on this channel, and no others.
    wakeup: Arc<tokio::sync::Notify>,
    /// Last *client* activity; publishing does not keep a channel alive.
    last_used: std::time::Instant,
}

/// Whether notifications were dropped because the queue was full.
#[derive(Clone, Copy, PartialEq)]
enum Loss {
    None,
    /// The client does not know yet, so it cannot acknowledge the loss.
    Unreported,
    /// Every call fails until the client acknowledges the loss with id 0.
    Reported,
}

impl Channel {
    fn acknowledge(&mut self, last_notification_id: i64) -> Result<(), WoopsaError> {
        if last_notification_id == ID_RESET_LOST_NOTIFICATIONS && self.loss == Loss::Reported {
            self.loss = Loss::None;
        }
        // Before reporting a loss, otherwise a full queue would never empty.
        // Only what was delivered can be acknowledged; any other id would
        // delete notifications the client has never seen.
        if is_acknowledged(last_notification_id, self.last_delivered_id) {
            while self
                .queue
                .front()
                .is_some_and(|n| is_acknowledged(n.id, last_notification_id))
            {
                self.queue.pop_front();
            }
        }
        self.report_loss()
    }

    fn report_loss(&mut self) -> Result<(), WoopsaError> {
        if self.loss == Loss::None {
            return Ok(());
        }
        self.loss = Loss::Reported;
        Err(WoopsaError::notifications_lost(
            "Notifications have been lost because the queue was full. Acknowledge the error by \
             calling WaitNotification with LastNotificationId = 0",
        ))
    }

    /// Notifications to deliver now; they stay queued until acknowledged.
    fn next_batch(&mut self) -> Result<Vec<QueuedNotification>, WoopsaError> {
        self.report_loss()?;
        let mut bytes = 0;
        let fits = |n: &&QueuedNotification| {
            let first = bytes == 0;
            bytes += n.value.encoded;
            first || bytes <= MAX_GROUPED_BYTES
        };
        let batch: Vec<_> = self
            .queue
            .iter()
            .take(MAX_GROUPED_NOTIFICATION_COUNT)
            .take_while(fits)
            .cloned()
            .collect();
        if let Some(last) = batch.last() {
            self.last_delivered_id = last.id;
        }
        Ok(batch)
    }

    fn enqueue(&mut self, subscription_id: i64, value: Arc<KeptValue>) {
        if self.queue.len() >= self.capacity {
            self.queue.pop_front();
            self.lose();
        }
        self.queue.push_back(QueuedNotification {
            subscription_id,
            value,
            id: alloc_notification_id(&mut self.next_notification_id),
        });
    }

    fn lose(&mut self) {
        if self.loss == Loss::None {
            self.loss = Loss::Unreported;
        }
    }
}

/// The channel a client is using right now, which keeps it alive.
fn used_channel(inner: &mut Inner, channel_id: i64) -> Result<&mut Channel, WoopsaError> {
    let channel = inner
        .channels
        .get_mut(&channel_id)
        .ok_or_else(|| invalid_channel(channel_id))?;
    channel.last_used = std::time::Instant::now();
    Ok(channel)
}

fn batch_to_json(batch: &[QueuedNotification]) -> Value {
    let to_json = |n: &QueuedNotification| {
        json!({
            "Value": value_result(&n.value.value),
            "SubscriptionId": n.subscription_id,
            "Id": n.id,
        })
    };
    Value::Array(batch.iter().map(to_json).collect())
}

#[derive(Clone)]
struct QueuedNotification {
    subscription_id: i64,
    value: Arc<KeptValue>,
    id: i64,
}

struct Inner {
    channels: HashMap<i64, Channel>,
    next_subscription_id: i64,
}

struct Shared {
    inner: Mutex<Inner>,
    memory: Arc<Budget>,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn keep(&self, value: WoopsaValue, channel: &Arc<Budget>) -> Option<Arc<KeptValue>> {
        let budgets = [Arc::clone(channel), Arc::clone(&self.memory)];
        KeptValue::new(stamped(value), budgets)
    }
}

/// The subscription engine. Shared via `Arc<SubscriptionService>`.
pub struct SubscriptionService {
    shared: Arc<Shared>,
    config: SubscriptionConfig,
    resolver: PropertyResolver,
    sampler: Sampler,
    /// The periodic cleanup of channels.
    sweeper: Mutex<Option<tokio::task::AbortHandle>>,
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
            }),
            memory: Budget::new(config.max_memory),
        }),
        config,
        resolver,
        sampler: Sampler::default(),
        sweeper: Mutex::default(),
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
                Ok(svc.create_channel(size)?.into())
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
                let (channel, last) = wait_arguments(args)?;
                let json = svc.poll_notifications(channel, last)?;
                WoopsaValue::from_json_value(json)
            }),
        );
    }

    (service, object)
}

/// Channel and last notification id of a `WaitNotification` call.
pub(super) fn wait_arguments(
    args: &HashMap<String, WoopsaValue>,
) -> Result<(i64, i64), WoopsaError> {
    Ok((
        arg_i64(args, "SubscriptionChannel")?,
        arg_i64(args, "LastNotificationId")?,
    ))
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
    pub fn create_channel(&self, notification_queue_size: i64) -> Result<i64, WoopsaError> {
        self.keep_running();
        let mut inner = self.shared.lock();
        if inner.channels.len() >= self.config.max_channels {
            return Err(WoopsaError::other("Too many subscription channels"));
        }
        let id = std::iter::repeat_with(random_channel_id)
            .find(|id| !inner.channels.contains_key(id))
            .expect("the iterator is infinite");
        inner.channels.insert(
            id,
            Channel {
                subscriptions: HashMap::new(),
                queue: VecDeque::new(),
                capacity: notification_queue_size.max(1) as usize,
                next_notification_id: MIN_NOTIFICATION_ID,
                last_delivered_id: 0,
                loss: Loss::None,
                memory: Budget::new(self.config.max_channel_memory),
                wakeup: Arc::default(),
                last_used: std::time::Instant::now(),
            },
        );
        Ok(id)
    }

    /// RegisterSubscription(...) → Integer subscription id.
    pub fn register(
        &self,
        channel_id: i64,
        property_link: &str,
        monitor_interval: Duration,
        publish_interval: Duration,
    ) -> Result<i64, WoopsaError> {
        // The specification defines 0 only together with a monitor interval of
        // 0; the C# server rejects other combinations as well.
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
        let (node, property) =
            (self.resolver)(&link.path).ok_or_else(|| WoopsaError::not_found(property_link))?;

        let last_published_only = monitor_interval == MONITOR_INTERVAL_LAST_PUBLISHED_VALUE_ONLY;
        let one_shot = last_published_only && publish_interval == PUBLISH_INTERVAL_ONCE;
        let runtime = if one_shot {
            None
        } else {
            Some(tokio::runtime::Handle::try_current().map_err(|_| {
                WoopsaError::other("RegisterSubscription needs a running tokio runtime")
            })?)
        };

        let memory = {
            let mut inner = self.shared.lock();
            Arc::clone(&used_channel(&mut inner, channel_id)?.memory)
        };
        // User code runs outside the lock: it may be slow or panic.
        let initial = read_guarded(&*node, &property);
        let initial = self
            .shared
            .keep(initial, &memory)
            .ok_or_else(|| WoopsaError::other("The memory for subscribed values is used up"))?;

        let mut inner = self.shared.lock();
        if !inner.channels.contains_key(&channel_id) {
            return Err(invalid_channel(channel_id));
        }
        let existing: usize = inner.channels.values().map(|c| c.subscriptions.len()).sum();
        if existing >= self.config.max_subscriptions {
            return Err(WoopsaError::other("Too many subscriptions"));
        }
        let id = inner.next_subscription_id;
        inner.next_subscription_id += 1;

        let property = runtime.is_some().then(|| {
            Arc::new(SampledProperty {
                shared: Arc::downgrade(&self.shared),
                channel_id,
                subscription_id: id,
                node,
                property,
            })
        });
        let target = property.as_ref().map(Arc::downgrade);
        if let Some(channel) = inner.channels.get_mut(&channel_id) {
            channel.last_used = std::time::Instant::now();
            channel.subscriptions.insert(
                id,
                Subscription {
                    last_value: initial.clone(),
                    pending: [initial].into(),
                    last_published_only,
                    _property: property,
                },
            );
        }
        // C# monitor ctor: force immediate publishing of the current value.
        publish_pending(&mut inner, channel_id, id);
        drop(inner);
        if let (Some(runtime), Some(target)) = (runtime, target) {
            let least = self.config.min_interval.clamp(MIN_INTERVAL, MAX_INTERVAL);
            let monitor =
                (!last_published_only).then(|| monitor_interval.clamp(least, MAX_INTERVAL));
            let publish = publish_interval.clamp(least, MAX_INTERVAL);
            self.sampler.add(&runtime, target, monitor, publish);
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
        let mut inner = self.shared.lock();
        let channel = used_channel(&mut inner, channel_id)?;
        let removed = channel.subscriptions.remove(&subscription_id);
        channel
            .queue
            .retain(|n| n.subscription_id != subscription_id);
        // It may own the last reference to a node, whose destructor is user code.
        drop(inner);
        Ok(removed.is_some())
    }

    /// `WaitNotification` for async callers: waits without occupying a thread.
    ///
    /// `last_notification_id` acknowledges everything up to that id; delivered
    /// notifications are repeated until acknowledged. After an overflow every
    /// call fails with `WoopsaNotificationsLostException` until the client,
    /// having been told, acknowledges the loss with `LastNotificationId = 0`.
    pub async fn wait_notification(
        &self,
        channel_id: i64,
        last_notification_id: i64,
    ) -> Result<Value, WoopsaError> {
        let timeout = self.config.wait_notification_timeout.min(MAX_INTERVAL);
        let deadline = tokio::time::Instant::now() + timeout;
        self.keep_running();
        let wakeup = {
            let mut inner = self.shared.lock();
            let channel = used_channel(&mut inner, channel_id)?;
            channel.acknowledge(last_notification_id)?;
            Arc::clone(&channel.wakeup)
        };
        let mut expired = false;
        loop {
            // Created before looking at the queue: from here on, no wake-up is missed.
            let published = wakeup.notified();
            let batch = {
                let mut inner = self.shared.lock();
                used_channel(&mut inner, channel_id)?.next_batch()?
            };
            if !batch.is_empty() || expired {
                return Ok(batch_to_json(&batch));
            }
            expired = tokio::time::timeout_at(deadline, published).await.is_err();
        }
    }

    /// Like [`wait_notification`](Self::wait_notification), but returns at once
    /// with what is available. A `WaitNotification` inside a `MultiRequest`
    /// does this too: it would hold up the other requests.
    pub fn poll_notifications(
        &self,
        channel_id: i64,
        last_notification_id: i64,
    ) -> Result<Value, WoopsaError> {
        let batch = {
            let mut inner = self.shared.lock();
            let channel = used_channel(&mut inner, channel_id)?;
            channel.acknowledge(last_notification_id)?;
            channel.next_batch()?
        };
        Ok(batch_to_json(&batch))
    }

    /// Drop channels unused beyond their lifetime. Runs automatically every
    /// `channel_lifetime_check_interval` once a channel has been created.
    pub fn sweep_expired_channels(&self) {
        sweep(&self.shared, self.config.channel_lifetime);
    }

    /// Start the background tasks, now that there is a runtime, or again if the
    /// runtime on which they were running has ended.
    fn keep_running(&self) {
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        self.sampler.keep_running(&runtime);
        let mut sweeper = (self.sweeper.lock()).unwrap_or_else(PoisonError::into_inner);
        if sweeper.as_ref().is_some_and(|task| !task.is_finished()) {
            return;
        }
        let shared = Arc::downgrade(&self.shared);
        let lifetime = self.config.channel_lifetime;
        let period = self
            .config
            .channel_lifetime_check_interval
            .clamp(MIN_INTERVAL, MAX_INTERVAL);
        let task = runtime.spawn(async move {
            loop {
                tokio::time::sleep(period).await;
                let Some(shared) = shared.upgrade() else {
                    return;
                };
                // Destructors of nodes may block, or panic.
                let _ = tokio::task::spawn_blocking(move || sweep(&shared, lifetime)).await;
            }
        });
        *sweeper = Some(task.abort_handle());
    }
}

fn sweep(shared: &Shared, lifetime: Duration) {
    let mut inner = shared.lock();
    let expired = |channel: &Channel| {
        // A waiting client holds a second reference.
        let waiting = Arc::strong_count(&channel.wakeup) > 1;
        !waiting && channel.last_used.elapsed() >= lifetime
    };
    let ids: Vec<i64> = (inner.channels.iter())
        .filter_map(|(id, channel)| expired(channel).then_some(*id))
        .collect();
    let removed: Vec<_> = (ids.iter())
        .filter_map(|id| inner.channels.remove(id))
        .collect();
    // Destructors of nodes are user code, so not with the lock held.
    drop(inner);
    drop(removed);
}

/// What a subscription watches, and for whom.
struct SampledProperty {
    shared: std::sync::Weak<Shared>,
    channel_id: i64,
    subscription_id: i64,
    node: Arc<dyn WoopsaNode>,
    property: String,
}

impl Sampled for SampledProperty {
    fn sample(&self) {
        let value = read_guarded(&*self.node, &self.property);
        if let Some(shared) = self.shared.upgrade() {
            remember(&shared, self, value);
        }
    }

    fn publish(&self) {
        if let Some(shared) = self.shared.upgrade() {
            let mut inner = shared.lock();
            publish_pending(&mut inner, self.channel_id, self.subscription_id);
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

/// Runs user code, so never call it with a lock held. The value is `Null` if
/// the reading fails or panics, or if clients could not parse the value.
fn read_guarded(node: &dyn WoopsaNode, property: &str) -> WoopsaValue {
    let read = || node.read_property(property);
    let value = std::panic::catch_unwind(std::panic::AssertUnwindSafe(read));
    let value = value.ok().and_then(Result::ok);
    let readable = value.filter(|value| check_depth(value, MAX_READ_DEPTH).is_ok());
    readable.unwrap_or_else(WoopsaValue::null)
}

/// Keep a sampled value for publishing if it changed.
fn remember(shared: &Shared, target: &SampledProperty, value: WoopsaValue) {
    let mut inner = shared.lock();
    let Some(channel) = inner.channels.get_mut(&target.channel_id) else {
        return;
    };
    let Some(subscription) = channel.subscriptions.get_mut(&target.subscription_id) else {
        return;
    };
    let last = &subscription.last_value.value;
    if last.as_text() == value.as_text() && last.value_type() == value.value_type() {
        return;
    }
    let Some(value) = shared.keep(value, &channel.memory) else {
        // `last_value` stays, so the change is noticed again later.
        channel.lose();
        return;
    };
    subscription.last_value = Arc::clone(&value);
    if subscription.last_published_only {
        subscription.pending.clear();
    } else if subscription.pending.len() >= channel.capacity {
        // It would not fit into the queue either; do not collect it until then.
        subscription.pending.pop_front();
        subscription.pending.push_back(value);
        channel.lose();
        return;
    }
    subscription.pending.push_back(value);
}

/// Move the pending values of one subscription into the channel queue,
/// respecting its capacity, and wake the clients waiting for them.
fn publish_pending(inner: &mut Inner, channel_id: i64, subscription_id: i64) {
    let Some(channel) = inner.channels.get_mut(&channel_id) else {
        return;
    };
    let Some(subscription) = channel.subscriptions.get_mut(&subscription_id) else {
        return;
    };
    let values = std::mem::take(&mut subscription.pending);
    if values.is_empty() {
        return;
    }
    if subscription.last_published_only {
        // only the last value matters: replace what was not acknowledged yet
        channel
            .queue
            .retain(|n| n.subscription_id != subscription_id);
    }
    for value in values {
        channel.enqueue(subscription_id, value);
    }
    channel.wakeup.notify_waiters();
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
        "The subscription channel {channel_id} does not exist"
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
        let channel = service.create_channel(10).unwrap();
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
        let channel = service.create_channel(10).unwrap();
        let sub = service
            .register(
                channel,
                "/Device/Count",
                Duration::from_millis(10),
                Duration::from_millis(10),
            )
            .unwrap();
        assert_eq!(sub, 1);

        let batch = service.poll_notifications(channel, 0).unwrap();
        let arr = batch.as_array().unwrap();
        assert_eq!(arr.len(), 1);
        assert_eq!(arr[0]["Value"]["Value"], 42);
        assert_eq!(arr[0]["SubscriptionId"], 1);
        let first_id = arr[0]["Id"].as_i64().unwrap();
        assert!((MIN_NOTIFICATION_ID..=MAX_NOTIFICATION_ID).contains(&first_id));

        *counter.lock().unwrap() = 43;
        tokio::time::sleep(Duration::from_millis(150)).await;
        let batch = service.poll_notifications(channel, first_id).unwrap();
        let arr = batch.as_array().unwrap();
        assert_eq!(arr.len(), 1);
        assert_eq!(arr[0]["Value"]["Value"], 43);
        assert!(arr[0]["Id"].as_i64().unwrap() > first_id);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn overflow_reports_loss_then_recovers() {
        let (counter, root) = counter_tree();
        let (service, _obj) = build(resolver_for(&root), test_config());
        let channel = service.create_channel(2).unwrap();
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

        let err = service.poll_notifications(channel, 1).unwrap_err();
        assert!(matches!(err, WoopsaError::NotificationsLost(_)));

        // Acknowledge with 0 and receive whatever is left.
        let batch = service.poll_notifications(channel, 0).unwrap();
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

    #[tokio::test]
    async fn busy_channels_do_not_affect_a_quiet_one() {
        let (counter, root) = counter_tree();
        let (service, _obj) = build(resolver_for(&root), test_config());
        let interval = Duration::from_millis(5);
        let quiet = service.create_channel(10).unwrap();
        let busy = service.create_channel(10).unwrap();
        for channel in [quiet, busy] {
            service
                .register(channel, "/Device/Count", interval, interval)
                .unwrap();
        }
        let first = service.poll_notifications(quiet, 0).unwrap();
        let last = first[0]["Id"].as_i64().unwrap();
        // days of traffic on the other channel
        {
            let mut inner = service.shared.lock();
            let busy = inner.channels.get_mut(&busy).unwrap();
            busy.next_notification_id = MAX_NOTIFICATION_ID / 2 + 100;
        }
        *counter.lock().unwrap() = 1;
        let batch = service.wait_notification(quiet, last).await.unwrap();
        assert_eq!(batch[0]["Value"]["Value"], 1);
        assert_eq!(batch[0]["Id"], last + 1);
    }

    fn text_tree(text: &str) -> Arc<dyn WoopsaNode> {
        let mut root = WoopsaObject::root();
        root.add_property_const("Text", text.into());
        Arc::new(root)
    }

    #[tokio::test]
    async fn responses_are_limited_by_their_size_as_json() {
        // control characters grow sixfold
        let root = text_tree(&"\u{1}".repeat(1024 * 1024));
        let (service, _obj) = build(resolver_for(&root), test_config());
        let channel = service.create_channel(100).unwrap();
        let hour = Duration::from_secs(3600);
        for _ in 0..8 {
            service.register(channel, "/Text", hour, hour).unwrap();
        }
        let mut last = 0;
        let mut received = 0;
        while received < 8 {
            let batch = service.poll_notifications(channel, last).unwrap();
            assert!(batch.to_string().len() <= MAX_GROUPED_BYTES);
            received += batch.as_array().unwrap().len();
            last = batch.as_array().unwrap().last().unwrap()["Id"]
                .as_i64()
                .unwrap();
        }
    }

    #[tokio::test]
    async fn one_channel_cannot_use_up_the_memory_of_the_others() {
        let root = text_tree(&"x".repeat(1000));
        let config = SubscriptionConfig {
            max_memory: 100_000,
            max_channel_memory: 20_000,
            ..test_config()
        };
        let (service, _obj) = build(resolver_for(&root), config);
        let hour = Duration::from_secs(3600);
        let greedy = service.create_channel(1000).unwrap();
        while service.register(greedy, "/Text", hour, hour).is_ok() {}
        let other = service.create_channel(10).unwrap();
        service.register(other, "/Text", hour, hour).unwrap();
        let batch = service.poll_notifications(other, 0).unwrap();
        assert_eq!(batch.as_array().unwrap().len(), 1);
        // everything is given back
        service.shared.lock().channels.clear();
        assert_eq!(service.shared.memory.used.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn the_number_of_subscriptions_is_limited() {
        let config = SubscriptionConfig {
            max_subscriptions: 3,
            ..test_config()
        };
        let (service, _obj) = build(resolver_for(&text_tree("")), config);
        let hour = Duration::from_secs(3600);
        for expected in [true, true, true, false] {
            let channel = service.create_channel(10).unwrap();
            let result = service.register(channel, "/Text", hour, hour);
            assert_eq!(result.is_ok(), expected, "{result:?}");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn an_endless_wait_does_not_panic_and_keeps_its_channel() {
        let (counter, root) = counter_tree();
        let config = SubscriptionConfig {
            wait_notification_timeout: Duration::MAX,
            channel_lifetime: Duration::ZERO,
            ..test_config()
        };
        let (service, _obj) = build(resolver_for(&root), config);
        let channel = service.create_channel(10).unwrap();
        let waiting = {
            let service = Arc::clone(&service);
            tokio::spawn(async move { service.wait_notification(channel, 0).await })
        };
        tokio::time::sleep(Duration::from_secs(3600)).await;
        assert!(!waiting.is_finished());
        service.sweep_expired_channels();
        *counter.lock().unwrap() = 5;
        let hour = Duration::from_secs(3600);
        service
            .register(channel, "/Device/Count", hour, hour)
            .unwrap();
        let batch = waiting.await.unwrap().unwrap();
        assert_eq!(batch[0]["Value"]["Value"], 5);
        service.sweep_expired_channels();
        assert!(service.poll_notifications(channel, 0).is_err());
    }

    #[test]
    fn invalid_channel_is_reported() {
        let (_c, root) = counter_tree();
        let (service, _obj) = build(resolver_for(&root), test_config());
        let err = service.poll_notifications(999, 0).unwrap_err();
        assert!(matches!(err, WoopsaError::InvalidSubscriptionChannel(_)));
    }

    #[test]
    fn unregister_reports_missing() {
        let (_c, root) = counter_tree();
        let (service, _obj) = build(resolver_for(&root), test_config());
        let channel = service.create_channel(5).unwrap();
        assert!(!service.unregister(channel, 7).unwrap());
        let err = service.unregister(99, 1).unwrap_err();
        assert!(matches!(err, WoopsaError::InvalidSubscriptionChannel(_)));
    }
}
