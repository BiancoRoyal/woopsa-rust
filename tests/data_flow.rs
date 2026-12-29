//! Proof that real data flows: what one side sends is exactly what the other
//! side holds, for every value type and under disturbed connections
//! (features `server` and `client`).

#![cfg(all(feature = "server", feature = "client"))]

use std::collections::HashMap;
use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

use woopsa::client::{SubscriptionChannel, WoopsaClient};
use woopsa::node::ArgumentInfo;
use woopsa::object::WoopsaObject;
use woopsa::server::{SubscriptionConfig, build_router};
use woopsa::value::{WoopsaValue, WoopsaValueType};

const TYPES: [WoopsaValueType; 9] = [
    WoopsaValueType::Logical,
    WoopsaValueType::Integer,
    WoopsaValueType::Real,
    WoopsaValueType::DateTime,
    WoopsaValueType::TimeSpan,
    WoopsaValueType::Text,
    WoopsaValueType::WoopsaLink,
    WoopsaValueType::JsonData,
    WoopsaValueType::ResourceUrl,
];

type Store = Arc<Mutex<HashMap<&'static str, WoopsaValue>>>;

/// Server with one writable property and one echo method per value type, plus
/// a `Ticker` that yields 0, 1, 2, … on successive samples.
async fn spawn() -> (std::net::SocketAddr, Store) {
    let store: Store = Arc::default();
    let mut device = WoopsaObject::new("Device");
    for kind in TYPES {
        let (reader, writer) = (Arc::clone(&store), Arc::clone(&store));
        device.add_property(
            kind.as_str(),
            kind,
            Box::new(move || {
                let store = reader.lock().unwrap();
                store.get(kind.as_str()).cloned().unwrap_or_default_of(kind)
            }),
            Box::new(move |v| {
                writer.lock().unwrap().insert(kind.as_str(), v.clone());
                Ok(v)
            }),
        );
        device.add_method(
            format!("Echo{kind}"),
            kind,
            vec![ArgumentInfo {
                name: "value".into(),
                value_type: kind,
            }],
            Arc::new(|args| Ok(args["value"].clone())),
        );
    }
    let next = AtomicI64::new(0);
    device.add_property_readonly(
        "Ticker",
        WoopsaValueType::Integer,
        Box::new(move || next.fetch_add(1, Ordering::SeqCst).into()),
    );
    let mut root = WoopsaObject::root();
    root.add_item(Arc::new(device));

    let config = SubscriptionConfig {
        wait_notification_timeout: Duration::from_millis(500),
        ..SubscriptionConfig::default()
    };
    let (_, router) = build_router(root, config, true, true);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = woopsa::server::serve_http(listener, router).await;
    });
    (addr, store)
}

trait OrDefault {
    fn unwrap_or_default_of(self, kind: WoopsaValueType) -> WoopsaValue;
}
impl OrDefault for Option<WoopsaValue> {
    fn unwrap_or_default_of(self, kind: WoopsaValueType) -> WoopsaValue {
        self.unwrap_or_else(|| WoopsaValue::new_unchecked("0", kind))
    }
}

