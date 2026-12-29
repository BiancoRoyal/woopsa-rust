//! Robustness of the SubscriptionService over real HTTP (feature `server`):
//! resource cleanup, acknowledgement semantics and hostile client input.

#![cfg(feature = "server")]

use std::sync::Arc;
use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use woopsa::WoopsaError;
use woopsa::object::WoopsaObject;
use woopsa::server::{SubscriptionConfig, WoopsaServerState, build_router};
use woopsa::value::WoopsaValueType;

const SERVICE: &str = "SubscriptionService";

struct Server {
    base: String,
    http: reqwest::Client,
    state: Arc<WoopsaServerState>,
    /// Number of times the `Device/Ticker` getter ran.
    reads: Arc<AtomicUsize>,
    /// Value behind `Device/Level`.
    level: Arc<AtomicI64>,
}

async fn spawn(config: SubscriptionConfig) -> Server {
    let reads = Arc::new(AtomicUsize::new(0));
    let level = Arc::new(AtomicI64::new(0));
    let mut device = WoopsaObject::new("Device");
    // changes on every read, i.e. every sample is a notification
    let r = Arc::clone(&reads);
    device.add_property_readonly(
        "Ticker",
        WoopsaValueType::Integer,
        Box::new(move || (r.fetch_add(1, Ordering::SeqCst) as i64).into()),
    );
    let l = Arc::clone(&level);
    device.add_property_readonly(
        "Level",
        WoopsaValueType::Integer,
        Box::new(move || l.load(Ordering::SeqCst).into()),
    );
    device.add_property_readonly(
        "Broken",
        WoopsaValueType::Integer,
        Box::new(|| panic!("user getter panics")),
    );
    let mut root = WoopsaObject::root();
    root.add_item(Arc::new(device));

    let (state, router) = build_router(root, config, true, true);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = woopsa::server::serve_http(listener, router).await;
    });
    Server {
        base: format!("http://{addr}/woopsa"),
        http: reqwest::Client::new(),
        state,
        reads,
        level,
    }
}

fn fast() -> SubscriptionConfig {
    {
        let mut config = SubscriptionConfig::default();
        config.wait_notification_timeout = Duration::from_millis(300);
        config
    }
}

impl Server {
    async fn invoke(&self, path: &str, form: &[(&str, String)]) -> (u16, Value) {
        let response = self
            .http
            .post(format!("{}/invoke/{path}", self.base))
            .form(form)
            .send()
            .await
            .expect("server must answer, not drop the connection");
        (response.status().as_u16(), response.json().await.unwrap())
    }

    async fn channel(&self, size: i64) -> i64 {
        let form = [("NotificationQueueSize", size.to_string())];
        let (_, body) = self
            .invoke(&format!("{SERVICE}/CreateSubscriptionChannel"), &form)
            .await;
        body["Value"].as_i64().unwrap()
    }

    async fn register(&self, ch: i64, link: &str, monitor: &str, publish: &str) -> (u16, Value) {
        self.invoke(
            &format!("{SERVICE}/RegisterSubscription"),
            &[
                ("SubscriptionChannel", ch.to_string()),
                ("PropertyLink", link.to_string()),
                ("MonitorInterval", monitor.to_string()),
                ("PublishInterval", publish.to_string()),
            ],
        )
        .await
    }

    async fn unregister(&self, ch: i64, subscription: i64) -> (u16, Value) {
        self.invoke(
            &format!("{SERVICE}/UnregisterSubscription"),
            &[
                ("SubscriptionChannel", ch.to_string()),
                ("SubscriptionId", subscription.to_string()),
            ],
        )
        .await
    }

    async fn wait(&self, ch: i64, last: i64) -> (u16, Value) {
        self.invoke(
            &format!("{SERVICE}/WaitNotification"),
            &[
                ("SubscriptionChannel", ch.to_string()),
                ("LastNotificationId", last.to_string()),
            ],
        )
        .await
    }

