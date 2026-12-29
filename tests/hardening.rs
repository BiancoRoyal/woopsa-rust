//! Misbehaving clients, servers and user code (features `server`, `client`).
//! Each test reproduces a defect found in the audit before 1.2.1.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use woopsa::client::{SubscriptionChannel, WoopsaClient};
use woopsa::server::{SubscriptionConfig, allow_origins, build_router, serve_http};
use woopsa::{
    MethodMeta, PropertyMeta, WoopsaError, WoopsaNode, WoopsaObject, WoopsaValue,
    WoopsaValueType as Type,
};

const MS: Duration = Duration::from_millis(1);

async fn start(root: WoopsaObject, config: SubscriptionConfig) -> String {
    let (_state, router) = build_router(root, config, true, true);
    start_router(router).await
}

async fn start_router(router: axum::Router) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/woopsa", listener.local_addr().unwrap());
    tokio::spawn(serve_http(listener, router));
    base
}

/// Answers every request with `response(request)`, one connection each.
async fn fake_server(response: impl Fn(&str) -> String + Send + 'static) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/woopsa", listener.local_addr().unwrap());
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let mut buffer = vec![0; 65536];
            let mut length = 0;
            // The client sends head and body separately at times.
            while let Ok(Ok(n)) =
                tokio::time::timeout(30 * MS, stream.read(&mut buffer[length..])).await
            {
                length += n;
                if n == 0 {
                    break;
                }
            }
            let answer = response(&String::from_utf8_lossy(&buffer[..length]));
            let _ = stream.write_all(answer.as_bytes()).await;
        }
    });
    base
}