/// Payloads per type, including the ones most likely to be mangled by form
/// encoding, JSON escaping or number formatting.
fn samples(kind: WoopsaValueType) -> Vec<String> {
    let texts: &[&str] = match kind {
        WoopsaValueType::Logical => &["true", "false"],
        WoopsaValueType::Integer => &["0", "-1", "9223372036854775807", "-9223372036854775808"],
        WoopsaValueType::Real => &["0.1", "-24.25", "1.7976931348623157e308", "5e-324"],
        WoopsaValueType::DateTime => &["2026-12-28T21:12:23.505788Z", "1969-07-20T20:17:40Z"],
        WoopsaValueType::TimeSpan => &["0.001", "-5.5", "259200"],
        WoopsaValueType::Text => &[
            "",
            " Zürich & Genève = 100% + 1 ",
            "\"quoted\" \\back\\slash/ {\"a\":1}",
            "line\r\nbreak\ttab \u{0001}",
            "日本語 🌦️ #?;",
        ],
        WoopsaValueType::WoopsaLink => &["http://host:8080/woopsa#Device/Text", "Device/Text"],
        WoopsaValueType::JsonData => &[r#"{"b":[1,2.5,null,true],"a":{"ü":"\"&=+%"}}"#, "[]"],
        WoopsaValueType::ResourceUrl => &["https://example.org/a%20b?x=1&y=ä#f"],
        WoopsaValueType::Null => &[],
    };
    let mut texts: Vec<String> = texts.iter().map(ToString::to_string).collect();
    if kind == WoopsaValueType::Text {
        texts.push("ä0".repeat(100_000));
    }
    texts
}

/// Same information: numbers by value, everything else by exact text.
fn assert_same(kind: WoopsaValueType, sent: &str, got: &str, step: &str) {
    let same = match kind {
        WoopsaValueType::Real | WoopsaValueType::TimeSpan => {
            sent.parse::<f64>().unwrap().to_bits() == got.parse::<f64>().unwrap().to_bits()
        }
        _ => sent == got,
    };
    let head = |s: &str| s.chars().take(80).collect::<String>();
    assert!(same, "{kind} {step}: {:?} != {:?}", head(sent), head(got));
}

#[tokio::test]
async fn every_type_arrives_unchanged_in_both_directions() {
    let (addr, store) = spawn().await;
    let base = format!("http://{addr}/woopsa");
    let client = WoopsaClient::new(&base).unwrap();

    for kind in TYPES {
        let path = format!("Device/{kind}");
        for sent in samples(kind) {
            let value = WoopsaValue::new_unchecked(sent.as_str(), kind);
            // client → server: compare with what the application received
            let echoed = client.write(&path, &value).await.unwrap();
            let held = store.lock().unwrap()[kind.as_str()].clone();
            assert_eq!(held.value_type(), kind);
            assert_same(kind, &sent, held.as_text(), "held by the server");
            assert_same(kind, &sent, echoed.as_text(), "write response");

            // server → client, typed and as raw wire JSON
            let read = client.read(&path).await.unwrap();
            assert_eq!(read.value_type(), kind);
            assert_same(kind, &sent, read.as_text(), "read");
            let raw = reqwest::get(format!("{base}/read/{path}")).await.unwrap();
            let raw: Value = raw.json().await.unwrap();
            assert_eq!(raw["Type"], kind.as_str());
            assert_eq!(raw["Value"].is_string(), kind.is_quoted_on_wire(), "{raw}");

            // method argument and return value
            let args = HashMap::from([("value".to_string(), value)]);
            let returned = client.invoke(&format!("Device/Echo{kind}"), &args).await;
            assert_same(kind, &sent, returned.unwrap().as_text(), "invoke");

            // batched write and read
            let wire = if kind.is_quoted_on_wire() {
                json!(sent)
            } else {
                serde_json::from_str(&sent).unwrap()
            };
            let batch = json!([
                {"Id": 1, "Verb": "write", "Path": path, "Value": wire},
                {"Id": 2, "Verb": "read", "Path": path},
            ]);
            let results = client.multi_request(batch).await.unwrap();
            assert_eq!(results[1]["Result"]["Value"], wire, "{kind} batched");
        }
    }
}

/// TCP proxy that forwards requests but cuts every third connection after the
/// server has answered, before the client gets the response.
async fn lossy_proxy(upstream: std::net::SocketAddr, dropped: Arc<AtomicUsize>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        for n in 1..=usize::MAX {
            let (mut downstream, _) = listener.accept().await.unwrap();
            let dropped = Arc::clone(&dropped);
            tokio::spawn(async move {
                let mut server = TcpStream::connect(upstream).await.unwrap();
                if n % 3 != 0 {
                    let _ = tokio::io::copy_bidirectional(&mut downstream, &mut server).await;
                    return;
                }
                let mut buffer = vec![0; 64 * 1024];
                let read = downstream.read(&mut buffer).await.unwrap_or(0);
                server.write_all(&buffer[..read]).await.unwrap();
                let _ = server.read(&mut buffer).await;
                dropped.fetch_add(1, Ordering::SeqCst);
            });
        }
    });
    format!("http://{addr}/woopsa")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn notification_stream_is_complete_and_ordered_despite_lost_responses() {
    const WANTED: usize = 400;
    let (addr, _) = spawn().await;
    let dropped = Arc::new(AtomicUsize::new(0));
    let proxy = lossy_proxy(addr, Arc::clone(&dropped)).await;
    // one connection per request, so that the proxy can cut single responses
    let http = reqwest::Client::builder()
        .pool_max_idle_per_host(0)
        .build()
        .unwrap();
    let call = async |base: &str, method: &str, form: &[(&str, String)]| {
        let url = format!("{base}/invoke/SubscriptionService/{method}");
        let response = http.post(url).form(form).send().await.ok()?;
        assert!(response.status().is_success(), "{method}");
        Some(response.json::<Value>().await.ok()?["Value"].clone())
    };

    let direct = format!("http://{addr}/woopsa");
    let size = [("NotificationQueueSize", "100000".to_string())];
    let channel = call(&direct, "CreateSubscriptionChannel", &size).await;
    let channel = channel.unwrap().to_string();
    let form = [
        ("SubscriptionChannel", channel.clone()),
        ("PropertyLink", "Device/Ticker".to_string()),
        ("MonitorInterval", "0.005".to_string()),
        ("PublishInterval", "0.02".to_string()),
    ];
    call(&direct, "RegisterSubscription", &form).await.unwrap();

    let (mut received, mut last) = (Vec::new(), 0);
    while received.len() < WANTED {
        let form = [
            ("SubscriptionChannel", channel.clone()),
            ("LastNotificationId", last.to_string()),
        ];
        // a lost response is simply asked for again
        let Some(batch) = call(&proxy, "WaitNotification", &form).await else {
            continue;
        };
        for n in batch.as_array().unwrap() {
            let id = n["Id"].as_i64().unwrap();
            // only the very first call (id 0) can repeat itself
            assert!(id > last, "duplicate or out of order: {id} after {last}");
            last = id;
            received.push(n["Value"]["Value"].as_i64().unwrap());
        }
    }
    let expected: Vec<i64> = (0..received.len() as i64).collect();
    assert_eq!(received, expected, "gap, duplicate or reordering");
    assert!(dropped.load(Ordering::SeqCst) > 5, "nothing was disturbed");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_clients_each_receive_every_written_value() {
    const CLIENTS: usize = 8;
    const WRITES: i64 = 40;
    let (addr, _) = spawn().await;
    let base = format!("http://{addr}/woopsa");
    let ready = Arc::new(tokio::sync::Barrier::new(CLIENTS + 1));

    let receivers: Vec<_> = (0..CLIENTS)
        .map(|_| {
            let (base, ready) = (base.clone(), Arc::clone(&ready));
            tokio::spawn(async move {
                let client = WoopsaClient::new(&base).unwrap();
                let mut channel = SubscriptionChannel::create(&client, 1000).await.unwrap();
                let interval = Duration::from_millis(5);
                let path = "Device/Integer";
                channel.register(path, interval, interval).await.unwrap();
                ready.wait().await;
                let mut seen = Vec::new();
                while seen.last() != Some(&WRITES) {
                    for n in channel.wait_notifications().await.unwrap() {
                        seen.push(n["Value"]["Value"].as_i64().unwrap());
                    }
                }
                seen
            })
        })
        .collect();

    ready.wait().await;
    let writer = WoopsaClient::new(&base).unwrap();
    for value in 1..=WRITES {
        writer.write("Device/Integer", &value.into()).await.unwrap();
        // slower than the sampling, so that every value is observable
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
    let expected: Vec<i64> = (0..=WRITES).collect();
    for receiver in receivers {
        let seen = tokio::time::timeout(Duration::from_secs(20), receiver).await;
        assert_eq!(seen.unwrap().unwrap(), expected);
    }
}
