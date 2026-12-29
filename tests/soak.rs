//! Everything at once, for as long as wanted: many subscriptions, a large
//! object model, interrupted connections, clients that disappear without a
//! word, attackers, and a machine that works. Half of the clients use TLS and a
//! password. Every value is checked, and memory, tasks and processor time must
//! not grow.
//!
//! ```sh
//! WOOPSA_SOAK_SECONDS=3600 cargo test --release --all-features --test soak -- --nocapture
//! ```
//!
//! Below 60 seconds (default: 10) growth is shown but not judged, and processor
//! time below 10 minutes, because other programs disturb it.

use std::alloc::{GlobalAlloc, Layout, System};
use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering::Relaxed};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::runtime::Runtime;
use tokio::task::JoinSet;
use woopsa::client::{SubscriptionChannel, WoopsaClient, parse_value_envelope};
use woopsa::machinery::{
    ControlCommand, Current, Identification, JobManagement, JobOrder, Machine, MachineClient,
    MachineryItemState, OrderCommand, ResultData, ResultStore, ReturnStatus, machines,
};
use woopsa::node::ArgumentInfo;
use woopsa::server::{
    AuthConfig, SubscriptionConfig, build_router, generate_self_signed_cert, serve_http, serve_tls,
};
use woopsa::{WoopsaError, WoopsaObject, WoopsaValue, WoopsaValueType};

const MS: Duration = Duration::from_millis(1);
/// Clients that keep their subscriptions; every second one over connections
/// that break again and again, and half of them with TLS and a password.
const CLIENTS: usize = 10;
const SUBSCRIPTIONS: usize = 50;
/// Objects and properties that nobody subscribes to.
const OBJECTS: usize = 200;
const PROPERTIES: usize = 50;

/// Counts what is allocated: exact, unlike the memory the system reports.
struct Counting;

static ALLOCATED: AtomicI64 = AtomicI64::new(0);

// SAFETY: every call is passed on unchanged to the allocator of the system.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        ALLOCATED.fetch_add(layout.size() as i64, Relaxed);
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
        ALLOCATED.fetch_sub(layout.size() as i64, Relaxed);
        unsafe { System.dealloc(pointer, layout) }
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

#[derive(Default)]
struct Figures {
    values: AtomicU64,
    requests: AtomicU64,
    channels: AtomicU64,
    jobs: AtomicU64,
    interruptions: AtomicU64,
    attacks: AtomicU64,
    /// Losses that the client reported, as it has to.
    losses: AtomicU64,
}

/// Processor time of this process in seconds, where `ps` exists.
fn processor_time() -> Option<f64> {
    let id = std::process::id().to_string();
    let mut command = std::process::Command::new("ps");
    let output = command.args(["-o", "time=", "-p", &id]).output().ok()?;
    let text = String::from_utf8(output.stdout).ok()?;
    let (days, time) = text.trim().split_once('-').unwrap_or(("0", text.trim()));
    let time = time.split(':').try_fold(0.0, |sum, part| {
        part.parse::<f64>().ok().map(|part| sum * 60.0 + part)
    })?;
    Some(days.parse::<f64>().ok()? * 86_400.0 + time)
}