fn http(status: &str, body: &str) -> String {
    format!(
        "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
}

async fn multi(base: &str, requests: Value) -> Vec<Value> {
    let client = WoopsaClient::new(base).unwrap();
    client.multi_request(requests).await.unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn slow_user_code_does_not_block_other_requests() {
    let mut root = WoopsaObject::root();
    let slow = || {
        std::thread::sleep(1500 * MS);
        1i64.into()
    };
    root.add_property_readonly("Slow", Type::Integer, Box::new(slow));
    root.add_property_const("Fast", 2i64.into());
    let client = WoopsaClient::new(start(root, SubscriptionConfig::default()).await).unwrap();
    let mut channel = SubscriptionChannel::create(&client, 10).await.unwrap();
    for _ in 0..4 {
        let client = client.clone();
        tokio::spawn(async move { client.read("Slow").await });
    }
    channel.register("Slow", 5 * MS, 5 * MS).await.unwrap();
    for _ in 0..20 {
        let started = Instant::now();
        client.read("Fast").await.unwrap();
        assert!(started.elapsed() < 300 * MS, "{:?}", started.elapsed());
        tokio::time::sleep(20 * MS).await;
    }
}

#[tokio::test]
async fn user_code_may_use_the_runtime() {
    let mut root = WoopsaObject::root();
    let nested = || {
        tokio::runtime::Handle::current().block_on(async { tokio::time::sleep(MS).await });
        7i64.into()
    };
    root.add_property_readonly("Nested", Type::Integer, Box::new(nested));
    let client = WoopsaClient::new(start(root, SubscriptionConfig::default()).await).unwrap();
    assert_eq!(client.read("Nested").await.unwrap().as_i64().unwrap(), 7);
}

#[tokio::test]
async fn a_getter_that_panics_later_keeps_its_subscription() {
    let broken = Arc::new(AtomicBool::new(false));
    let value = Arc::new(AtomicI64::new(1));
    let (b, v) = (Arc::clone(&broken), Arc::clone(&value));
    let mut root = WoopsaObject::root();
    let getter = move || {
        assert!(!b.load(Ordering::SeqCst), "sensor offline (expected)");
        v.load(Ordering::SeqCst).into()
    };
    root.add_property_readonly("Sensor", Type::Integer, Box::new(getter));
    let client = WoopsaClient::new(start(root, SubscriptionConfig::default()).await).unwrap();
    let mut channel = SubscriptionChannel::create(&client, 10).await.unwrap();
    channel.register("Sensor", 5 * MS, 5 * MS).await.unwrap();
    assert_eq!(
        channel.wait_notifications().await.unwrap()[0]["Value"]["Value"],
        1
    );
    broken.store(true, Ordering::SeqCst);
    let unknown = &channel.wait_notifications().await.unwrap()[0]["Value"];
    assert_eq!(
        (&unknown["Value"], &unknown["Type"]),
        (&Value::Null, &"Null".into())
    );
    value.store(2, Ordering::SeqCst);
    broken.store(false, Ordering::SeqCst);
    assert_eq!(
        channel.wait_notifications().await.unwrap()[0]["Value"]["Value"],
        2
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn waiting_clients_do_not_block_method_calls() {
    let mut root = WoopsaObject::root();
    root.add_method(
        "Ping",
        Type::Null,
        vec![],
        Arc::new(|_| Ok(WoopsaValue::null())),
    );
    let base = start(root, SubscriptionConfig::default()).await;
    let client = WoopsaClient::new(&base).unwrap();
    let mut waiting = Vec::new();
    // more than the 512 threads tokio has for blocking work
    for _ in 0..700 {
        let mut channel = SubscriptionChannel::create(&client, 1).await.unwrap();
        waiting.push(tokio::spawn(
            async move { channel.wait_notifications().await },
        ));
    }
    tokio::time::sleep(300 * MS).await;
    let started = Instant::now();
    client.invoke("Ping", &HashMap::new()).await.unwrap();
    assert!(started.elapsed() < 1000 * MS, "{:?}", started.elapsed());
    for task in waiting {
        assert!(task.await.unwrap().unwrap().is_empty());
    }
}

#[tokio::test]
async fn embedded_waits_return_at_once() {
    let base = start(WoopsaObject::root(), SubscriptionConfig::default()).await;
    let client = WoopsaClient::new(&base).unwrap();
    let size = HashMap::from([("NotificationQueueSize".to_string(), 5i64.into())]);
    let create = "SubscriptionService/CreateSubscriptionChannel";
    let channel = client
        .invoke(create, &size)
        .await
        .unwrap()
        .as_i64()
        .unwrap();
    let wait = |id| {
        json!({"Id": id, "Verb": "invoke", "Path": "/SubscriptionService/WaitNotification",
            "Arguments": {"SubscriptionChannel": channel, "LastNotificationId": 0}})
    };
    let started = Instant::now();
    let results = multi(&base, (0..100).map(wait).collect()).await;
    assert!(results.iter().all(|r| r["Result"]["Value"] == json!([])));
    assert!(started.elapsed() < 2000 * MS, "{:?}", started.elapsed());
}

#[tokio::test]
async fn multi_request_responses_are_bounded() {
    let mut root = WoopsaObject::root();
    root.add_property_const("Text", "x".repeat(100_000).into());
    let base = start(root, SubscriptionConfig::default()).await;
    let read = |id| json!({"Id": id, "Verb": "read", "Path": "/Text"});
    let results = multi(&base, (0..3000).map(read).collect()).await;
    let answered = results
        .iter()
        .filter(|r| r["Result"].get("Error").is_none())
        .count();
    assert_eq!(results.len(), 3000);
    assert!((100..200).contains(&answered), "{answered}");
}

#[tokio::test]
async fn channels_subscriptions_and_memory_are_bounded() {
    let level = Arc::new(AtomicI64::new(0));
    let l = Arc::clone(&level);
    let mut root = WoopsaObject::root();
    let text = move || {
        format!("{}{}", "0".repeat(100_000), l.load(Ordering::SeqCst))
            .as_str()
            .into()
    };
    root.add_property_readonly("Text", Type::Text, Box::new(text));
    let mut config = SubscriptionConfig::default();
    config.max_channels = 2;
    config.max_subscriptions = 5;
    config.max_memory = 350_000;
    let client = WoopsaClient::new(start(root, config).await).unwrap();
    let mut channel = SubscriptionChannel::create(&client, i64::MAX)
        .await
        .unwrap();
    let _second = SubscriptionChannel::create(&client, 1).await.unwrap();
    assert!(SubscriptionChannel::create(&client, 1).await.is_err());

    channel.register("Text", 5 * MS, 5 * MS).await.unwrap();
    for value in 1..10 {
        level.store(value, Ordering::SeqCst);
        tokio::time::sleep(20 * MS).await;
    }
    // The memory was used up: reported, not hidden …
    let error = channel.wait_notifications().await.unwrap_err();
    assert!(
        matches!(error, WoopsaError::NotificationsLost(_)),
        "{error}"
    );
    // … and the latest value still arrives once there is room again.
    let mut last = Value::Null;
    while !last.as_str().is_some_and(|text| text.ends_with("09")) {
        match channel.wait_notifications().await {
            Ok(batch) => last = batch.last().expect("a value")["Value"]["Value"].clone(),
            Err(WoopsaError::NotificationsLost(_)) => {}
            Err(e) => panic!("{e}"),
        }
    }
    let mut registered = 1;
    while channel.register("Text", MS, 1000 * MS).await.is_ok() {
        registered += 1;
        assert!(registered < 6);
    }
}

/// A node of its own that forgets to reject writes.
struct Careless(AtomicI64);

impl WoopsaNode for Careless {
    fn name(&self) -> &str {
        "Careless"
    }
    fn item_names(&self) -> Vec<String> {
        vec![]
    }
    fn item(&self, _: &str) -> Option<Arc<dyn WoopsaNode>> {
        None
    }
    fn method_names(&self) -> Vec<String> {
        vec![]
    }
    fn method_meta(&self, _: &str) -> Option<MethodMeta> {
        None
    }
    fn invoke_method(
        &self,
        name: &str,
        _: &HashMap<String, WoopsaValue>,
    ) -> Result<WoopsaValue, WoopsaError> {
        Err(WoopsaError::not_found(name))
    }
    fn property_names(&self) -> Vec<String> {
        vec!["Serial".into()]
    }
    fn property_meta(&self, name: &str) -> Option<PropertyMeta> {
        (name == "Serial").then(|| PropertyMeta {
            name: name.into(),
            value_type: Type::Integer,
            read_only: true,
        })
    }
    fn read_property(&self, _: &str) -> Result<WoopsaValue, WoopsaError> {
        Ok(self.0.load(Ordering::SeqCst).into())
    }
    fn write_property(&self, _: &str, value: WoopsaValue) -> Result<WoopsaValue, WoopsaError> {
        self.0.store(value.as_i64()?, Ordering::SeqCst);
        Ok(value)
    }
}

#[tokio::test]
async fn read_only_holds_for_custom_nodes() {
    let node = Arc::new(Careless(AtomicI64::new(1)));
    let mut root = WoopsaObject::root();
    root.add_item(Arc::clone(&node) as _);
    let base = start(root, SubscriptionConfig::default()).await;
    let client = WoopsaClient::new(&base).unwrap();
    let error = client.write("Careless/Serial", &99i64.into()).await;
    assert!(matches!(error, Err(WoopsaError::InvalidOperation(_))));
    let write = json!([{"Id": 1, "Verb": "write", "Path": "/Careless/Serial", "Value": 99}]);
    assert_eq!(multi(&base, write).await[0]["Result"]["Error"], true);
    assert_eq!(node.0.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn a_dropped_server_stops_reading_and_frees_the_tree() {
    let reads = Arc::new(AtomicI64::new(0));
    let r = Arc::clone(&reads);
    let mut root = WoopsaObject::root();
    let count = move || r.fetch_add(1, Ordering::SeqCst).into();
    root.add_property_readonly("Count", Type::Integer, Box::new(count));
    let (state, router) = build_router(root, SubscriptionConfig::default(), true, true);
    let channel = state.subscription.create_channel(5).unwrap();
    let register = state
        .subscription
        .register(channel, "/Count", 5 * MS, 5 * MS);
    register.unwrap();
    tokio::time::sleep(50 * MS).await;
    assert!(reads.load(Ordering::SeqCst) > 1);
    drop((state, router));
    tokio::time::sleep(30 * MS).await;
    let before = reads.load(Ordering::SeqCst);
    tokio::time::sleep(100 * MS).await;
    assert_eq!(reads.load(Ordering::SeqCst), before);
    assert_eq!(Arc::strong_count(&reads), 1, "the tree must be freed");
}

#[tokio::test]
async fn other_websites_cannot_operate_the_machine() {
    let level = Arc::new(AtomicI64::new(0));
    let (r, w) = (Arc::clone(&level), Arc::clone(&level));
    let mut root = WoopsaObject::root();
    root.add_property(
        "Level",
        Type::Integer,
        Box::new(move || r.load(Ordering::SeqCst).into()),
        Box::new(move |v| {
            w.store(v.as_i64()?, Ordering::SeqCst);
            Ok(v)
        }),
    );
    let (_state, router) = build_router(root, SubscriptionConfig::default(), true, true);
    let base = start_router(allow_origins(router, ["https://hmi.example"])).await;
    let own = base.trim_end_matches("/woopsa").to_string();
    let cases = [
        (Some("https://evil.example"), 400),
        (Some("null"), 400),
        (Some(own.as_str()), 200),
        (Some("https://hmi.example"), 200),
        (None, 200),
    ];
    for (value, (origin, expected)) in (1i64..).zip(cases) {
        let mut request = reqwest::Client::new()
            .post(format!("{base}/write/Level"))
            .form(&[("value", value)]);
        if let Some(origin) = origin {
            request = request.header("Origin", origin);
        }
        assert_eq!(
            request.send().await.unwrap().status(),
            expected,
            "{origin:?}"
        );
        assert_eq!(level.load(Ordering::SeqCst) == value, expected == 200);
    }

    // behind a proxy that forwards the host, with or without the default port
    for (origin, host, expected) in [
        ("https://plant.local", "plant.local", 200),
        ("https://plant.local", "plant.local:443", 200),
        ("http://plant.local", "plant.local:80", 200),
        ("https://plant.local", "plant.local:80", 400),
        ("https://plant.local:8443", "plant.local", 400),
    ] {
        let request = reqwest::Client::new()
            .post(format!("{base}/write/Level"))
            .form(&[("value", 1)])
            .header("Origin", origin)
            .header("Host", host);
        let status = request.send().await.unwrap().status();
        assert_eq!(status, expected, "{origin} {host}");
    }
}

#[tokio::test]
async fn the_client_does_not_follow_redirects() {
    let hits = Arc::new(AtomicI64::new(0));
    let h = Arc::clone(&hits);
    let target = fake_server(move |_| {
        h.fetch_add(1, Ordering::SeqCst);
        http("200 OK", r#"{"Value":666,"Type":"Integer"}"#)
    })
    .await;
    for status in ["302 Found", "307 Temporary Redirect"] {
        let location = format!("{status}\r\nLocation: {target}/read/X");
        let base = fake_server(move |_| http(&location, "")).await;
        let client = WoopsaClient::new(base).unwrap();
        let error = client.read("X").await.unwrap_err().to_string();
        assert!(error.contains("redirect"), "{error}");
        assert!(client.write("X", &1i64.into()).await.is_err());
    }
    assert_eq!(hits.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn the_client_limits_responses_and_time() {
    let base = fake_server(|_| http("200 OK", &" ".repeat(100_000))).await;
    let client = WoopsaClient::new(base).unwrap();
    let error = client.with_max_response_size(10_000).read("X").await;
    assert!(error.unwrap_err().to_string().contains("larger"));

    let silent = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let client = WoopsaClient::new(format!("http://{}", silent.local_addr().unwrap())).unwrap();
    let error = client.with_request_timeout(100 * MS).read("X").await;
    assert!(matches!(error, Err(WoopsaError::Connection(_))));
}

#[tokio::test]
async fn the_client_rejects_values_that_contradict_their_type() {
    for body in [
        r#"{"Value":"abc","Type":"Real"}"#,
        r#"{"Value":true,"Type":"Integer"}"#,
        r#"{"Value":1,"Type":"Logical"}"#,
        r#"{"Value":"yesterday","Type":"DateTime"}"#,
    ] {
        let base = fake_server(move |_| http("200 OK", body)).await;
        let value = WoopsaClient::new(base).unwrap().read("X").await;
        assert!(value.is_err(), "{body}: {value:?}");
    }
}

#[test]
fn passwords_in_urls_and_relative_paths_are_rejected() {
    for url in [
        "http://user:pa55@host/woopsa",
        "http://user:pa55@ho st/",
        "ftp://pa55",
    ] {
        let error = WoopsaClient::new(url).unwrap_err().to_string();
        assert!(!error.contains("pa55"), "{error}");
    }
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let client = WoopsaClient::new("http://127.0.0.1:9/woopsa").unwrap();
    let error = runtime.block_on(client.write("/Valve1/../Valve2", &1i64.into()));
    assert!(matches!(error, Err(WoopsaError::InvalidOperation(_))));
}

/// A server that forgot the channel, and where the property `Bad` is broken.
#[tokio::test]
async fn restoring_opens_one_channel_and_skips_broken_properties() {
    let opened = Arc::new(AtomicI64::new(0));
    let o = Arc::clone(&opened);
    let base = fake_server(move |request| {
        if request.contains("/CreateSubscriptionChannel") {
            let id = o.fetch_add(1, Ordering::SeqCst) + 1;
            return http("200 OK", &format!(r#"{{"Value":{id},"Type":"Integer"}}"#));
        }
        let current = request.contains(&format!(
            "SubscriptionChannel={}",
            o.load(Ordering::SeqCst)
        ));
        let first = o.load(Ordering::SeqCst) == 1;
        if request.contains("/RegisterSubscription") {
            return if request.contains("Bad") && !first {
                http("500 Internal Server Error", "")
            } else {
                http("200 OK", r#"{"Value":5,"Type":"Integer"}"#)
            };
        }
        if first || !current {
            let gone = r#"{"Error":true,"Message":"x","Type":"WoopsaInvalidSubscriptionChannelException"}"#;
            return http("400 Bad Request", gone);
        }
        let batch = r#"{"Value":[{"Value":{"Value":1,"Type":"Integer"},"SubscriptionId":5,"Id":1}],"Type":"JsonData"}"#;
        http("200 OK", batch)
    })
    .await;
    let client = WoopsaClient::new(base).unwrap();
    let mut channel = SubscriptionChannel::create(&client, 5).await.unwrap();
    channel.register("Bad", MS, MS).await.unwrap();
    let good = channel.register("Good", MS, MS).await.unwrap();
    let error = channel.wait_notifications().await.unwrap_err().to_string();
    assert!(
        error.contains("subscription 1 to Bad is interrupted"),
        "{error}"
    );
    let batch = channel.wait_notifications().await.unwrap();
    assert_eq!(batch[0]["SubscriptionId"], good);
    assert_eq!(opened.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn an_endless_reconnect_timeout_does_not_panic() {
    let base = start(WoopsaObject::root(), SubscriptionConfig::default()).await;
    let client = WoopsaClient::new(&base).unwrap();
    let channel = SubscriptionChannel::create(&client, 5).await.unwrap();
    let mut channel = channel.with_reconnect_timeout(Duration::MAX);
    assert!(channel.wait_notifications().await.unwrap().is_empty());
    let mut config = SubscriptionConfig::default();
    config.wait_notification_timeout = Duration::MAX;
    let base = start(WoopsaObject::root(), config).await;
    let client = WoopsaClient::new(&base).unwrap();
    let channel = SubscriptionChannel::create(&client.with_request_timeout(200 * MS), 5).await;
    let mut channel = channel.unwrap().with_reconnect_timeout(Duration::MAX);
    let waiting = tokio::time::timeout(1000 * MS, channel.wait_notifications()).await;
    assert!(waiting.is_err(), "keeps trying: {waiting:?}");
}

/// Takes as long as the limit of 30 seconds, which it proves.
#[tokio::test]
async fn silent_connections_are_closed() {
    let base = start(WoopsaObject::root(), SubscriptionConfig::default()).await;
    let address = base
        .trim_start_matches("http://")
        .trim_end_matches("/woopsa")
        .to_string();
    let mut connections = Vec::new();
    for sent in [
        "",
        "GET /woopsa/me",
        "GET /woopsa/meta HTTP/1.1\r\nHost: x\r\n\r\n",
        // HTTP/2 is not offered
        "PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n",
    ] {
        let mut stream = TcpStream::connect(&address).await.unwrap();
        stream.write_all(sent.as_bytes()).await.unwrap();
        connections.push(tokio::spawn(async move {
            let mut answer = Vec::new();
            let _ = stream.read_to_end(&mut answer).await;
        }));
    }
    let all = async {
        for connection in connections {
            connection.await.unwrap();
        }
    };
    let started = Instant::now();
    tokio::time::timeout(Duration::from_secs(40), all)
        .await
        .unwrap();
    assert!(started.elapsed() > Duration::from_secs(25));
}

/// The specification asks for the exact value; every path must keep all bits.
#[tokio::test]
async fn reals_and_time_spans_keep_every_bit() {
    let mut root = WoopsaObject::root();
    for value_type in [Type::Real, Type::TimeSpan] {
        let held = Arc::new(std::sync::Mutex::new(WoopsaValue::new_unchecked(
            "0", value_type,
        )));
        let reader = Arc::clone(&held);
        root.add_property(
            value_type.as_str(),
            value_type,
            Box::new(move || reader.lock().unwrap().clone()),
            Box::new(move |v| {
                // like an application that keeps a number, not a text
                let number: f64 = v.as_f64()?;
                let kept = WoopsaValue::new_unchecked(number.to_string(), value_type);
                *held.lock().unwrap() = kept.clone();
                Ok(kept)
            }),
        );
    }
    let base = start(root, SubscriptionConfig::default()).await;
    let client = WoopsaClient::new(&base).unwrap();
    let mut channel = SubscriptionChannel::create(&client, 1000).await.unwrap();
    channel.register("Real", 5 * MS, 5 * MS).await.unwrap();
    channel.wait_notifications().await.unwrap();

    let mut bits: u64 = 0x9E37_79B9_7F4A_7C15;
    let mut numbers = vec![-943.3050469559873, 2.2790121708605243e+274, -0.0];
    while numbers.len() < 400 {
        bits ^= bits << 13;
        bits ^= bits >> 7;
        bits ^= bits << 17;
        numbers.push(f64::from_bits(bits));
    }
    for (index, number) in numbers.into_iter().filter(|n| n.is_finite()).enumerate() {
        for value_type in [Type::Real, Type::TimeSpan] {
            let sent = WoopsaValue::new_unchecked(number.to_string(), value_type);
            let path = value_type.as_str();
            let same = |v: WoopsaValue| assert_eq!(v.as_f64().unwrap().to_bits(), number.to_bits());
            same(client.write(path, &sent).await.unwrap());
            same(client.read(path).await.unwrap());
            let both = json!([
                {"Id": 1, "Verb": "write", "Path": path, "Value": number},
                {"Id": 2, "Verb": "read", "Path": path},
            ]);
            for result in client.multi_request(both).await.unwrap() {
                same(woopsa::client::parse_value_envelope(&result["Result"]).unwrap());
            }
        }
        if index % 20 == 0 {
            // Earlier numbers may still be on their way; an altered one never matches.
            let arrives = async {
                loop {
                    let batch = channel.wait_notifications().await.unwrap();
                    let mut values = batch.iter().filter_map(|n| n["Value"]["Value"].as_f64());
                    if values
                        .next_back()
                        .is_some_and(|v| v.to_bits() == number.to_bits())
                    {
                        break;
                    }
                }
            };
            let arrives = tokio::time::timeout(Duration::from_secs(10), arrives).await;
            assert!(arrives.is_ok(), "{number:e} was not notified");
        }
    }
}

#[tokio::test]
async fn json_data_may_be_any_json() {
    let mut root = WoopsaObject::root();
    let cases = [
        json!("hello"),
        json!(null),
        json!(true),
        json!(1.5),
        json!([1]),
        json!({"a": "b"}),
    ];
    for (index, json) in cases.iter().enumerate() {
        let value = WoopsaValue::from_json_value(json.clone()).unwrap();
        root.add_property_const(format!("J{index}"), value);
    }
    let client = WoopsaClient::new(start(root, SubscriptionConfig::default()).await).unwrap();
    for (index, json) in cases.iter().enumerate() {
        let value = client.read(&format!("J{index}")).await.unwrap();
        assert_eq!(value.as_json().unwrap(), *json);
    }
}

#[tokio::test]
async fn a_loss_during_a_wait_with_id_0_is_reported() {
    let level = Arc::new(AtomicI64::new(0));
    let l = Arc::clone(&level);
    let mut root = WoopsaObject::root();
    let read = move || l.load(Ordering::SeqCst).into();
    root.add_property_readonly("Level", Type::Integer, Box::new(read));
    let (state, router) = build_router(root, SubscriptionConfig::default(), true, true);
    let _base = start_router(router).await;
    let service = Arc::clone(&state.subscription);
    let channel = service.create_channel(3).unwrap();
    service
        .register(channel, "/Level", 5 * MS, 400 * MS)
        .unwrap();
    let first = service.poll_notifications(channel, 0).unwrap();
    let id = first[0]["Id"].as_i64().unwrap();
    assert_eq!(service.poll_notifications(channel, id).unwrap(), json!([]));
    let waiting = tokio::spawn(async move {
        let result = service.wait_notification(channel, 0).await;
        (result, service)
    });
    for value in 1..=10 {
        level.store(value, Ordering::SeqCst);
        tokio::time::sleep(20 * MS).await;
    }
    let (result, service) = waiting.await.unwrap();
    assert!(
        matches!(result, Err(WoopsaError::NotificationsLost(_))),
        "{result:?}"
    );
    // 0 acknowledges the loss that was reported, and the newest values follow
    let batch = service.wait_notification(channel, 0).await.unwrap();
    assert_eq!(batch.as_array().unwrap().len(), 3);
    assert_eq!(batch[2]["Value"]["Value"], 10);
}

/// A server with one property `A` and a getter that takes `time`.
fn slow_root(time: Duration, reads: &Arc<AtomicI64>) -> WoopsaObject {
    let reads = Arc::clone(reads);
    let mut root = WoopsaObject::root();
    let slow = move || {
        let count = reads.fetch_add(1, Ordering::SeqCst);
        std::thread::sleep(time);
        count.into()
    };
    root.add_property_readonly("Slow", Type::Integer, Box::new(slow));
    root.add_property_const("A", 1i64.into());
    root
}

#[tokio::test]
async fn a_dropped_server_stops_reading_slow_devices() {
    let reads = Arc::new(AtomicI64::new(0));
    let root = slow_root(30 * MS, &reads);
    let (state, router) = build_router(root, SubscriptionConfig::default(), true, true);
    let service = &state.subscription;
    let channel = service.create_channel(5).unwrap();
    for _ in 0..8 {
        service.register(channel, "/Slow", 5 * MS, 5 * MS).unwrap();
    }
    tokio::time::sleep(300 * MS).await;
    drop((state, router));
    tokio::time::sleep(200 * MS).await;
    let before = reads.load(Ordering::SeqCst);
    assert!(before > 16, "{before}");
    tokio::time::sleep(300 * MS).await;
    assert_eq!(reads.load(Ordering::SeqCst), before);
    assert_eq!(Arc::strong_count(&reads), 1, "the tree must be freed");
}

/// tokio has 512 threads for blocking work; requests need some of them.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn many_hanging_getters_leave_threads_for_requests() {
    let blocks = Arc::new(AtomicBool::new(false));
    let b = Arc::clone(&blocks);
    let mut root = WoopsaObject::root();
    let hanging = move || {
        if b.load(Ordering::SeqCst) {
            std::thread::sleep(8000 * MS);
        }
        1i64.into()
    };
    root.add_property_readonly("Hanging", Type::Integer, Box::new(hanging));
    root.add_property_const("Fast", 2i64.into());
    let (state, router) = build_router(root, SubscriptionConfig::default(), true, true);
    let client = WoopsaClient::new(start_router(router).await).unwrap();
    let service = &state.subscription;
    let channel = service.create_channel(5).unwrap();
    for _ in 0..700 {
        service
            .register(channel, "/Hanging", 20 * MS, 20 * MS)
            .unwrap();
    }
    blocks.store(true, Ordering::SeqCst);
    let started = Instant::now();
    while started.elapsed() < 7500 * MS {
        let request = Instant::now();
        client.read("Fast").await.unwrap();
        assert!(request.elapsed() < 500 * MS, "{:?}", request.elapsed());
        tokio::time::sleep(20 * MS).await;
    }
}

#[tokio::test]
async fn a_value_is_published_although_the_next_reading_hangs() {
    let level = Arc::new(AtomicI64::new(1));
    let l = Arc::clone(&level);
    let mut root = WoopsaObject::root();
    let getter = move || {
        let level = l.load(Ordering::SeqCst);
        if level == 2 && l.swap(3, Ordering::SeqCst) == 3 {
            unreachable!();
        }
        if level == 3 {
            std::thread::sleep(3000 * MS);
        }
        level.into()
    };
    root.add_property_readonly("Level", Type::Integer, Box::new(getter));
    let client = WoopsaClient::new(start(root, SubscriptionConfig::default()).await).unwrap();
    let mut channel = SubscriptionChannel::create(&client, 10).await.unwrap();
    channel.register("Level", 20 * MS, 300 * MS).await.unwrap();
    channel.wait_notifications().await.unwrap();
    level.store(2, Ordering::SeqCst);
    let started = Instant::now();
    let batch = channel.wait_notifications().await.unwrap();
    assert_eq!(batch[0]["Value"]["Value"], 2);
    assert!(started.elapsed() < 1500 * MS, "{:?}", started.elapsed());
}

/// What a [`fake_server`] for subscriptions was asked for.
#[derive(Default)]
struct Calls {
    opened: AtomicI64,
    registered: AtomicI64,
    unregistered: AtomicI64,
}

const GONE: &str =
    r#"{"Error":true,"Message":"x","Type":"WoopsaInvalidSubscriptionChannelException"}"#;

/// Channels and subscriptions are numbered 1, 2, …; `answer(request, calls)`
/// may answer differently.
async fn fake_subscriptions(
    calls: &Arc<Calls>,
    answer: impl Fn(&str, &Calls) -> Option<String> + Send + 'static,
) -> WoopsaClient {
    let calls = Arc::clone(calls);
    let base = fake_server(move |request| {
        let counter = if request.contains("/CreateSubscriptionChannel") {
            &calls.opened
        } else if request.contains("/RegisterSubscription") {
            &calls.registered
        } else {
            &calls.unregistered
        };
        if !request.contains("/WaitNotification") {
            counter.fetch_add(1, Ordering::SeqCst);
        }
        answer(request, &calls).unwrap_or_else(|| {
            let id = counter.load(Ordering::SeqCst);
            http("200 OK", &format!(r#"{{"Value":{id},"Type":"Integer"}}"#))
        })
    })
    .await;
    WoopsaClient::new(base).unwrap()
}

/// E.g. a load balancer that sends every request to another server.
#[tokio::test]
async fn a_server_that_forgets_every_channel_is_not_flooded() {
    let timeout = Duration::from_secs(2);
    for (register, timeout) in [(false, timeout), (true, timeout), (true, Duration::ZERO)] {
        let calls = Arc::new(Calls::default());
        let client = fake_subscriptions(&calls, move |request, calls| {
            let known = request.contains("/CreateSubscriptionChannel")
                || (request.contains("/RegisterSubscription")
                    && (register || calls.opened.load(Ordering::SeqCst) == 1));
            (!known).then(|| http("400 Bad Request", GONE))
        })
        .await;
        let channel = SubscriptionChannel::create(&client, 5).await.unwrap();
        let mut channel = channel.with_reconnect_timeout(timeout);
        channel.register("X", MS, MS).await.unwrap();
        let started = Instant::now();
        // like an application that carries on after a loss
        while started.elapsed() < Duration::from_secs(3) {
            let result = tokio::time::timeout(3000 * MS, channel.wait_notifications()).await;
            assert!(!matches!(result, Ok(Ok(_))), "{result:?}");
        }
        let opened = calls.opened.load(Ordering::SeqCst);
        assert!((3..12).contains(&opened), "{opened}");
    }
}

/// The server restarts again while the subscriptions are being restored.
#[tokio::test]
async fn a_second_restart_during_the_restore_registers_everything_again() {
    let calls = Arc::new(Calls::default());
    let client = fake_subscriptions(&calls, |request, calls| {
        let opened = calls.opened.load(Ordering::SeqCst);
        let current = request.contains(&format!("SubscriptionChannel={opened}"));
        let registered = calls.registered.load(Ordering::SeqCst);
        if request.contains("/CreateSubscriptionChannel") {
            return None;
        }
        // 1 and 2 on the first channel, 3 on the second, which then disappears
        if !current || registered == 4 || (request.contains("/Wait") && opened == 1) {
            return Some(http("400 Bad Request", GONE));
        }
        let batch = r#"{"Value":[{"Value":{"Value":1,"Type":"Integer"},"SubscriptionId":6,"Id":1}],"Type":"JsonData"}"#;
        request
            .contains("/Wait")
            .then(|| http("200 OK", batch))
    })
    .await;
    let mut channel = SubscriptionChannel::create(&client, 5).await.unwrap();
    channel.register("A", MS, MS).await.unwrap();
    let b = channel.register("B", MS, MS).await.unwrap();
    let error = channel.wait_notifications().await;
    assert!(
        matches!(error, Err(WoopsaError::NotificationsLost(_))),
        "{error:?}"
    );
    let batch = channel.wait_notifications().await.unwrap();
    assert_eq!(batch[0]["SubscriptionId"], b);
    assert_eq!(calls.opened.load(Ordering::SeqCst), 3);
    assert_eq!(calls.registered.load(Ordering::SeqCst), 6);
}

#[tokio::test]
async fn an_interrupted_subscription_returns() {
    let calls = Arc::new(Calls::default());
    let client = fake_subscriptions(&calls, |request, calls| {
        let opened = calls.opened.load(Ordering::SeqCst);
        if request.contains("/Register") && calls.registered.load(Ordering::SeqCst) == 2 {
            return Some(http("429 Too Many Requests", ""));
        }
        if !request.contains("/WaitNotification") {
            return None;
        }
        Some(match (opened, calls.registered.load(Ordering::SeqCst)) {
            (1, _) => http("400 Bad Request", GONE),
            (_, 3) => http(
                "200 OK",
                r#"{"Value":[{"Value":{"Value":8,"Type":"Integer"},"SubscriptionId":3,"Id":1}],"Type":"JsonData"}"#,
            ),
            _ => {
                std::thread::sleep(100 * MS);
                http("200 OK", r#"{"Value":[],"Type":"JsonData"}"#)
            }
        })
    })
    .await;
    let mut channel = SubscriptionChannel::create(&client, 5).await.unwrap();
    let id = channel.register("X", MS, MS).await.unwrap();
    let error = channel.wait_notifications().await.unwrap_err().to_string();
    assert!(
        error.contains("subscription 1 to X is interrupted"),
        "{error}"
    );
    let returns = async {
        loop {
            let batch = channel.wait_notifications().await.unwrap();
            if let Some(notification) = batch.first() {
                return notification.clone();
            }
        }
    };
    let notification = tokio::time::timeout(Duration::from_secs(10), returns).await;
    assert_eq!(notification.unwrap()["SubscriptionId"], id);
}

#[tokio::test]
async fn cancelled_registrations_do_not_stay_on_the_server() {
    let reads = Arc::new(AtomicI64::new(0));
    let root = slow_root(100 * MS, &reads);
    let client = WoopsaClient::new(start(root, SubscriptionConfig::default()).await).unwrap();
    let mut channel = SubscriptionChannel::create(&client, 100).await.unwrap();
    for _ in 0..3 {
        let register = channel.register("Slow", 10 * MS, 10 * MS);
        assert!(tokio::time::timeout(50 * MS, register).await.is_err());
    }
    channel.register("A", 10 * MS, 10 * MS).await.unwrap();
    tokio::time::sleep(300 * MS).await;
    for _ in 0..3 {
        let _ = tokio::time::timeout(300 * MS, channel.wait_notifications()).await;
    }
    tokio::time::sleep(200 * MS).await;
    let before = reads.load(Ordering::SeqCst);
    tokio::time::sleep(500 * MS).await;
    assert_eq!(reads.load(Ordering::SeqCst), before);
}

#[tokio::test]
async fn a_backlog_above_the_size_limit_does_not_block_the_channel() {
    let level = Arc::new(AtomicI64::new(0));
    let l = Arc::clone(&level);
    let mut root = WoopsaObject::root();
    let text = move || {
        let text = format!("{}{}", "0".repeat(100_000), l.load(Ordering::SeqCst));
        text.as_str().into()
    };
    root.add_property_readonly("Text", Type::Text, Box::new(text));
    let client = WoopsaClient::new(start(root, SubscriptionConfig::default()).await).unwrap();
    let client = client.with_max_response_size(500_000);
    let mut channel = SubscriptionChannel::create(&client, 100).await.unwrap();
    channel.register("Text", 5 * MS, 5 * MS).await.unwrap();
    for value in 1..=9 {
        level.store(value, Ordering::SeqCst);
        tokio::time::sleep(30 * MS).await;
    }
    let error = channel.wait_notifications().await;
    assert!(
        matches!(error, Err(WoopsaError::NotificationsLost(_))),
        "{error:?}"
    );
    let batch = channel.wait_notifications().await.unwrap();
    let last = batch.last().unwrap()["Value"]["Value"].as_str().unwrap();
    assert!(last.ends_with("09"));
}

#[tokio::test]
async fn the_kind_of_an_error_is_named_once() {
    let client = start(WoopsaObject::root(), SubscriptionConfig::default()).await;
    let client = WoopsaClient::new(client).unwrap();
    let error = client.read("Missing").await.unwrap_err().to_string();
    assert_eq!(error.matches("not found").count(), 1, "{error}");
}

/// After a restart, `Hanging` does not answer any more.
#[tokio::test]
async fn a_hanging_property_does_not_silence_the_others() {
    let calls = Arc::new(Calls::default());
    let known = Arc::new(AtomicI64::new(0));
    let k = Arc::clone(&known);
    let client = fake_subscriptions(&calls, move |request, calls| {
        let restarted = calls.opened.load(Ordering::SeqCst) == 2;
        if request.contains("/WaitNotification") {
            let id = k.load(Ordering::SeqCst);
            return Some(if restarted {
                http("200 OK", &format!(r#"{{"Value":[{{"Value":{{"Value":1,"Type":"Integer"}},"SubscriptionId":{id},"Id":1}}],"Type":"JsonData"}}"#))
            } else {
                http("400 Bad Request", GONE)
            });
        }
        if restarted && request.contains("Hanging") {
            std::thread::sleep(700 * MS);
        } else if request.contains("/RegisterSubscription") {
            k.store(calls.registered.load(Ordering::SeqCst), Ordering::SeqCst);
        }
        None
    })
    .await;
    let client = client.with_request_timeout(500 * MS);
    let mut channel = SubscriptionChannel::create(&client, 5).await.unwrap();
    channel.register("Hanging", MS, MS).await.unwrap();
    let alarm = channel.register("Alarm", MS, MS).await.unwrap();
    let error = channel.wait_notifications().await.unwrap_err().to_string();
    assert!(
        error.contains("subscription 1 to Hanging is interrupted"),
        "{error}"
    );
    let started = Instant::now();
    let mut received = 0;
    while started.elapsed() < Duration::from_secs(3) {
        for notification in channel.wait_notifications().await.unwrap() {
            assert_eq!(notification["SubscriptionId"], alarm);
            received += 1;
        }
    }
    assert!(received > 10, "{received}");
    // twice before, both after the restart, and no retry within 5 seconds
    assert_eq!(calls.registered.load(Ordering::SeqCst), 4);
    // An interrupted one can be ended although the server does not know it.
    assert!(channel.unregister(1).await.unwrap());
    assert!(!channel.unregister(1).await.unwrap());
}

/// Like `select!` with a timer that is faster than the property.
#[tokio::test]
async fn a_cancelled_restore_goes_on_with_the_next_subscription() {
    let calls = Arc::new(Calls::default());
    let client = fake_subscriptions(&calls, |request, calls| {
        let restarted = calls.opened.load(Ordering::SeqCst) == 2;
        if request.contains("/WaitNotification") {
            let answer = r#"{"Value":[],"Type":"JsonData"}"#;
            return Some(if restarted {
                http("200 OK", answer)
            } else {
                http("400 Bad Request", GONE)
            });
        }
        if restarted && request.contains("Hanging") {
            std::thread::sleep(400 * MS);
        }
        None
    })
    .await;
    let mut channel = SubscriptionChannel::create(&client, 5).await.unwrap();
    channel.register("Hanging", MS, MS).await.unwrap();
    channel.register("Alarm", MS, MS).await.unwrap();
    // cancelled as soon as `Hanging` has reached the server again
    let reached = async {
        while calls.registered.load(Ordering::SeqCst) < 3 {
            tokio::time::sleep(MS).await;
        }
    };
    tokio::select! {
        result = channel.wait_notifications() => panic!("{result:?}"),
        () = reached => {}
    }
    let error = channel.wait_notifications().await;
    assert!(
        matches!(error, Err(WoopsaError::NotificationsLost(_))),
        "{error:?}"
    );
    assert_eq!(calls.registered.load(Ordering::SeqCst), 4);
    assert!(channel.wait_notifications().await.unwrap().is_empty());
}

#[tokio::test]
async fn a_value_above_the_size_limit_is_not_requested_without_pause() {
    let mut root = WoopsaObject::root();
    root.add_property_const("Text", "x".repeat(100_000).into());
    let client = WoopsaClient::new(start(root, SubscriptionConfig::default()).await).unwrap();
    let client = client.with_max_response_size(50_000);
    let mut channel = SubscriptionChannel::create(&client, 100).await.unwrap();
    channel.register("Text", 5 * MS, 5 * MS).await.unwrap();
    let started = Instant::now();
    let mut errors = 0;
    while started.elapsed() < Duration::from_secs(2) {
        let error = channel.wait_notifications().await.unwrap_err();
        assert!(
            matches!(error, WoopsaError::NotificationsLost(_)),
            "{error}"
        );
        errors += 1;
    }
    assert!((2..8).contains(&errors), "{errors}");
}

#[tokio::test]
async fn a_broken_connection_during_the_restore_keeps_what_is_registered() {
    let calls = Arc::new(Calls::default());
    let client = fake_subscriptions(&calls, |request, calls| {
        if request.contains("/WaitNotification") {
            return Some(if calls.opened.load(Ordering::SeqCst) == 1 {
                http("400 Bad Request", GONE)
            } else {
                http("200 OK", r#"{"Value":[{"Value":{"Value":1,"Type":"Integer"},"SubscriptionId":3,"Id":1}],"Type":"JsonData"}"#)
            });
        }
        // 1 and 2 on the first channel; 4 is the second one on the new channel
        let broken = request.contains("/RegisterSubscription")
            && calls.registered.load(Ordering::SeqCst) == 4;
        broken.then(String::new)
    })
    .await;
    let mut channel = SubscriptionChannel::create(&client, 5).await.unwrap();
    let a = channel.register("A", MS, MS).await.unwrap();
    channel.register("B", MS, MS).await.unwrap();
    let error = channel.wait_notifications().await;
    assert!(
        matches!(error, Err(WoopsaError::NotificationsLost(_))),
        "{error:?}"
    );
    let batch = channel.wait_notifications().await.unwrap();
    assert_eq!(batch[0]["SubscriptionId"], a);
    assert_eq!(calls.registered.load(Ordering::SeqCst), 5);
    assert_eq!(calls.opened.load(Ordering::SeqCst), 2);
}

#[test]
fn one_channel_may_use_a_part_of_the_memory_by_default() {
    let config = SubscriptionConfig::default();
    assert!(config.max_channel_memory <= config.max_memory / 4);
}

#[test]
fn subscriptions_work_on_a_new_runtime() {
    let reads = Arc::new(AtomicI64::new(0));
    let root = slow_root(Duration::ZERO, &reads);
    let (state, _router) = build_router(root, SubscriptionConfig::default(), true, true);
    for _ in 0..2 {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        runtime.block_on(async {
            let channel = state.subscription.create_channel(5).unwrap();
            let service = &state.subscription;
            service.register(channel, "/Slow", 5 * MS, 5 * MS).unwrap();
            let before = reads.load(Ordering::SeqCst);
            tokio::time::sleep(200 * MS).await;
            assert!(reads.load(Ordering::SeqCst) > before + 3);
        });
    }
}

/// The channel expires while the client waits for `Hanging`.
#[tokio::test]
async fn a_hanging_property_does_not_use_up_every_new_channel() {
    let hangs = Arc::new(AtomicBool::new(false));
    let h = Arc::clone(&hangs);
    let mut root = WoopsaObject::root();
    let hanging = move || {
        if h.load(Ordering::SeqCst) {
            std::thread::sleep(1500 * MS);
        }
        1i64.into()
    };
    root.add_property_readonly("Hanging", Type::Integer, Box::new(hanging));
    root.add_property_const("Alarm", 2i64.into());
    let mut config = SubscriptionConfig::default();
    config.channel_lifetime = 400 * MS;
    config.channel_lifetime_check_interval = 20 * MS;
    config.wait_notification_timeout = 100 * MS;
    let client = WoopsaClient::new(start(root, config).await).unwrap();
    let client = client.with_request_timeout(800 * MS);
    let mut channel = SubscriptionChannel::create(&client, 5).await.unwrap();
    channel.register("Hanging", MS, MS).await.unwrap();
    let alarm = channel.register("Alarm", MS, MS).await.unwrap();
    hangs.store(true, Ordering::SeqCst);
    tokio::time::sleep(600 * MS).await;
    let alarm_arrives = async {
        loop {
            match channel.wait_notifications().await {
                Ok(batch) if batch.iter().any(|n| n["SubscriptionId"] == alarm) => return,
                Ok(_) | Err(WoopsaError::NotificationsLost(_)) => {}
                Err(error) => panic!("{error}"),
            }
        }
    };
    let arrived = tokio::time::timeout(Duration::from_secs(4), alarm_arrives).await;
    assert!(arrived.is_ok());
}
