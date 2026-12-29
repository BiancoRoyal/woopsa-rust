//! What an adversarial review has found: stopping, broken sensors, simultaneous
//! commands, hostile clients, servers and gateways.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicUsize, Ordering::SeqCst};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use woopsa::client::{SubscriptionChannel, WoopsaClient};
use woopsa::machinery::*;
use woopsa::node::{MethodMeta, PropertyMeta, WoopsaNode};
use woopsa::server::{
    AuthConfig, ServerLimits, SubscriptionConfig, allow_origins, build_router, serve_http,
    serve_http_with, serve_tls_with,
};
use woopsa::{WoopsaError, WoopsaObject, WoopsaValue, WoopsaValueType as Type};

const MS: Duration = Duration::from_millis(1);

async fn start(root: WoopsaObject) -> (String, tokio::task::JoinHandle<std::io::Result<()>>) {
    let (_s, router) = build_router(root, SubscriptionConfig::default(), true, true);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/woopsa", listener.local_addr().unwrap());
    (base, tokio::spawn(serve_http(listener, router)))
}

fn plant(machine: Machine) -> WoopsaObject {
    let mut root = WoopsaObject::root();
    root.add_item(Arc::new(machines([machine])));
    root
}

fn press() -> Machine {
    Machine::new("P", &Identification::default()).unwrap()
}

/// Reads whole requests on keep-alive connections; `None` closes without answer.
async fn fake(answer: impl Fn(&str) -> Option<String> + Send + Sync + 'static) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/woopsa", listener.local_addr().unwrap());
    let answer = Arc::new(answer);
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let answer = Arc::clone(&answer);
            tokio::spawn(async move {
                let mut data = Vec::new();
                loop {
                    let text = String::from_utf8_lossy(&data).to_string();
                    if let Some(end) = text.find("\r\n\r\n") {
                        let length = (text.to_lowercase().split("content-length: ").nth(1))
                            .and_then(|t| t.split("\r\n").next()?.parse::<usize>().ok())
                            .unwrap_or(0);
                        if data.len() >= end + 4 + length {
                            data.drain(..end + 4 + length);
                            let Some(a) = answer(&text) else { return };
                            if stream.write_all(a.as_bytes()).await.is_err() {
                                return;
                            }
                            continue;
                        }
                    }
                    if stream.read_buf(&mut data).await.unwrap_or(0) == 0 {
                        return;
                    }
                }
            });
        }
    });
    base
}