    /// Asserts that `Ticker` is no longer sampled.
    async fn assert_sampling_stopped(&self) {
        tokio::time::sleep(Duration::from_millis(50)).await;
        let before = self.reads.load(Ordering::SeqCst);
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(self.reads.load(Ordering::SeqCst), before, "still sampling");
    }
}

fn ids(body: &Value) -> Vec<i64> {
    let batch = body["Value"].as_array().expect("notification array");
    batch.iter().map(|n| n["Id"].as_i64().unwrap()).collect()
}

fn values(body: &Value) -> Vec<i64> {
    let batch = body["Value"].as_array().expect("notification array");
    batch
        .iter()
        .map(|n| n["Value"]["Value"].as_i64().unwrap())
        .collect()
}

#[tokio::test]
async fn unregister_stops_sampling_and_discards_pending() {
    let server = spawn(fast()).await;
    let ch = server.channel(1000).await;
    let (_, sub) = server.register(ch, "Device/Ticker", "0.005", "0.005").await;
    tokio::time::sleep(Duration::from_millis(60)).await;
    let (status, body) = server.unregister(ch, sub["Value"].as_i64().unwrap()).await;
    assert_eq!((status, &body["Value"]), (200, &json!(true)));

    server.assert_sampling_stopped().await;
    let (_, body) = server.wait(ch, 0).await;
    assert!(
        ids(&body).is_empty(),
        "notifications of a removed subscription"
    );
}

#[tokio::test]
async fn idle_channel_expires_even_while_values_change() {
    let server = spawn({
        let mut config = fast();
        config.channel_lifetime = Duration::from_millis(200);
        config.channel_lifetime_check_interval = Duration::from_millis(30);
        config
    })
    .await;
    let ch = server.channel(1000).await;
    server.register(ch, "Device/Ticker", "0.005", "0.005").await;
    tokio::time::sleep(Duration::from_millis(400)).await;

    server.assert_sampling_stopped().await;
    let (_, body) = server.wait(ch, 0).await;
    assert_eq!(body["Type"], "WoopsaInvalidSubscriptionChannelException");
}

#[tokio::test]
async fn unacknowledged_notifications_are_delivered_again() {
    let server = spawn(fast()).await;
    let ch = server.channel(10).await;
    server.register(ch, "Device/Level", "0.01", "0.01").await;

    let (_, first) = server.wait(ch, 0).await;
    let (_, again) = server.wait(ch, 0).await;
    assert_eq!(ids(&first).len(), 1);
    assert_eq!(first, again, "response may have been lost: deliver again");

    let (_, acked) = server.wait(ch, ids(&first)[0]).await;
    assert!(ids(&acked).is_empty(), "acknowledged must not come back");
}

#[tokio::test]
async fn loss_is_reported_until_acknowledged_with_zero() {
    let server = spawn(fast()).await;
    let ch = server.channel(1).await;
    for _ in 0..3 {
        server.register(ch, "Device/Level", "0.01", "0.01").await;
    }
    for _ in 0..2 {
        let (status, body) = server.wait(ch, 1).await;
        assert_eq!(status, 500);
        assert_eq!(body["Type"], "WoopsaNotificationsLostException");
    }
    let (status, body) = server.wait(ch, 0).await;
    assert_eq!((status, ids(&body).len()), (200, 1));
    let (status, _) = server.wait(ch, ids(&body)[0]).await;
    assert_eq!(status, 200, "acknowledged loss must not be reported again");
}

#[tokio::test]
async fn hostile_intervals_are_answered() {
    let server = spawn(fast()).await;
    let ch = server.channel(10).await;
    for bad in ["inf", "-inf", "NaN", "-1"] {
        for (monitor, publish) in [(bad, "1"), ("1", bad)] {
            let (status, body) = server.register(ch, "Device/Level", monitor, publish).await;
            assert_eq!(status, 400, "{monitor}/{publish}: {body}");
        }
    }
    // absurdly long but finite: accepted, effectively "never"
    let (status, _) = server.register(ch, "Device/Level", "1e300", "1e300").await;
    assert_eq!(status, 200);
    let (status, _) = server.wait(ch, i64::MIN).await;
    assert_eq!(status, 200);
    let (status, _) = server.wait(ch, i64::MAX).await;
    assert_eq!(status, 200);
}

