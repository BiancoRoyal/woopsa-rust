//! Subscriptions survive broken connections and server restarts.

use std::net::SocketAddr;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::Value;
use tokio::net::{TcpListener, TcpStream};
use woopsa::WoopsaError;
use woopsa::client::{SubscriptionChannel, WoopsaClient};
use woopsa::object::WoopsaObject;
use woopsa::server::{SubscriptionConfig, build_router};
use woopsa::value::WoopsaValueType;

const FAST: Duration = Duration::from_millis(10);

/// A server that can be killed like a crashed process.
struct Server {
    runtime: Option<tokio::runtime::Runtime>,
    address: SocketAddr,
    a: Arc<AtomicI64>,
    /// The different values of `A` that were read.
    read: Arc<Mutex<Vec<i64>>>,
}

impl Server {
    /// Publishes `A` (settable), and `B`, which is always `A` + 1000.
    fn start(address: &str, a: i64, with_b: bool) -> Self {
        let a = Arc::new(AtomicI64::new(a));
        let read = Arc::new(Mutex::new(Vec::new()));
        let mut root = WoopsaObject::root();
        let mut add = |name: &str, offset: i64| {
            let value = Arc::clone(&a);
            let read = Arc::clone(&read);
            root.add_property_readonly(
                name,
                WoopsaValueType::Integer,
                Box::new(move || {
                    let value = value.load(Ordering::SeqCst);
                    let mut read = read.lock().unwrap();
                    if read.last() != Some(&value) {
                        read.push(value);
                    }
                    (value + offset).into()
                }),
            );
        };
        add("A", 0);
        if with_b {
            add("B", 1000);
        }
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let listener = retry(|| std::net::TcpListener::bind(address));
        listener.set_nonblocking(true).unwrap();
        let address = listener.local_addr().unwrap();
        runtime.spawn(async move {
            let (_state, router) = build_router(root, SubscriptionConfig::default(), true, true);
            let listener = TcpListener::from_std(listener).unwrap();
            woopsa::server::serve_http(listener, router).await.unwrap();
        });
        Server {
            runtime: Some(runtime),
            address,
            a,
            read,
        }
    }

    fn client(&self) -> WoopsaClient {
        WoopsaClient::new(format!("http://{}/woopsa", self.address)).unwrap()
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let runtime = self.runtime.take().unwrap();
        // Waits, or the server may still answer for a moment. On a thread of its
        // own, because the tests run inside of a runtime.
        let ended = std::thread::spawn(move || runtime.shutdown_timeout(Duration::from_secs(5)));
        ended.join().unwrap();
    }
}

/// The port of a killed server may take a moment to become free.
fn retry<T>(mut action: impl FnMut() -> std::io::Result<T>) -> T {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        match action() {
            Ok(value) => return value,
            Err(e) if Instant::now() > deadline => panic!("{e}"),
            Err(_) => std::thread::sleep(Duration::from_millis(20)),
        }
    }
}

async fn channel(client: &WoopsaClient) -> SubscriptionChannel {
    SubscriptionChannel::create(client, 1000).await.unwrap()
}

fn values(batch: &[Value]) -> Vec<i64> {
    batch
        .iter()
        .map(|n| n["Value"]["Value"].as_i64().unwrap())
        .collect()
}

/// Waits until `last` arrives and returns all values up to it.
async fn receive_until(channel: &mut SubscriptionChannel, last: i64) -> Vec<i64> {
    let mut received = Vec::new();
    let receive = async {
        while received.last() != Some(&last) {
            received.extend(values(&channel.wait_notifications().await.unwrap()));
        }
    };
    if tokio::time::timeout(Duration::from_secs(20), receive)
        .await
        .is_err()
    {
        panic!("{last} did not arrive: {received:?}");
    }
    received
}

#[tokio::test(flavor = "multi_thread")]
async fn a_restarted_server_is_reported_and_resumed() {
    let server = Server::start("127.0.0.1:0", 7, true);
    let mut channel = channel(&server.client()).await;
    let a = channel.register("/A", FAST, FAST).await.unwrap();
    let b = channel.register("/B", FAST, FAST).await.unwrap();
    let mut first = Vec::new();
    while first.len() < 2 {
        first.extend(channel.wait_notifications().await.unwrap());
    }

    let address = server.address.to_string();
    drop(server);
    let restart = tokio::task::spawn_blocking(move || {
        std::thread::sleep(Duration::from_millis(500));
        Server::start(&address, 50, true)
    });
    let loss = channel.wait_notifications().await;
    assert!(
        matches!(loss, Err(WoopsaError::NotificationsLost(_))),
        "{loss:?}"
    );
    let server = restart.await.unwrap();

    let mut current = Vec::new();
    while current.len() < 2 {
        current.extend(channel.wait_notifications().await.unwrap());
    }
    // The ids of `register` stay valid.
    for notification in &current {
        let expected = if notification["SubscriptionId"] == a {
            50
        } else {
            1050
        };
        assert_eq!(notification["Value"]["Value"], expected, "{current:?}");
    }
    assert!(current.iter().any(|n| n["SubscriptionId"] == b));

    assert!(channel.unregister(b).await.unwrap());
    for value in 51..=60 {
        server.a.store(value, Ordering::SeqCst);
        assert_eq!(
            receive_until(&mut channel, value).await.last(),
            Some(&value)
        );
    }
}