fn object_model(jobs: &Arc<JobManagement>, results: &Arc<ResultStore>) -> WoopsaObject {
    let mut root = WoopsaObject::root();
    for client in 0..CLIENTS {
        let mut object = WoopsaObject::new(format!("Client{client}"));
        for index in 0..SUBSCRIPTIONS {
            // Every reading is one more, so that a missing value is noticed.
            let count = AtomicI64::new(0);
            object.add_property_readonly(
                format!("Count{index}"),
                WoopsaValueType::Integer,
                Box::new(move || count.fetch_add(1, Relaxed).into()),
            );
        }
        root.add_item(Arc::new(object));
    }
    let mut plant = WoopsaObject::new("Plant");
    for object in 0..OBJECTS {
        let mut item = WoopsaObject::new(format!("Object{object}"));
        for index in 0..PROPERTIES {
            item.add_property_const(format!("P{index}"), ((object * index) as i64).into());
        }
        plant.add_item(Arc::new(item));
    }
    root.add_item(Arc::new(plant));
    let mut echo = WoopsaObject::new("Echo");
    let argument = ArgumentInfo {
        name: "Data".into(),
        value_type: WoopsaValueType::JsonData,
    };
    let method = Arc::new(|arguments: &HashMap<String, WoopsaValue>| Ok(arguments["Data"].clone()));
    echo.add_method("Echo", WoopsaValueType::JsonData, vec![argument], method);
    root.add_item(Arc::new(echo));
    let state = Arc::new(Current::new(MachineryItemState::NotExecuting));
    let machine = Machine::new("Press", &Identification::default()).unwrap();
    let machine = machine.with_state(&state);
    let machine = (machine.with_jobs(jobs.clone())).with_results(results.clone());
    root.add_item(Arc::new(machines([machine])));
    root
}

/// The machine finishes every job at once.
fn work(jobs: &JobManagement, results: &ResultStore, stop: &AtomicBool) {
    let mut version = jobs.version();
    while !stop.load(Relaxed) {
        while let Some(order) = jobs.begin_next() {
            let id = order.job_order_id;
            let data = vec![1.5.into(), id.as_str().into()];
            let mut result = ResultData::new(format!("Result of {id}"), data);
            result.result_meta_data.job_id = Some(id.clone());
            results.add(result).unwrap();
            jobs.finish(&id).unwrap();
        }
        version = jobs.wait_for_change(version, 100 * MS);
    }
}

/// Forwards connections, and breaks all of them every few seconds.
async fn unreliable(listener: TcpListener, to: SocketAddr, figures: Arc<Figures>) {
    loop {
        let mut connections = JoinSet::new();
        let end = tokio::time::sleep(3_000 * MS);
        tokio::pin!(end);
        loop {
            tokio::select! {
                () = &mut end => break,
                Some(_) = connections.join_next() => {}
                Ok((mut incoming, _)) = listener.accept() => {
                    connections.spawn(async move {
                        if let Ok(mut outgoing) = TcpStream::connect(to).await {
                            let _ = tokio::io::copy_bidirectional(&mut incoming, &mut outgoing).await;
                        }
                    });
                }
            }
        }
        figures.interruptions.fetch_add(1, Relaxed);
    }
}

/// Receives every value of every subscription exactly once.
async fn subscriber(client: WoopsaClient, number: usize, figures: Arc<Figures>) {
    let mut channel = loop {
        match SubscriptionChannel::create(&client, 100_000).await {
            Ok(channel) => break channel,
            Err(WoopsaError::Connection(_)) => {} // interrupted
            Err(error) => panic!("{error}"),
        }
    };
    let mut expected: HashMap<i64, Option<i64>> = HashMap::new();
    for index in 0..SUBSCRIPTIONS {
        let path = format!("Client{number}/Count{index}");
        let id = loop {
            match channel.register(&path, 100 * MS, 200 * MS).await {
                Ok(id) => break id,
                Err(WoopsaError::Connection(_)) => {}
                Err(error) => panic!("{path}: {error}"),
            }
        };
        expected.insert(id, None);
    }
    loop {
        let notifications = match channel.wait_notifications().await {
            Ok(notifications) => notifications,
            Err(WoopsaError::NotificationsLost(_)) => {
                figures.losses.fetch_add(1, Relaxed);
                expected.values_mut().for_each(|value| *value = None);
                continue;
            }
            Err(error) => panic!("client {number}: {error}"),
        };
        for notification in notifications {
            let id = notification["SubscriptionId"].as_i64().unwrap();
            let value = parse_value_envelope(&notification["Value"]).unwrap();
            let value = value.as_i64().unwrap();
            let next = expected.get_mut(&id).unwrap();
            assert!(
                next.is_none_or(|next| next == value),
                "client {number}, subscription {id}: {value} instead of {next:?}"
            );
            *next = Some(value + 1);
            figures.values.fetch_add(1, Relaxed);
        }
    }
}