fn http(status: &str, body: &str) -> String {
    format!(
        "HTTP/1.1 {status}\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    )
}

fn json(value: &str, value_type: &str) -> String {
    http(
        "200 OK",
        &format!(r#"{{"Value":{value},"Type":"{value_type}"}}"#),
    )
}

fn position() -> (Arc<AtomicI64>, WoopsaObject) {
    let position = Arc::new(AtomicI64::new(0));
    let (r, w) = (position.clone(), position.clone());
    let mut root = WoopsaObject::root();
    root.add_property(
        "Position",
        Type::Integer,
        Box::new(move || r.load(SeqCst).into()),
        Box::new(move |v| {
            w.store(v.as_i64()?, SeqCst);
            Ok(v)
        }),
    );
    (position, root)
}

/// Neither over HTTP nor over HTTPS.
#[tokio::test(flavor = "multi_thread")]
async fn a_stopped_server_executes_no_commands() {
    let (key, certificate) = woopsa::server::generate_self_signed_cert(&["127.0.0.1"]).unwrap();
    for tls in [false, true] {
        let (position, root) = position();
        let (_s, router) = build_router(root, SubscriptionConfig::default(), true, true);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let (key, chain) = (key.clone(), certificate.clone());
        let server = tokio::spawn(async move {
            if tls {
                woopsa::server::serve_tls(listener, router, key.as_bytes(), chain.as_bytes()).await
            } else {
                serve_http(listener, router).await
            }
        });
        let scheme = if tls { "https" } else { "http" };
        let client = WoopsaClient::new(format!("{scheme}://{address}/woopsa")).unwrap();
        let client = client
            .with_root_certificate(certificate.as_bytes())
            .unwrap();
        client.write("Position", &1.into()).await.unwrap();
        // with a connection of its own
        let other = client.clone().without_proxy().unwrap();
        let mut channel = SubscriptionChannel::create(&other, 10).await.unwrap();
        let waiting = tokio::spawn(async move { channel.wait_notifications().await.map(|_| ()) });
        tokio::time::sleep(100 * MS).await;
        server.abort();
        assert!(server.await.unwrap_err().is_cancelled());
        tokio::time::sleep(100 * MS).await;
        for i in 2..10 {
            assert!(client.write("Position", &i.into()).await.is_err());
        }
        assert_eq!(position.load(SeqCst), 1);
        assert!(!waiting.is_finished(), "it tries to reconnect");
        waiting.abort();
    }
}

/// They do not count for the limit of all job orders.
#[tokio::test(flavor = "multi_thread")]
async fn comments_cannot_fill_the_memory() {
    let jobs = Arc::new(JobManagement::default());
    let (base, _server) = start(plant(press().with_jobs(jobs.clone()))).await;
    let client = WoopsaClient::new(base).unwrap();
    let press = MachineClient::new(&client, "Machines/P");
    let comment = [LocalizedText::new("en", "x".repeat(1_900_000))];
    for i in 0..30 {
        let order = JobOrder::new(format!("{i}"));
        assert!(
            press
                .submit(OrderCommand::StoreAndStart, &order, &[])
                .await
                .unwrap()
                .is_success()
        );
        assert!(
            press
                .control(ControlCommand::Abort, &format!("{i}"), &comment)
                .await
                .unwrap()
                .is_success()
        );
    }
    let kept: usize = jobs
        .job_responses()
        .unwrap()
        .iter()
        .map(|r| r.to_json().to_string().len())
        .sum();
    assert!(kept < 100_000, "{kept} bytes");
    assert_eq!(press.job_responses().await.unwrap().len(), 30);
}

/// Two clients change a setpoint at the same time.
#[tokio::test(flavor = "multi_thread")]
async fn the_published_setpoint_is_that_of_the_device() {
    let device = Arc::new(Mutex::new(0.0));
    let d = device.clone();
    let turn = AtomicUsize::new(0);
    let value = ProcessValue::new("T", EuInformation::default(), Range::new(0.0, 1000.0))
        .unwrap()
        .with_setpoint(0.0)
        .unwrap()
        .with_setpoint_writer(move |v| {
            *d.lock().unwrap() = v; // the device takes it …
            // … and its confirmation needs a while on the fieldbus
            std::thread::sleep(Duration::from_millis(
                [4, 1, 3, 0][turn.fetch_add(1, SeqCst) % 4],
            ));
            Ok(v)
        })
        .unwrap();
    let value = Arc::new(value);
    let (base, _server) = start(plant(press().with_process_value("T", &value).unwrap())).await;
    let client = WoopsaClient::new(base).unwrap();
    let mut wrong = 0;
    for i in 0..100 {
        let (a, b) = (
            MachineClient::new(&client, "Machines/P"),
            MachineClient::new(&client, "Machines/P"),
        );
        let (a, b) = tokio::join!(
            a.set_setpoint("T", f64::from(2 * i + 1) / 2.0),
            b.set_setpoint("T", f64::from(2 * i + 2) / 2.0)
        );
        a.unwrap();
        b.unwrap();
        if value.setpoint() != Some(*device.lock().unwrap()) {
            wrong += 1;
        }
    }
    assert_eq!(wrong, 0);
}

/// Metadata of the folder `Results`.
#[tokio::test(flavor = "multi_thread")]
async fn metadata_of_many_results_is_quick() {
    let mut last = Duration::ZERO;
    for n in [20_000] {
        let results = Arc::new(ResultStore::new(n));
        for i in 0..n {
            results.add(ResultData::new(i.to_string(), vec![])).unwrap();
        }
        let (base, _server) = start(plant(press().with_results(results))).await;
        let client = WoopsaClient::new(base).unwrap();
        let started = Instant::now();
        let meta = client
            .meta("Machines/P/MachineryBuildingBlocks/ResultManagement/Results")
            .await;
        last = started.elapsed();
        assert_eq!(meta.unwrap()["Properties"].as_array().unwrap().len(), n);
    }
    assert!(last < Duration::from_secs(2));
}

/// One server for two runtimes; the one that started first ends.
#[test]
fn subscriptions_survive_the_end_of_another_runtime() {
    let n = Arc::new(AtomicI64::new(0));
    let c = n.clone();
    let mut root = WoopsaObject::root();
    root.add_property_readonly(
        "N",
        Type::Integer,
        Box::new(move || c.fetch_add(1, SeqCst).into()),
    );
    let mut config = SubscriptionConfig::default();
    config.channel_lifetime = 300 * MS;
    config.channel_lifetime_check_interval = 50 * MS;
    config.max_channels = 3;
    let (state, router) = build_router(root, config, true, true);
    let (a, b) = (
        tokio::runtime::Runtime::new().unwrap(),
        tokio::runtime::Runtime::new().unwrap(),
    );
    let serve = |rt: &tokio::runtime::Runtime| {
        rt.block_on(async {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let base = format!("http://{}/woopsa", listener.local_addr().unwrap());
            tokio::spawn(serve_http(listener, router.clone()));
            base
        })
    };
    let (base_a, base_b) = (serve(&a), serve(&b));
    let app = tokio::runtime::Runtime::new().unwrap();
    app.block_on(async {
        let first = WoopsaClient::new(base_a).unwrap();
        let mut first = SubscriptionChannel::create(&first, 100).await.unwrap();
        first.register("/N", 10 * MS, 10 * MS).await.unwrap();
        let client = WoopsaClient::new(base_b).unwrap();
        let mut second = SubscriptionChannel::create(&client, 100).await.unwrap();
        second.register("/N", 10 * MS, 10 * MS).await.unwrap();
        for _ in 0..5 {
            assert!(!second.wait_notifications().await.unwrap().is_empty());
        }
        a.shutdown_background();
        tokio::time::sleep(100 * MS).await;
        let _ = second.wait_notifications().await;
        let mut answers = Vec::new();
        for _ in 0..2 {
            answers.push(second.wait_notifications().await.map(|b| b.len()));
        }
        drop((first, second));
        tokio::time::sleep(Duration::from_secs(1)).await; // lifetime 0.3 s
        let mut opened = Vec::new();
        for _ in 0..3 {
            opened.push(
                state
                    .subscription
                    .create_channel(5)
                    .map_err(|e| e.to_string()),
            );
        }
        assert!(
            opened.iter().all(Result::is_ok),
            "expired channels are never removed"
        );
        assert!(
            answers.iter().any(|a| !matches!(a, Ok(0))),
            "silence without an error"
        );
    });
}

/// A method `Slow` that waits for permission, and a property `Position`.
fn slow_machine() -> (
    Arc<AtomicI64>,
    Arc<AtomicBool>,
    Arc<AtomicBool>,
    WoopsaObject,
) {
    let (position, mut root) = position();
    let (running, go_on) = (
        Arc::new(AtomicBool::new(false)),
        Arc::new(AtomicBool::new(false)),
    );
    let (r, g) = (running.clone(), go_on.clone());
    root.add_method(
        "Slow",
        Type::Integer,
        vec![],
        Arc::new(move |_| {
            r.store(true, SeqCst);
            wait_for(&g);
            Ok(1.into())
        }),
    );
    (position, running, go_on, root)
}

/// Not for ever, so that a failed test ends.
fn wait_for(permission: &AtomicBool) {
    let started = Instant::now();
    while !permission.load(SeqCst) && started.elapsed() < Duration::from_secs(12) {
        std::thread::sleep(MS);
    }
}

async fn until(done: &AtomicBool) {
    while !done.load(SeqCst) {
        tokio::time::sleep(MS).await;
    }
}

/// Only the command that is just running is completed.
#[tokio::test(flavor = "multi_thread")]
async fn a_stopped_server_does_not_go_on_with_a_multi_request() {
    let (position, running, go_on, root) = slow_machine();
    let (base, server) = start(root).await;
    let client = WoopsaClient::new(base).unwrap();
    let requests = serde_json::json!([
        {"Id": 1, "Verb": "write", "Path": "/Position", "Value": 1},
        {"Id": 2, "Verb": "invoke", "Path": "/Slow"},
        {"Id": 3, "Verb": "write", "Path": "/Position", "Value": 2},
    ]);
    let request = tokio::spawn(async move { client.multi_request(requests).await });
    until(&running).await;
    server.abort();
    assert!(request.await.unwrap().is_err());
    go_on.store(true, SeqCst);
    tokio::time::sleep(200 * MS).await;
    assert_eq!(position.load(SeqCst), 1);
}

/// Otherwise the machine would move minutes after the operator has given up.
#[test]
fn a_command_whose_client_has_gone_is_not_begun() {
    let server = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .max_blocking_threads(1)
        .build()
        .unwrap();
    let (position, running, go_on, root) = slow_machine();
    let (base, _server) = server.block_on(start(root));
    let runtime = tokio::runtime::Runtime::new().unwrap();
    runtime.block_on(async {
        let client = WoopsaClient::new(base).unwrap();
        let slow = client.clone();
        let slow = tokio::spawn(async move { slow.invoke("Slow", &HashMap::new()).await });
        until(&running).await;
        let hasty = client.clone().with_request_timeout(200 * MS);
        assert!(hasty.write("Position", &1.into()).await.is_err());
        tokio::time::sleep(100 * MS).await;
        go_on.store(true, SeqCst);
        slow.await.unwrap().unwrap();
        assert_eq!(client.read("Position").await.unwrap().as_i64().unwrap(), 0);
        client.write("Position", &2.into()).await.unwrap();
    });
    assert_eq!(position.load(SeqCst), 2);
}

/// Setpoints must neither pile up nor be applied when nobody expects it.
#[tokio::test(flavor = "multi_thread")]
async fn a_device_that_hangs_refuses_further_setpoints() {
    let go_on = Arc::new(AtomicBool::new(false));
    let applied = Arc::new(Mutex::new(Vec::new()));
    let (g, a) = (go_on.clone(), applied.clone());
    let value = ProcessValue::new("T", EuInformation::default(), Range::new(0.0, 10.0)).unwrap();
    let value = value
        .with_setpoint(0.0)
        .unwrap()
        .with_setpoint_writer(move |v| {
            a.lock().unwrap().push(v);
            wait_for(&g);
            Ok(v)
        });
    let machine = press()
        .with_process_value("T", &Arc::new(value.unwrap()))
        .unwrap();
    let (base, _server) = start(plant(machine)).await;
    let client = WoopsaClient::new(base).unwrap();
    let machine = MachineClient::new(&client, "Machines/P");
    let first = {
        let m = machine.clone();
        tokio::spawn(async move { m.set_setpoint("T", 1.0).await })
    };
    while applied.lock().unwrap().is_empty() {
        tokio::time::sleep(MS).await;
    }
    let second = tokio::time::timeout(Duration::from_secs(8), machine.set_setpoint("T", 2.0));
    let error = second
        .await
        .expect("an answer in time")
        .unwrap_err()
        .to_string();
    assert!(error.contains("busy"), "{error}");
    go_on.store(true, SeqCst);
    first.await.unwrap().unwrap();
    machine.set_setpoint("T", 3.0).await.unwrap();
    assert_eq!(*applied.lock().unwrap(), [1.0, 3.0]);
}

/// Some servers and gateways of other makers answer `Null` instead of an error.
#[tokio::test]
async fn null_is_a_missing_value() {
    let base = fake(|r| {
        let line = r.lines().next().unwrap();
        Some(if line.contains("/meta/") {
            http("200 OK", r#"{"Items":["AnalogSignal"]}"#)
        } else if line.contains("Status") {
            json("0", "Integer")
        } else if line.contains("SignalTag") {
            json("\"T\"", "Text")
        } else if line.contains("AnalogSignal/Value") {
            json("null", "Null")
        } else {
            json("null", "JsonData")
        })
    })
    .await;
    let client = WoopsaClient::new(base).unwrap();
    let reading = MachineClient::new(&client, "Machines/P")
        .process_value("T")
        .await;
    assert_eq!(reading.unwrap().value, None);
}

/// Preview an order, then begin it, while a client updates it.
#[test]
fn begin_returns_the_order_that_was_begun() {
    let jobs = JobManagement::default();
    let mut order = JobOrder::new("4711");
    order.priority = Some(1);
    assert!(
        jobs.submit(OrderCommand::StoreAndStart, order.clone(), vec![])
            .unwrap()
            .is_success()
    );
    let seen = jobs.next().unwrap();
    order.priority = Some(2);
    assert!(
        jobs.submit(OrderCommand::Update, order.clone(), vec![])
            .unwrap()
            .is_success()
    );
    assert_ne!(seen, order);
    assert_eq!(jobs.set_prepared("4711", Substate::Loaded).unwrap(), order);
    assert_eq!(jobs.begin("4711").unwrap(), order);
}

/// A sensor breaks, and works again.
#[tokio::test(flavor = "multi_thread")]
async fn subscribers_learn_that_a_value_is_not_known() {
    let value = ProcessValue::new("T", EuInformation::default(), Range::new(0.0, 100.0)).unwrap();
    let value = Arc::new(value);
    let mut root = plant(press().with_process_value("T", &value).unwrap());
    let panics = Arc::new(AtomicBool::new(false));
    let p = panics.clone();
    root.add_property_readonly(
        "Panics",
        Type::Integer,
        Box::new(move || {
            assert!(!p.load(SeqCst), "broken");
            7.into()
        }),
    );
    let (base, _server) = start(root).await;
    let client = WoopsaClient::new(base).unwrap();
    let mut channel = SubscriptionChannel::create(&client, 100).await.unwrap();
    let path = "/Machines/P/MachineryBuildingBlocks/Monitoring/Process/T/AnalogSignal/Value";
    let t = channel.register(path, 10 * MS, 10 * MS).await.unwrap();
    channel.register("/Panics", 10 * MS, 10 * MS).await.unwrap();
    let mut next = async || {
        let mut seen = HashMap::new();
        while seen.len() < 2 {
            for n in channel.wait_notifications().await.unwrap() {
                let is_t = n["SubscriptionId"] == t;
                seen.insert(
                    is_t,
                    (n["Value"]["Value"].clone(), n["Value"]["Type"].clone()),
                );
            }
        }
        (seen[&true].clone(), seen[&false].clone())
    };
    let null = (serde_json::Value::Null, "Null".into());
    let (t, other) = next().await;
    assert_eq!((t, other), (null.clone(), (7.into(), "Integer".into())));
    value.set(21.5).unwrap();
    panics.store(true, SeqCst);
    assert_eq!(next().await, ((21.5.into(), "Real".into()), null.clone()));
    value.clear();
    panics.store(false, SeqCst);
    assert_eq!(next().await, (null, (7.into(), "Integer".into())));
}

/// Objects created on demand, whose destructor is user code.
struct Dynamic;
struct Device {
    slow: bool,
}
impl Drop for Device {
    fn drop(&mut self) {
        if DROPS.load(SeqCst) {
            if self.slow {
                std::thread::sleep(Duration::from_secs(1));
            } else {
                panic!("cannot close the device");
            }
        }
    }
}
static DROPS: AtomicBool = AtomicBool::new(false);
macro_rules! rest {
    () => {
        fn method_names(&self) -> Vec<String> {
            vec![]
        }
        fn method_meta(&self, _: &str) -> Option<MethodMeta> {
            None
        }
        fn invoke_method(
            &self,
            n: &str,
            _: &HashMap<String, WoopsaValue>,
        ) -> Result<WoopsaValue, WoopsaError> {
            Err(WoopsaError::not_found(n))
        }
        fn write_property(&self, n: &str, _: WoopsaValue) -> Result<WoopsaValue, WoopsaError> {
            Err(WoopsaError::not_found(n))
        }
    };
}
impl WoopsaNode for Dynamic {
    fn name(&self) -> &str {
        "Dynamic"
    }
    fn item_names(&self) -> Vec<String> {
        vec!["Slow".into(), "Panics".into()]
    }
    fn item(&self, n: &str) -> Option<Arc<dyn WoopsaNode>> {
        Some(Arc::new(Device { slow: n == "Slow" }))
    }
    fn property_names(&self) -> Vec<String> {
        vec![]
    }
    fn property_meta(&self, _: &str) -> Option<PropertyMeta> {
        None
    }
    fn read_property(&self, n: &str) -> Result<WoopsaValue, WoopsaError> {
        Err(WoopsaError::not_found(n))
    }
    rest!();
}
impl WoopsaNode for Device {
    fn name(&self) -> &str {
        "Device"
    }
    fn item_names(&self) -> Vec<String> {
        vec![]
    }
    fn item(&self, _: &str) -> Option<Arc<dyn WoopsaNode>> {
        None
    }
    fn property_names(&self) -> Vec<String> {
        vec!["V".into()]
    }
    fn property_meta(&self, n: &str) -> Option<PropertyMeta> {
        Some(PropertyMeta {
            name: n.into(),
            value_type: Type::Integer,
            read_only: true,
        })
    }
    fn read_property(&self, _: &str) -> Result<WoopsaValue, WoopsaError> {
        Ok(1.into())
    }
    rest!();
}

#[tokio::test(flavor = "multi_thread")]
async fn destructors_do_not_run_with_the_lock_held() {
    let mut root = WoopsaObject::root();
    root.add_item(Arc::new(Dynamic));
    let (base, _server) = start(root).await;
    let client = WoopsaClient::new(base).unwrap();
    let hour = Duration::from_secs(3600);
    let mut channel = SubscriptionChannel::create(&client, 10).await.unwrap();
    let slow = channel
        .register("/Dynamic/Slow/V", hour, hour)
        .await
        .unwrap();
    let panics = channel
        .register("/Dynamic/Panics/V", hour, hour)
        .await
        .unwrap();
    DROPS.store(true, SeqCst);
    let ending = tokio::spawn(async move {
        let r = channel.unregister(slow).await;
        (channel, r)
    });
    tokio::time::sleep(200 * MS).await;
    let started = Instant::now();
    SubscriptionChannel::create(&client, 5).await.unwrap();
    let blocked = started.elapsed();
    let (mut channel, _) = ending.await.unwrap();
    let _ = channel.unregister(panics).await;
    let after = SubscriptionChannel::create(&client, 5).await.map(|_| ());
    DROPS.store(false, SeqCst);
    assert!(after.is_ok(), "no client can subscribe any more");
    assert!(blocked < 500 * MS);
}

/// Longest time for which the only worker of this runtime was not available
/// during `work`.
async fn longest_stall<T>(work: impl Future<Output = T>) -> (Duration, T) {
    let longest = Arc::new(Mutex::new(Duration::ZERO));
    let l = longest.clone();
    let ticker = tokio::spawn(async move {
        loop {
            let started = Instant::now();
            tokio::time::sleep(5 * MS).await;
            let mut longest = l.lock().unwrap();
            *longest = longest.max(started.elapsed());
        }
    });
    tokio::time::sleep(20 * MS).await;
    let result = work.await;
    tokio::time::sleep(20 * MS).await;
    ticker.abort();
    let longest = *longest.lock().unwrap();
    (longest, result)
}

/// Neither masses of unknown ids nor any other large answer may stop the other
/// tasks of the program, and time limits must hold.
#[test]
fn large_answers_do_not_block_the_runtime() {
    let entries: Vec<String> = (10..400_010)
        .map(|i| format!(r#"{{"SubscriptionId":{i}}}"#))
        .collect();
    let large = format!("[{}]", entries.join(","));
    let batch = json(&large, "JsonData");
    let elsewhere = tokio::runtime::Runtime::new().unwrap();
    let base = elsewhere.block_on(fake(move |request| {
        Some(
            if ["/WaitNotification", "/Large", "/MultiRequest"]
                .iter()
                .any(|path| request.contains(path))
            {
                batch.clone()
            } else {
                json("1", "Integer")
            },
        )
    }));
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let client = WoopsaClient::new(base).unwrap();
        let mut channel = SubscriptionChannel::create(&client, 5).await.unwrap();
        let started = Instant::now();
        let (stall, _) = longest_stall(tokio::time::timeout(
            Duration::from_secs(1),
            channel.wait_notifications(),
        ))
        .await;
        assert!(stall < 300 * MS, "unknown ids: {stall:?}");
        assert!(started.elapsed() < 1500 * MS, "{:?}", started.elapsed());

        let (stall, value) = longest_stall(client.read("Large")).await;
        assert_eq!(value.unwrap().as_text().len(), large.len());
        assert!(stall < 300 * MS, "read: {stall:?}");
        let requests = serde_json::json!([{"Id": 1, "Verb": "read", "Path": "/Large"}]);
        let large = client.clone();
        let (stall, answers) = longest_stall(large.multi_request(requests)).await;
        assert_eq!(answers.unwrap().len(), 400_000);
        assert!(stall < 300 * MS, "MultiRequest: {stall:?}");
    });
}

/// "JsonData: JSON object, array or any other valid JSON construct."
#[tokio::test]
async fn text_that_is_not_json_is_refused() {
    let written = Arc::new(Mutex::new(WoopsaValue::from_json_value(0.into()).unwrap()));
    let (r, w) = (written.clone(), written.clone());
    let mut root = WoopsaObject::root();
    root.add_property(
        "Recipe",
        Type::JsonData,
        Box::new(move || r.lock().unwrap().clone()),
        Box::new(move |v| {
            *w.lock().unwrap() = v.clone();
            Ok(v)
        }),
    );
    let argument = woopsa::node::ArgumentInfo {
        name: "Data".into(),
        value_type: Type::JsonData,
    };
    root.add_method(
        "Echo",
        Type::JsonData,
        vec![argument],
        Arc::new(|arguments: &HashMap<String, WoopsaValue>| Ok(arguments["Data"].clone())),
    );
    let (base, _server) = start(root).await;
    let client = WoopsaClient::new(base).unwrap();
    for text in ["", "{", "abc", "[1,]", "{} {}", "NaN", "'a'"] {
        let value = WoopsaValue::new_unchecked(text, Type::JsonData);
        let error = client.write("Recipe", &value).await.unwrap_err();
        assert!(
            matches!(error, WoopsaError::InvalidOperation(_)),
            "{text}: {error}"
        );
        let arguments = HashMap::from([("Data".to_string(), value)]);
        let error = client.invoke("Echo", &arguments).await.unwrap_err();
        assert!(
            matches!(error, WoopsaError::InvalidOperation(_)),
            "{text}: {error}"
        );
    }
    assert_eq!(written.lock().unwrap().as_text(), "0");
    // Embedded, a value is JSON already; JSON as text is accepted, too.
    for (sent, expected) in [
        (serde_json::json!("abc"), serde_json::json!("abc")),
        (serde_json::json!(null), serde_json::json!(null)),
        (
            serde_json::json!({"a": [1, "ü"]}),
            serde_json::json!({"a": [1, "ü"]}),
        ),
        (serde_json::json!("{\"a\":1}"), serde_json::json!({"a": 1})),
    ] {
        let request = serde_json::json!([
            {"Id": 1, "Verb": "write", "Path": "/Recipe", "Value": sent},
            {"Id": 2, "Verb": "invoke", "Path": "/Echo", "Arguments": {"Data": sent}},
        ]);
        let answers = client.multi_request(request).await.unwrap();
        assert_eq!(answers[0]["Result"]["Value"], expected, "{answers:?}");
        assert_eq!(answers[1]["Result"]["Value"], expected, "{answers:?}");
        assert_eq!(written.lock().unwrap().as_json().unwrap(), expected);
    }
}

fn nested(levels: usize) -> String {
    format!("{}{}", "[".repeat(levels), "]".repeat(levels))
}

/// One deeply nested JsonData value, written by a client, against all others.
#[tokio::test]
async fn a_nested_value_does_not_block_a_channel() {
    let recipe = Arc::new(std::sync::Mutex::new(WoopsaValue::new_unchecked(
        "[]",
        Type::JsonData,
    )));
    let count = Arc::new(AtomicUsize::new(0));
    let mut root = WoopsaObject::root();
    let (r, w, c) = (recipe.clone(), recipe.clone(), count);
    root.add_property(
        "Recipe",
        Type::JsonData,
        Box::new(move || r.lock().unwrap().clone()),
        Box::new(move |v| {
            *w.lock().unwrap() = v.clone();
            Ok(v)
        }),
    );
    root.add_property_readonly(
        "Count",
        Type::Integer,
        Box::new(move || (c.fetch_add(1, SeqCst) as i64).into()),
    );
    let (base, _server) = start(root).await;
    let client = WoopsaClient::new(base).unwrap();
    let mut channel = SubscriptionChannel::create(&client, 10_000).await.unwrap();
    channel.register("/Recipe", 20 * MS, 20 * MS).await.unwrap();
    channel.register("/Count", 20 * MS, 20 * MS).await.unwrap();
    assert!(!channel.wait_notifications().await.unwrap().is_empty());
    // A client cannot write it, a getter may return it nevertheless.
    let deep = WoopsaValue::new_unchecked(nested(101), Type::JsonData);
    let error = client.write("/Recipe", &deep).await.unwrap_err();
    assert!(error.to_string().contains("levels"), "{error}");
    client
        .write(
            "/Recipe",
            &WoopsaValue::new_unchecked(nested(100), Type::JsonData),
        )
        .await
        .unwrap();
    client.read("/Recipe").await.unwrap();
    let mut good = 0;
    let started = Instant::now();
    while started.elapsed() < Duration::from_secs(1) {
        good += channel.wait_notifications().await.unwrap().len();
    }
    assert!(good > 10, "{good}");
    *recipe.lock().unwrap() = WoopsaValue::new_unchecked(nested(120), Type::JsonData);
    client.read("/Recipe").await.unwrap();
    let mut deepest = false;
    while !deepest {
        let batch = channel.wait_notifications().await.unwrap();
        deepest = batch
            .iter()
            .any(|n| n["Value"]["Value"].to_string().len() == 240);
    }
    *recipe.lock().unwrap() = WoopsaValue::new_unchecked(nested(121), Type::JsonData);
    assert!(
        client
            .read("/Recipe")
            .await
            .unwrap_err()
            .to_string()
            .contains("levels")
    );
    let mut values = Vec::new();
    while !values.contains(&serde_json::Value::from("Null")) {
        let batch = channel.wait_notifications().await.unwrap();
        values.extend(batch.iter().map(|n| n["Value"]["Type"].clone()));
    }
}

/// From a server that does not prevent it.
#[tokio::test]
async fn an_unreadable_batch_is_given_up() {
    let registered = Arc::new(AtomicUsize::new(0));
    let r = registered.clone();
    let deep = json(
        &format!(r#"[{{"Id":1,"SubscriptionId":1,"Value":{}}}]"#, nested(125)),
        "JsonData",
    );
    let good = json(
        r#"[{"Id":2,"SubscriptionId":2,"Value":{"Value":5,"Type":"Integer"}}]"#,
        "JsonData",
    );
    let base = fake(move |request| {
        Some(if request.contains("/RegisterSubscription") {
            json(&(r.fetch_add(1, SeqCst) + 1).to_string(), "Integer")
        } else if request.contains("/WaitNotification") {
            if r.load(SeqCst) == 1 {
                deep.clone()
            } else {
                good.clone()
            }
        } else {
            json("1", "Integer")
        })
    })
    .await;
    let client = WoopsaClient::new(base).unwrap();
    let mut channel = SubscriptionChannel::create(&client, 5).await.unwrap();
    channel.register("/A", MS, MS).await.unwrap();
    let error = channel.wait_notifications().await.unwrap_err();
    assert!(
        matches!(error, WoopsaError::NotificationsLost(_)),
        "{error}"
    );
    assert_eq!(
        channel.wait_notifications().await.unwrap()[0]["Value"]["Value"],
        5
    );
}

/// Such a server would otherwise be asked thousands of times per second.
#[tokio::test]
async fn a_server_that_does_not_wait_is_asked_slowly() {
    let base = fake(|request| {
        Some(json(
            if request.contains("/Wait") { "[]" } else { "1" },
            if request.contains("/Wait") {
                "JsonData"
            } else {
                "Integer"
            },
        ))
    })
    .await;
    let client = WoopsaClient::new(base).unwrap();
    let mut channel = SubscriptionChannel::create(&client, 5).await.unwrap();
    let started = Instant::now();
    for _ in 0..5 {
        assert!(channel.wait_notifications().await.unwrap().is_empty());
    }
    assert!(started.elapsed() >= 400 * MS, "{:?}", started.elapsed());
}

/// A line break could forge an entry in a log file.
#[tokio::test]
async fn errors_of_the_server_are_one_short_line() {
    let base = fake(|_| {
        let message = format!("a\\n2027-01-01 ERROR forged{}", "x".repeat(100_000));
        let body = format!(r#"{{"Error":true,"Message":"{message}","Type":"WoopsaException"}}"#);
        Some(http("500 Internal Server Error", &body))
    })
    .await;
    let error = WoopsaClient::new(base)
        .unwrap()
        .read("X")
        .await
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("forged") && !error.contains('\n') && error.len() < 1100,
        "{error}"
    );
    let long = "x".repeat(100_000);
    for (value, value_type, stamp) in [
        ("1", "Integer", format!("a\\nforged{long}")),
        ("1", &*format!("a\\nforged{long}"), "2026-01-01".into()),
        (
            &*format!("\"a\\nforged{long}\""),
            "Integer",
            "2026-01-01".into(),
        ),
    ] {
        let body = format!(r#"{{"Value":{value},"Type":"{value_type}","TimeStamp":"{stamp}"}}"#);
        let base = fake(move |_| Some(http("200 OK", &body))).await;
        let error = WoopsaClient::new(base)
            .unwrap()
            .read("X")
            .await
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("forged") && !error.contains('\n') && error.len() < 1200,
            "{}",
            error.len()
        );
    }
}

/// An error of a gateway is not the statement "the machine has no value".
#[tokio::test]
async fn a_failing_gateway_is_not_a_missing_value() {
    let base = fake(|r| {
        let line = r.lines().next().unwrap();
        Some(if line.contains("/meta/") {
            http(
                "200 OK",
                r#"{"Items":["AnalogSignal","ProcessValueSetpoint"]}"#,
            )
        } else if line.contains("Status") {
            json("0", "Integer")
        } else if line.contains("SignalTag") {
            json("\"T\"", "Text")
        } else if line.contains("Units") || line.contains("EURange") {
            json("null", "JsonData")
        } else if line.contains("AnalogSignal/Value") {
            http("500 Internal Server Error", "<html>proxy exploded")
        } else {
            http("200 OK", "<html>login page</html>")
        })
    })
    .await;
    let client = WoopsaClient::new(base).unwrap();
    let reading = MachineClient::new(&client, "Machines/P")
        .process_value("T")
        .await;
    assert!(reading.is_err(), "HTML from a proxy is reported as `None`");
}

/// The owner of a public name can let it point to the server (DNS rebinding);
/// then `Origin` and `Host` are the same.
#[tokio::test]
async fn a_website_with_a_redirected_name_cannot_write() {
    let (position, root) = position();
    let (_s, open) = build_router(root, SubscriptionConfig::default(), true, true);
    let listed = allow_origins(open.clone(), ["http://plant.example.com"]);
    let protected = AuthConfig::credentials("u", "p").protect(open.clone());
    let write = async |router: &axum::Router, host: &str, value: i64| {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(serve_http(listener, router.clone()));
        let request =
            reqwest::Client::new().post(format!("http://{address}/woopsa/write/Position"));
        let request = request
            .header("Host", host)
            .header("Origin", format!("http://{}", host.trim_end_matches(":80")));
        let request = request.basic_auth("u", Some("p")).form(&[("value", value)]);
        let status = request.send().await.unwrap().status().as_u16();
        server.abort();
        (status, position.load(SeqCst) == value)
    };
    for (i, host) in (1..).zip([
        "127.0.0.1:8080",
        "[::1]:8080",
        "localhost",
        "press-7:80",
        "press.local",
    ]) {
        assert_eq!(write(&open, host, i).await, (200, true), "{host}");
    }
    for (i, host) in (10..).zip([
        "attacker.example.com",
        "127.0.0.1.attacker.com:8080",
        "xlocal.com",
    ]) {
        assert_eq!(write(&open, host, i).await, (400, false), "{host}");
    }
    assert_eq!(write(&listed, "plant.example.com", 20).await, (200, true));
    assert_eq!(
        write(&listed, "attacker.example.com", 21).await,
        (400, false)
    );
    // The browser does not have the credentials for the attacker's name.
    assert_eq!(
        write(&protected, "plant.example.com", 22).await,
        (200, true)
    );
}

/// Over plain HTTP a proxy would receive the command and the credentials.
#[tokio::test]
async fn a_proxy_of_the_environment_can_be_ignored() {
    if let Ok(target) = std::env::var("RESILIENCE_TARGET") {
        let client = WoopsaClient::new(target).unwrap().without_proxy().unwrap();
        client.write("SetPoint", &1.into()).await.unwrap();
        return;
    }
    let hits = [(); 2].map(|()| Arc::new(AtomicUsize::new(0)));
    let mut bases = Vec::new();
    for hits in &hits {
        let hits = hits.clone();
        bases.push(
            fake(move |_| {
                hits.fetch_add(1, SeqCst);
                Some(json("1", "Integer"))
            })
            .await,
        );
    }
    let output = tokio::process::Command::new(std::env::current_exe().unwrap())
        .args(["a_proxy_of_the_environment_can_be_ignored", "--exact"])
        .env("RESILIENCE_TARGET", &bases[0])
        .env("http_proxy", bases[1].trim_end_matches("/woopsa"))
        .env_remove("NO_PROXY")
        .env_remove("no_proxy")
        .output()
        .await
        .unwrap();
    assert!(output.status.success());
    assert_eq!(hits.map(|hits| hits.load(SeqCst)), [1, 0]);
}

/// Each limit can be set, and holds over HTTP and HTTPS.
#[tokio::test(flavor = "multi_thread")]
async fn the_limits_of_a_server_can_be_set() {
    let mut limits = ServerLimits::default();
    limits.max_connections_per_address = 4;
    limits.header_timeout = 700 * MS;
    limits.body_timeout = 300 * MS;
    limits.max_request_size = 1_000;
    let (key, certificate) = woopsa::server::generate_self_signed_cert(&["127.0.0.1"]).unwrap();
    for tls in [false, true] {
        let mut root = WoopsaObject::root();
        root.add_property("Text", Type::Text, Box::new(|| "".into()), Box::new(Ok));
        let (_s, router) = build_router(root, SubscriptionConfig::default(), true, true);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let (limits, key, chain) = (limits.clone(), key.clone(), certificate.clone());
        let _server = tokio::spawn(async move {
            if tls {
                serve_tls_with(listener, router, key.as_bytes(), chain.as_bytes(), &limits).await
            } else {
                serve_http_with(listener, router, &limits).await
            }
        });
        let scheme = if tls { "https" } else { "http" };
        let client = WoopsaClient::new(format!("{scheme}://{address}/woopsa")).unwrap();
        let client = client
            .with_root_certificate(certificate.as_bytes())
            .unwrap();
        client.write("Text", &"x".repeat(900).into()).await.unwrap();
        let error = client
            .write("Text", &"x".repeat(1_100).into())
            .await
            .unwrap_err();
        assert!(error.to_string().contains("too large"), "{error}");

        // One connection belongs to the client, three are free.
        client.read("Text").await.unwrap();
        let mut silent = Vec::new();
        for _ in 0..3 {
            silent.push(tokio::net::TcpStream::connect(address).await.unwrap());
        }
        tokio::time::sleep(50 * MS).await;
        let mut refused = tokio::net::TcpStream::connect(address).await.unwrap();
        let end = tokio::time::timeout(300 * MS, refused.read(&mut [0; 10])).await;
        assert!(matches!(end.expect("closed at once"), Ok(0) | Err(_)));
        client.read("Text").await.unwrap();
        // The silent ones are closed after a while and make room.
        for stream in &mut silent {
            let end = tokio::time::timeout(2_000 * MS, stream.read(&mut [0; 10])).await;
            assert!(matches!(end.expect("closed in time"), Ok(0) | Err(_)));
        }
        let other = client.clone().without_proxy().unwrap();
        other.read("Text").await.unwrap();
        if !tls {
            let mut stream = tokio::net::TcpStream::connect(address).await.unwrap();
            let head = b"POST /woopsa/write/Text HTTP/1.1\r\nHost: x\r\nContent-Length: 9\r\n\r\nv";
            stream.write_all(head).await.unwrap();
            let mut answer = [0; 200];
            let received = tokio::time::timeout(2_000 * MS, stream.read(&mut answer)).await;
            let received = received.expect("an answer in time").unwrap();
            let answer = String::from_utf8_lossy(&answer[..received]).to_string();
            assert!(
                answer.starts_with("HTTP/1.1 400") && answer.contains("in time"),
                "{answer}"
            );
        }
    }
}

/// The interval that a client asks for can be slowed down.
#[tokio::test(flavor = "multi_thread")]
async fn the_shortest_interval_can_be_set() {
    for (least, expected) in [(5 * MS, 50..=210), (100 * MS, 5..=12)] {
        let count = Arc::new(AtomicI64::new(0));
        let c = count.clone();
        let mut root = WoopsaObject::root();
        root.add_property_readonly(
            "Count",
            Type::Integer,
            Box::new(move || c.fetch_add(1, SeqCst).into()),
        );
        let mut config = SubscriptionConfig::default();
        config.min_interval = least;
        let (_s, router) = build_router(root, config, true, true);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}/woopsa", listener.local_addr().unwrap());
        let _server = tokio::spawn(serve_http(listener, router));
        let client = WoopsaClient::new(base).unwrap();
        let mut channel = SubscriptionChannel::create(&client, 1_000).await.unwrap();
        channel.register("/Count", MS, MS).await.unwrap();
        tokio::time::sleep(1_000 * MS).await;
        let readings = count.load(SeqCst);
        assert!(expected.contains(&readings), "{least:?}: {readings}");
    }
}

#[test]
fn the_size_of_all_job_orders_can_be_set() {
    let jobs = JobManagement::default().with_max_size(1_000);
    let store = |id: &str| {
        jobs.submit(OrderCommand::Store, JobOrder::new(id), vec![])
            .unwrap()
    };
    assert!(store(&"a".repeat(500)).is_success());
    assert_eq!(store(&"b".repeat(500)), ReturnStatus::UNABLE_TO_ACCEPT);
    assert!(store("c").is_success());
}

/// "No limit" must not overflow any clock.
#[tokio::test(flavor = "multi_thread")]
async fn limits_can_be_as_large_as_possible() {
    let mut limits = ServerLimits::default();
    limits.max_connections = usize::MAX;
    limits.max_connections_per_address = usize::MAX;
    limits.max_request_size = usize::MAX;
    limits.header_timeout = Duration::MAX;
    limits.body_timeout = Duration::MAX;
    limits.write_timeout = Duration::MAX;
    let mut root = WoopsaObject::root();
    root.add_property("Text", Type::Text, Box::new(|| "x".into()), Box::new(Ok));
    let (_s, router) = build_router(root, SubscriptionConfig::default(), true, true);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/woopsa", listener.local_addr().unwrap());
    let _server = tokio::spawn(async move { serve_http_with(listener, router, &limits).await });
    let client = WoopsaClient::new(base).unwrap();
    client.write("Text", &"y".into()).await.unwrap();
    assert_eq!(client.read("Text").await.unwrap().as_text(), "x");
}