/// Channel numbers must not be handed out again after a restart, or clients
/// would receive the notifications of each other.
#[tokio::test(flavor = "multi_thread")]
async fn clients_keep_their_own_channel_after_a_restart() {
    let server = Server::start("127.0.0.1:0", 1, true);
    let mut channels = Vec::new();
    for path in ["/A", "/B", "/A", "/B"] {
        let mut channel = channel(&server.client()).await;
        channel.register(path, FAST, FAST).await.unwrap();
        channels.push((path, channel));
    }
    let address = server.address.to_string();
    drop(server);
    let _server = tokio::task::spawn_blocking(move || Server::start(&address, 2, true))
        .await
        .unwrap();

    // The last client returns first, so counted ids would give it the number
    // that the first client still uses.
    for (path, channel) in channels.iter_mut().rev() {
        let loss = channel.wait_notifications().await;
        assert!(
            matches!(loss, Err(WoopsaError::NotificationsLost(_))),
            "{loss:?}"
        );
        let expected = if *path == "/A" { 2 } else { 1002 };
        assert_eq!(receive_until(channel, expected).await, [expected]);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_property_that_disappeared_is_named_and_the_others_continue() {
    let server = Server::start("127.0.0.1:0", 1, true);
    let mut channel = channel(&server.client()).await;
    channel.register("/B", FAST, FAST).await.unwrap();
    channel.register("/A", FAST, FAST).await.unwrap();
    let address = server.address.to_string();
    drop(server);
    let _server = tokio::task::spawn_blocking(move || Server::start(&address, 2, false))
        .await
        .unwrap();
    let loss = channel.wait_notifications().await.unwrap_err().to_string();
    assert!(
        loss.contains("subscription 1 to /B is interrupted"),
        "{loss}"
    );
    assert_eq!(receive_until(&mut channel, 2).await, [2]);
}

/// Forwards to `target`; `cut` breaks all current connections.
struct Proxy {
    address: SocketAddr,
    connections: Arc<Mutex<Vec<tokio::task::AbortHandle>>>,
}

impl Proxy {
    async fn start(target: SocketAddr) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let connections = Arc::new(Mutex::new(Vec::new()));
        let accepted = Arc::clone(&connections);
        tokio::spawn(async move {
            while let Ok((mut inbound, _)) = listener.accept().await {
                let task = tokio::spawn(async move {
                    let mut outbound = TcpStream::connect(target).await.unwrap();
                    let _ = tokio::io::copy_bidirectional(&mut inbound, &mut outbound).await;
                });
                accepted.lock().unwrap().push(task.abort_handle());
            }
        });
        Proxy {
            address,
            connections,
        }
    }

    fn cut(&self) {
        for connection in self.connections.lock().unwrap().drain(..) {
            connection.abort();
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn nothing_is_lost_or_repeated_when_connections_break() {
    let server = Server::start("127.0.0.1:0", 0, false);
    let proxy = Proxy::start(server.address).await;
    let client = WoopsaClient::new(format!("http://{}/woopsa", proxy.address)).unwrap();
    let mut channel = channel(&client).await;
    channel.register("/A", FAST, FAST).await.unwrap();

    let a = Arc::clone(&server.a);
    let changes = tokio::spawn(async move {
        for value in 1..=100 {
            tokio::time::sleep(Duration::from_millis(40)).await;
            a.store(value, Ordering::SeqCst);
            if value % 7 == 0 {
                proxy.cut();
            }
        }
    });
    let received = receive_until(&mut channel, 100).await;
    changes.await.unwrap();
    assert_eq!(received, *server.read.lock().unwrap());
    assert!(received.len() > 50, "{received:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn an_unreachable_server_is_reported_and_can_be_retried() {
    let server = Server::start("127.0.0.1:0", 1, false);
    let mut channel = channel(&server.client())
        .await
        .with_reconnect_timeout(Duration::from_secs(1));
    channel.register("/A", FAST, FAST).await.unwrap();
    let address = server.address.to_string();
    drop(server);

    let started = Instant::now();
    let error = channel.wait_notifications().await;
    assert!(
        matches!(error, Err(WoopsaError::Connection(_))),
        "{error:?}"
    );
    let elapsed = started.elapsed();
    assert!(elapsed < Duration::from_secs(8), "{elapsed:?}");

    let _server = tokio::task::spawn_blocking(move || Server::start(&address, 9, false))
        .await
        .unwrap();
    let loss = channel.wait_notifications().await;
    assert!(
        matches!(loss, Err(WoopsaError::NotificationsLost(_))),
        "{loss:?}"
    );
    assert_eq!(receive_until(&mut channel, 9).await, [9]);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_ended_subscription_is_silent() {
    let server = Server::start("127.0.0.1:0", 1, true);
    let mut channel = channel(&server.client()).await;
    let a = channel.register("/A", FAST, FAST).await.unwrap();
    channel.register("/B", FAST, FAST).await.unwrap();
    assert!(channel.unregister(a).await.unwrap());
    assert!(!channel.unregister(a).await.unwrap());
    server.a.store(2, Ordering::SeqCst);
    let received = receive_until(&mut channel, 1002).await;
    assert!(received.iter().all(|value| *value > 1000), "{received:?}");
}