/// Opens channels and disappears without closing them.
async fn passer_by(client: WoopsaClient, figures: Arc<Figures>) {
    loop {
        let mut channel = SubscriptionChannel::create(&client, 100).await.unwrap();
        for index in 0..10 {
            let path = format!("Plant/Object{index}/P1");
            channel.register(&path, 100 * MS, 100 * MS).await.unwrap();
        }
        channel.wait_notifications().await.unwrap();
        figures.channels.fetch_add(1, Relaxed);
        tokio::time::sleep(100 * MS).await;
    }
}

/// Reads, calls and makes mistakes, and compares the answers.
async fn caller(client: WoopsaClient, number: usize, figures: Arc<Figures>) {
    for round in 0_usize.. {
        let (object, property) = (round % OBJECTS, (round / 7) % PROPERTIES);
        let path = format!("Plant/Object{object}/P{property}");
        let value = client.read(&path).await.unwrap().as_i64().unwrap();
        assert_eq!(value, (object * property) as i64);
        let data = json!({"Caller": number, "Round": round, "Text": "ü".repeat(round % 2_000)});
        let sent = WoopsaValue::from_json_value(data.clone()).unwrap();
        let arguments = HashMap::from([("Data".into(), sent)]);
        let answer = client.invoke("Echo/Echo", &arguments).await;
        assert_eq!(answer.unwrap().as_json().unwrap(), data);
        let requests = json!([
            {"Id": 1, "Verb": "read", "Path": path},
            {"Id": 2, "Verb": "read", "Path": "/Nowhere"},
        ]);
        let answers = client.multi_request(requests).await.unwrap();
        assert_eq!(answers[0]["Result"]["Value"], json!(value));
        assert_eq!(answers[1]["Result"]["Error"], json!(true));
        let missing = client.write("Nowhere", &1.into()).await;
        assert!(matches!(missing, Err(WoopsaError::NotFound(_))));
        if round % 100 == 0 {
            let meta: Value = client.meta("Plant").await.unwrap();
            assert_eq!(meta["Items"].as_array().unwrap().len(), OBJECTS);
        }
        figures.requests.fetch_add(4, Relaxed);
        tokio::time::sleep(5 * MS).await;
    }
}

/// Gives orders and fetches the results, each exactly once.
async fn operator(client: WoopsaClient, figures: Arc<Figures>) {
    let machine = MachineClient::new(&client, "Machines/Press");
    let mut events = machine.result_events().await.unwrap();
    for number in 0_u64.. {
        let id = format!("Job-{number}");
        let order = JobOrder::new(id.as_str());
        let status = machine
            .submit(OrderCommand::StoreAndStart, &order, &[])
            .await;
        assert_eq!(status.unwrap(), ReturnStatus::SUCCESS);
        let page = loop {
            let page = events.next().await.unwrap();
            if !page.events.is_empty() {
                break page;
            }
        };
        assert!(!page.lost && page.events.len() == 1, "{page:?}");
        let result = &page.events[0].event.result;
        assert_eq!(result.result_meta_data.job_id.as_ref(), Some(&id));
        loop {
            // The result is there a moment before the job has ended.
            match machine
                .control(ControlCommand::Clear, &id, &[])
                .await
                .unwrap()
            {
                ReturnStatus::SUCCESS => break,
                _ => tokio::time::sleep(MS).await,
            }
        }
        figures.jobs.fetch_add(1, Relaxed);
    }
}

/// Sends one thing and waits until the server has closed the connection.
async fn send(address: SocketAddr, bytes: &[u8]) {
    if let Ok(mut stream) = TcpStream::connect(address).await {
        let _ = stream.write_all(bytes).await;
        let _ = stream.shutdown().await;
        let _ = tokio::time::timeout(5_000 * MS, stream.read_to_end(&mut Vec::new())).await;
    }
}