#[tokio::test]
async fn publish_interval_spaces_notifications() {
    let server = spawn(fast()).await;
    let ch = server.channel(1000).await;
    server.register(ch, "Device/Ticker", "0.01", "0.6").await;
    let (_, first) = server.wait(ch, 0).await;
    assert_eq!(values(&first).len(), 1, "initial value is immediate");

    let (_, early) = server.wait(ch, ids(&first)[0]).await;
    assert!(ids(&early).is_empty(), "published before the interval");

    tokio::time::sleep(Duration::from_millis(500)).await;
    let (_, batch) = server.wait(ch, ids(&first)[0]).await;
    assert!(
        values(&batch).len() > 1,
        "samples are grouped, none dropped"
    );
}

#[tokio::test]
async fn last_published_only_keeps_a_single_pending_value() {
    let server = spawn(fast()).await;
    let ch = server.channel(2).await;
    server.register(ch, "Device/Level", "0", "0.01").await;
    for level in 1..=8 {
        server.level.store(level, Ordering::SeqCst);
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    // last id != 0: would surface a (spurious) loss
    let (status, body) = server.wait(ch, 1).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(values(&body), [8]);
}

#[tokio::test]
async fn panicking_getter_does_not_take_the_service_down() {
    let server = spawn(fast()).await;
    let ch = server.channel(10).await;
    let _ = server
        .http
        .post(format!(
            "{}/invoke/{SERVICE}/RegisterSubscription",
            server.base
        ))
        .form(&[
            ("SubscriptionChannel", ch.to_string().as_str()),
            ("PropertyLink", "Device/Broken"),
            ("MonitorInterval", "0.01"),
            ("PublishInterval", "0.01"),
        ])
        .send()
        .await;
    let (status, _) = server.register(ch, "Device/Level", "0.01", "0.01").await;
    assert_eq!(status, 200);
    let (status, body) = server.wait(ch, 0).await;
    // One of them tells that there is no value.
    assert_eq!((status, ids(&body).len()), (200, 2));
}

/// Single-threaded runtime: a blocking wait on the worker stalls everything.
#[tokio::test(flavor = "current_thread")]
async fn embedded_wait_does_not_block_other_requests() {
    let server = spawn({
        let mut config = SubscriptionConfig::default();
        config.wait_notification_timeout = Duration::from_secs(2);
        config
    })
    .await;
    let ch = server.channel(10).await;
    let requests = json!([{"Id": 1, "Verb": "invoke",
        "Path": format!("{SERVICE}/WaitNotification"),
        "Arguments": {"SubscriptionChannel": ch, "LastNotificationId": 0}}]);
    let form = [("Requests", requests.to_string())];

    let started = Instant::now();
    let other = async {
        tokio::time::sleep(Duration::from_millis(100)).await;
        let url = format!("{}/read/Device/Level", server.base);
        server.http.get(url).send().await.unwrap();
        started.elapsed()
    };
    let (wait, read_after) = tokio::join!(server.invoke("MultiRequest", &form), other);
    assert_eq!(wait.0, 200);
    assert!(read_after < Duration::from_secs(1), "took {read_after:?}");
}

#[test]
fn registering_outside_a_runtime_is_an_error() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let server = runtime.block_on(spawn(fast()));
    let service = &server.state.subscription;
    let ch = service.create_channel(5).unwrap();
    let interval = Duration::from_millis(10);
    let result = service.register(ch, "Device/Level", interval, interval);
    assert!(matches!(result, Err(WoopsaError::Other(_))));
    // … and leaves the service usable
    assert!(service.poll_notifications(ch, 0).is_ok());
}