/// Does what no client should. The others must not notice, and nothing may be
/// left of it.
async fn attacker(
    open: SocketAddr,
    tls: SocketAddr,
    stranger: WoopsaClient,
    figures: Arc<Figures>,
) {
    let client = WoopsaClient::new(format!("http://{open}/woopsa")).unwrap();
    let nested = WoopsaValue::new_unchecked(
        format!("{}{}", "[".repeat(120), "]".repeat(120)),
        WoopsaValueType::JsonData,
    );
    let mut silent = std::collections::VecDeque::new();
    for round in 0_u64.. {
        // Connections that say nothing, or not everything.
        for address in [open, tls] {
            if let Ok(mut stream) = TcpStream::connect(address).await {
                let _ = stream
                    .write_all(b"POST /woopsa/write/X HTTP/1.1\r\nHost:")
                    .await;
                silent.push_back(stream);
            }
        }
        while silent.len() > 100 {
            silent.pop_front();
        }
        // Garbage, on both ports, and plain text where TLS is spoken.
        let garbage: Vec<u8> = (0..2_000).map(|i| (i * round + i / 7) as u8).collect();
        send(open, &garbage).await;
        send(tls, &garbage).await;
        send(tls, b"GET /woopsa/read/X HTTP/1.1\r\nHost: x\r\n\r\n").await;
        // More than is announced, less than is announced, too much.
        for (length, sent) in [("5", 50), ("5000", 50), ("99999999999", 50), ("-1", 50)] {
            let head =
                format!("POST /woopsa/write/X HTTP/1.1\r\nHost: x\r\nContent-Length: {length}\r\n");
            let request = format!("{head}Connection: close\r\n\r\n{}", "a".repeat(sent));
            send(open, request.as_bytes()).await;
        }
        // A wrong password.
        let refused = stranger.read("Plant/Object1/P1").await;
        assert!(
            matches!(refused, Err(WoopsaError::Unauthorized(_))),
            "{refused:?}"
        );
        // Requests that make no sense.
        let arguments = HashMap::from([("Data".into(), nested.clone())]);
        let _ = client.invoke("Echo/Echo", &arguments).await;
        for path in ["%2e%2e/%2e%2e", "Machines/Press/../..", "Client0/Count0/x"] {
            assert!(client.read(path).await.is_err(), "{path}");
        }
        for (method, channel) in [("WaitNotification", -1), ("WaitNotification", i64::MAX)] {
            let arguments = HashMap::from([
                ("SubscriptionChannel".into(), channel.into()),
                ("LastNotificationId".into(), i64::MIN.into()),
            ]);
            let path = format!("SubscriptionService/{method}");
            assert!(client.invoke(&path, &arguments).await.is_err());
        }
        // An endless comment for a job that does not exist.
        let machine = MachineClient::new(&client, "Machines/Press");
        let comment = "x".repeat(100_000);
        let comment = [woopsa::machinery::LocalizedText::new("en", comment)];
        let status = machine
            .control(ControlCommand::Abort, "nobody", &comment)
            .await;
        assert!(!status.unwrap().is_success());
        // As many subscriptions as possible, as fast as possible, and away.
        let size = HashMap::from([("NotificationQueueSize".into(), i64::from(i32::MAX).into())]);
        let channel = client.invoke("SubscriptionService/CreateSubscriptionChannel", &size);
        if let Ok(channel) = channel.await {
            let register = |id| {
                json!({"Id": id, "Verb": "invoke", "Path": "SubscriptionService/RegisterSubscription",
                    "Arguments": {"SubscriptionChannel": channel.as_i64().unwrap(),
                        "PropertyLink": "Plant/Object1/P1", "MonitorInterval": 0, "PublishInterval": 0}})
            };
            let requests: Vec<Value> = (0..100).map(register).collect();
            let _ = client.multi_request(requests.into()).await;
        }
        figures.attacks.fetch_add(1, Relaxed);
        tokio::time::sleep(200 * MS).await;
    }
}

#[derive(Debug, Clone, Copy)]
struct Sample {
    heap: f64,
    tasks: f64,
    /// Seconds of processor time per second.
    load: f64,
}

const MIB: f64 = 1024.0 * 1024.0;

fn mean(samples: &[Sample], of: fn(&Sample) -> f64) -> f64 {
    samples.iter().map(of).sum::<f64>() / samples.len().max(1) as f64
}

#[test]
fn nothing_grows_and_nothing_is_lost() {
    let seconds = std::env::var("WOOPSA_SOAK_SECONDS").ok();
    let seconds: u64 = seconds.map_or(10, |text| text.parse().expect("WOOPSA_SOAK_SECONDS"));

    let (jobs, results) = (
        Arc::new(JobManagement::default()),
        Arc::new(ResultStore::default()),
    );
    let stop = Arc::new(AtomicBool::new(false));
    let worker = {
        let (jobs, results, stop) = (jobs.clone(), results.clone(), stop.clone());
        std::thread::spawn(move || work(&jobs, &results, &stop))
    };
    let server = Runtime::new().unwrap();
    let mut config = SubscriptionConfig::default();
    config.channel_lifetime = 5_000 * MS;
    config.channel_lifetime_check_interval = 500 * MS;
    config.wait_notification_timeout = 1_000 * MS;
    let (state, router) = build_router(object_model(&jobs, &results), config, true, true);
    let listen = || server.block_on(TcpListener::bind("127.0.0.1:0")).unwrap();
    let listener = listen();
    let address = listener.local_addr().unwrap();
    server.spawn(serve_http(listener, router.clone()));
    let listener = listen();
    let tls_address = listener.local_addr().unwrap();
    let (key, certificate) = generate_self_signed_cert(&["127.0.0.1"]).unwrap();
    let protected = AuthConfig::credentials("operator", "secret").protect(router);
    let chain = certificate.clone();
    server.spawn(async move {
        let served = serve_tls(listener, protected, key.as_bytes(), chain.as_bytes()).await;
        panic!("the server has ended: {served:?}");
    });
    let idle_tasks = server.metrics().num_alive_tasks();
    let empty_heap = ALLOCATED.load(Relaxed);

    let figures = Arc::new(Figures::default());
    let clients = Runtime::new().unwrap();
    let mut running = JoinSet::new();
    {
        let _inside = clients.enter();
        let unreliable_listener = listen();
        let detour = unreliable_listener.local_addr().unwrap();
        let unreliable_tls_listener = listen();
        let tls_detour = unreliable_tls_listener.local_addr().unwrap();
        // The listeners belong to the runtime that has created them.
        server.spawn(unreliable(unreliable_listener, address, figures.clone()));
        server.spawn(unreliable(
            unreliable_tls_listener,
            tls_address,
            figures.clone(),
        ));
        let client = |address| WoopsaClient::new(format!("http://{address}/woopsa")).unwrap();
        let secure = |address, password| {
            let client = WoopsaClient::new(format!("https://{address}/woopsa")).unwrap();
            let client = client
                .with_root_certificate(certificate.as_bytes())
                .unwrap();
            client.with_credentials("operator", password).unwrap()
        };
        let clients = [
            client(address),
            client(detour),
            secure(tls_address, "secret"),
            secure(tls_detour, "secret"),
        ];
        for number in 0..CLIENTS {
            let client = clients[number % 4].clone();
            running.spawn(subscriber(client, number, figures.clone()));
        }
        for number in 0..4 {
            let client = clients[number % 2 * 2].clone();
            running.spawn(caller(client, number, figures.clone()));
        }
        running.spawn(passer_by(clients[0].clone(), figures.clone()));
        running.spawn(passer_by(clients[2].clone(), figures.clone()));
        running.spawn(operator(clients[2].clone(), figures.clone()));
        let stranger = secure(tls_address, "guessed");
        running.spawn(attacker(address, tls_address, stranger, figures.clone()));
    }

    let started = Instant::now();
    let interval = Duration::from_millis(250);
    let mut samples = Vec::new();
    let mut printed = Instant::now();
    let (mut before, mut measured) = (processor_time(), Instant::now());
    let mut load = 0.0;
    while started.elapsed() < Duration::from_secs(seconds) {
        std::thread::sleep(interval);
        if let Some(ended) = running.try_join_next() {
            panic!("a client has ended: {ended:?}");
        }
        if measured.elapsed() >= Duration::from_secs(2) {
            let now = processor_time();
            if let (Some(before), Some(now)) = (before, now) {
                load = (now - before) / measured.elapsed().as_secs_f64();
            }
            (before, measured) = (now, Instant::now());
        }
        let tasks = server.metrics().num_alive_tasks() + clients.metrics().num_alive_tasks();
        samples.push(Sample {
            heap: ALLOCATED.load(Relaxed) as f64,
            tasks: tasks as f64,
            load,
        });
        if printed.elapsed() >= Duration::from_secs((seconds / 20).max(5)) {
            printed = Instant::now();
            let sample = samples[samples.len() - 1];
            println!(
                "{:>6} s: {:6.2} MiB, {:4} tasks, {:4.2} cores, {} values, {} requests, {} channels, {} jobs, {} interruptions, {} attacks, {} losses",
                started.elapsed().as_secs(),
                sample.heap / MIB,
                sample.tasks,
                sample.load,
                figures.values.load(Relaxed),
                figures.requests.load(Relaxed),
                figures.channels.load(Relaxed),
                figures.jobs.load(Relaxed),
                figures.interruptions.load(Relaxed),
                figures.attacks.load(Relaxed),
                figures.losses.load(Relaxed),
            );
        }
    }

    // The first half fills the buffers, which all have a limit.
    let second = &samples[samples.len() / 2..];
    let (early, late) = second.split_at(second.len() / 2);
    for (name, of, limit) in [
        ("heap", (|s| s.heap) as fn(&Sample) -> f64, 1.10),
        ("tasks", |s| s.tasks, 1.10),
        ("load", |s| s.load, 1.30),
    ] {
        let (early, late) = (mean(early, of), mean(late, of));
        println!("{name}: {early:.2} in the third quarter, {late:.2} in the last one");
        let judged = seconds >= if name == "load" { 600 } else { 60 };
        assert!(!judged || late <= early * limit, "{name} grows");
    }
    for (name, count) in [
        ("values", &figures.values),
        ("requests", &figures.requests),
        ("channels", &figures.channels),
        ("jobs", &figures.jobs),
        ("interruptions", &figures.interruptions),
        ("attacks", &figures.attacks),
    ] {
        assert!(count.load(Relaxed) > 0, "no {name}");
    }

    // Everything is released once the clients are gone.
    drop(running);
    clients.shutdown_timeout(Duration::from_secs(5));
    let released = |what: &str, done: &dyn Fn() -> bool| {
        let started = Instant::now();
        while !done() {
            let tasks = server.metrics().num_alive_tasks();
            let heap = (ALLOCATED.load(Relaxed) - empty_heap) as f64 / MIB;
            let waited = started.elapsed();
            assert!(
                waited < Duration::from_secs(40),
                "{what}: {tasks} tasks, {heap:.2} MiB"
            );
            std::thread::sleep(100 * MS);
        }
    };
    // The detours go on, and one task each that reads the properties and that
    // cleans up the channels.
    released("connections", &|| {
        server.metrics().num_alive_tasks() <= idle_tasks + 5
    });
    let heap = (ALLOCATED.load(Relaxed) - empty_heap) as f64 / MIB;
    println!("after the clients: {heap:.2} MiB more than before them");
    drop(state);
    stop.store(true, Relaxed);
    worker.join().unwrap();
}
