//! Requests that are damaged at random. Whatever arrives, the server answers
//! with a valid response or closes the connection, never fails internally, and
//! goes on working for others.
//!
//! The same requests are sent every time. `WOOPSA_SEED` and `WOOPSA_ROUNDS`
//! select others and more of them.

use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use woopsa::machinery::{
    Current, Encoding, Identification, JobManagement, JobOrder, JobProvider, Machine,
    MachineryItemState, ResultStore, machines,
};
use woopsa::server::{SubscriptionConfig, build_router, serve_http};
use woopsa::{WoopsaObject, WoopsaValueType};

struct Random(u64);

impl Random {
    fn new(stream: u64) -> Self {
        let seed: u64 = number("WOOPSA_SEED", 1);
        Random(seed.wrapping_mul(1_000_003).wrapping_add(stream) | 1)
    }

    /// xorshift64*
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    fn below(&mut self, limit: usize) -> usize {
        (self.next() >> 16) as usize % limit.max(1)
    }

    fn pick<'a, T: ?Sized>(&mut self, choices: &[&'a T]) -> &'a T {
        choices[self.below(choices.len())]
    }
}

fn number(variable: &str, default: u64) -> u64 {
    let value = std::env::var(variable).ok();
    value.map_or(default, |value| value.parse().expect(variable))
}

/// What tends to be handled wrongly.
const FRAGMENTS: [&[u8]; 24] = [
    b"",
    b"\0",
    b"\r\n",
    b"%",
    b"%00",
    b"%zz",
    b"/",
    b"//../",
    b"#",
    b"&",
    b"=",
    b"\"",
    b"null",
    b"{}",
    b"[[[[[[[[",
    b"-1",
    b"NaN",
    b"1e999",
    b"9223372036854775808",
    b"18446744073709551616",
    b"\xff\xfe",
    "\u{202e}ü😀".as_bytes(),
    b"MultiRequest",
    b"SubscriptionService/WaitNotification",
];

fn damage(bytes: &mut Vec<u8>, random: &mut Random) {
    for _ in 0..=random.below(3) {
        let at = random.below(bytes.len() + 1);
        match random.below(5) {
            0 => bytes.truncate(at),
            1 => {
                let end = (at + random.below(8)).min(bytes.len());
                bytes.drain(at..end);
            }
            2 if at < bytes.len() => bytes[at] = random.next() as u8,
            3 => {
                let end = (at + random.below(40)).min(bytes.len());
                let part = bytes[at..end].to_vec();
                bytes.splice(at..at, part);
            }
            _ => {
                let fragment = random.pick(&FRAGMENTS);
                bytes.splice(at..at, fragment.iter().copied());
            }
        }
    }
}

/// Replaces, removes or nests something in a JSON value.
fn damage_json(json: &mut Value, random: &mut Random) {
    let inside = random.below(4) != 0;
    match json {
        Value::Object(map) if inside && !map.is_empty() => {
            let key = map.keys().nth(random.below(map.len())).unwrap().clone();
            if random.below(6) == 0 {
                map.remove(&key);
            } else {
                damage_json(&mut map[&key], random);
            }
        }
        Value::Array(list) if inside && !list.is_empty() => {
            let index = random.below(list.len());
            damage_json(&mut list[index], random);
        }
        _ => {
            let old = json.take();
            *json = match random.below(9) {
                0 => Value::Null,
                1 => json!(-1),
                2 => json!(u64::MAX),
                3 => json!(1e300),
                4 => json!(""),
                5 => json!("9999-99-99T99:99:99Z"),
                6 => json!([old.clone(), old]),
                7 => json!({"UaType": random.below(40), "Value": old}),
                _ => (0..200).fold(old, |inner, _| json!([inner])),
            };
        }
    }
}

fn root() -> (WoopsaObject, Arc<JobManagement>) {
    let mut device = WoopsaObject::new("Device");
    device.add_property(
        "Level",
        WoopsaValueType::Real,
        Box::new(|| 1.5.into()),
        Box::new(Ok),
    );
    device.add_property(
        "Data",
        WoopsaValueType::JsonData,
        Box::new(|| woopsa::WoopsaValue::from_json_value(json!({"a": [1]})).unwrap()),
        Box::new(Ok),
    );
    let jobs = Arc::new(JobManagement::default());
    let state = Arc::new(Current::new(MachineryItemState::NotExecuting));
    let machine = Machine::new("Press", &Identification::default()).unwrap();
    let machine = machine
        .with_state(&state)
        .with_jobs(jobs.clone())
        .with_results(Arc::new(ResultStore::default()));
    let mut root = WoopsaObject::root();
    root.add_item(Arc::new(device));
    root.add_item(Arc::new(machines([machine])));
    (root, jobs)
}

async fn start() -> (std::net::SocketAddr, Arc<JobManagement>) {
    let (root, jobs) = root();
    let mut config = SubscriptionConfig::default();
    config.wait_notification_timeout = Duration::from_millis(5);
    config.max_channels = 50;
    let (_, router) = build_router(root, config, true, true);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(serve_http(listener, router));
    (address, jobs)
}

fn encoded(form: &[(&str, &[u8])]) -> Vec<u8> {
    let mut body = Vec::new();
    for (name, value) in form {
        body.extend_from_slice(if body.is_empty() { b"" } else { b"&" });
        body.extend_from_slice(name.as_bytes());
        body.push(b'=');
        for byte in *value {
            body.extend_from_slice(format!("%{byte:02X}").as_bytes());
        }
    }
    body
}

fn request(path: &str, body: &[u8]) -> Vec<u8> {
    let verb = if body.is_empty() { "GET" } else { "POST" };
    let mut request = format!(
        "{verb} /woopsa/{path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\
         Content-Type: application/x-www-form-urlencoded\r\nContent-Length: {}\r\n\r\n",
        body.len()
    )
    .into_bytes();
    request.extend_from_slice(body);
    request
}

const COMPLETE: Duration = Duration::from_secs(10);
const CUT_OFF: Duration = Duration::from_millis(50);

/// The status and the body, or `None` if the server closed the connection.
/// After `patience` it says that nothing follows, for requests that are cut off:
/// the server would wait for the rest, and does not answer after that.
async fn exchange(
    address: std::net::SocketAddr,
    request: &[u8],
    patience: Duration,
) -> Option<(u16, Value)> {
    let answer = async {
        let mut stream = TcpStream::connect(address).await.unwrap();
        // The server may close the connection before it has read everything.
        let _ = stream.write_all(request).await;
        let mut answer = Vec::new();
        let read = tokio::time::timeout(patience, stream.read_to_end(&mut answer));
        if read.await.is_err() {
            let _ = stream.shutdown().await;
            let _ = stream.read_to_end(&mut answer).await;
        }
        answer
    };
    let answer = tokio::time::timeout(2 * COMPLETE, answer).await;
    let answer = answer.unwrap_or_else(|_| panic!("no answer: {}", readable(request)));
    let text = String::from_utf8_lossy(&answer);
    let status = text.strip_prefix("HTTP/1.")?.get(2..5)?.parse().ok()?;
    let body = text.split_once("\r\n\r\n").map_or("", |(_, body)| body);
    // The answer to whatever followed the request may come after it.
    let mut json = serde_json::Deserializer::from_str(body).into_iter();
    let body = json.next().and_then(Result::ok).unwrap_or_default();
    Some((status, body))
}

fn readable(request: &[u8]) -> String {
    request.escape_ascii().to_string()
}

/// A panic in the server would be answered like this.
fn check(answer: &Option<(u16, Value)>, request: &[u8]) {
    let Some((status, body)) = answer else { return };
    // Reaching a limit is not the fault of the request.
    let limited = body["Message"] == "Woopsa error: Too many subscription channels";
    assert!(
        *status < 500 || limited,
        "{status} {body}: {}",
        readable(request)
    );
}

async fn assert_works(address: std::net::SocketAddr) {
    let (status, body) = exchange(address, &request("read/Device/Level", b""), COMPLETE)
        .await
        .unwrap();
    assert_eq!((status, &body["Value"]), (200, &json!(1.5)));
}

/// Sends the requests that `make` returns, several at a time.
async fn send_many(
    address: std::net::SocketAddr,
    rounds: u64,
    patience: Duration,
    make: fn(&mut Random) -> Vec<u8>,
) -> usize {
    let mut workers = tokio::task::JoinSet::new();
    for worker in 0..8 {
        workers.spawn(async move {
            let mut random = Random::new(worker);
            let mut answered = 0;
            for _ in 0..rounds / 8 {
                let request = make(&mut random);
                let answer = exchange(address, &request, patience).await;
                check(&answer, &request);
                answered += usize::from(answer.is_some());
            }
            answered
        });
    }
    workers.join_all().await.into_iter().sum()
}

/// Requests that are correct before they are damaged.
fn valid(random: &mut Random) -> (&'static str, Vec<u8>) {
    let requests = json!([
        {"Id": 1, "Verb": "read", "Path": "/Device/Level"},
        {"Id": 2, "Verb": "write", "Path": "/Device/Data", "Value": {"b": null}},
        {"Id": 3, "Verb": "invoke", "Path": "/SubscriptionService/CreateSubscriptionChannel",
         "Arguments": {"NotificationQueueSize": 5}},
        {"Id": 4, "Verb": "meta", "Path": "/"},
    ]);
    match random.below(9) {
        0 => ("meta/Machines/Press", vec![]),
        1 => ("read/Device/Data", vec![]),
        2 => ("write/Device/Level", encoded(&[("Value", b"2.5")])),
        3 => ("write/Device/Data", encoded(&[("Value", b"{\"a\":[1,2]}")])),
        4 => (
            "invoke/MultiRequest",
            encoded(&[("Requests", requests.to_string().as_bytes())]),
        ),
        5 => (
            "invoke/SubscriptionService/CreateSubscriptionChannel",
            encoded(&[("NotificationQueueSize", b"10")]),
        ),
        6 => (
            "invoke/SubscriptionService/RegisterSubscription",
            encoded(&[
                ("SubscriptionChannel", b"1"),
                ("PropertyLink", b"/Device/Level"),
                ("MonitorInterval", b"0.02"),
                ("PublishInterval", b"0.05"),
            ]),
        ),
        7 => (
            "invoke/SubscriptionService/WaitNotification",
            encoded(&[("SubscriptionChannel", b"1"), ("LastNotificationId", b"0")]),
        ),
        _ => (
            "invoke/Machines/Press/MachineryBuildingBlocks/JobManagement/JobOrderControl/Start",
            encoded(&[("JobOrderID", b"A"), ("Comment", b"[]")]),
        ),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn damaged_requests_do_no_harm() {
    let (address, _) = start().await;
    let rounds = number("WOOPSA_ROUNDS", 4_000);
    let answered = send_many(address, rounds, CUT_OFF, |random| {
        let (path, body) = valid(random);
        let mut request = request(path, &body);
        damage(&mut request, random);
        request
    })
    .await;
    // Otherwise the test would only test the parser of HTTP.
    assert!(answered as u64 > rounds / 2, "{answered}");
    assert_works(address).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn damaged_bodies_do_no_harm() {
    let (address, _) = start().await;
    let rounds = number("WOOPSA_ROUNDS", 4_000);
    let answered = send_many(address, rounds, COMPLETE, |random| {
        let (path, mut body) = valid(random);
        damage(&mut body, random);
        request(path, &body)
    })
    .await;
    assert_eq!(answered as u64, rounds / 8 * 8);
    assert_works(address).await;
}

/// Parts of a job order with the wrong type, missing or nested deeply.
#[tokio::test(flavor = "multi_thread")]
async fn damaged_job_orders_do_no_harm() {
    fn order(random: &mut Random) -> Value {
        json!({
            "JobOrderID": format!("Job-{}", random.below(1_000)),
            "Description": [{"Locale": "de", "Text": "Gehäuse"}],
            "WorkMasterID": [{"ID": "W", "Parameters": [{"ID": "P", "Value": {"UaType": 11, "Value": 1.5}}]}],
            "StartTime": "2026-12-29T08:00:00Z",
            "Priority": 3,
            "JobOrderParameters": [
                {"ID": "RunsPlanned", "Value": {"UaType": 7, "Value": 3},
                 "EngineeringUnits": {"NamespaceUri": "n", "UnitId": 1, "DisplayName": {"Text": "x"}, "Description": {"Text": "y"}},
                 "Subparameters": [{"ID": "S", "Value": {"UaType": 12, "Value": ["a"]}}]},
            ],
            "MaterialRequirements": [{"MaterialClassID": "M", "Quantity": "3"}],
        })
    }
    const CONTROL: &str =
        "invoke/Machines/Press/MachineryBuildingBlocks/JobManagement/JobOrderControl/Store";
    const FILTERED: &str =
        "invoke/Machines/Press/MachineryBuildingBlocks/ResultManagement/GetResultIdListFiltered";
    let (address, jobs) = start().await;
    let rounds = number("WOOPSA_ROUNDS", 4_000);
    send_many(address, rounds, COMPLETE, |random| {
        if random.below(4) == 0 {
            let mut filter =
                json!({"Elements": [{"FilterOperator": "Equals_0", "FilterOperands": []}]});
            damage_json(&mut filter, random);
            let filter = filter.to_string();
            let form: [(&str, &[u8]); 4] = [
                ("Filter", filter.as_bytes()),
                ("OrderedBy", b"[]"),
                ("MaxResults", b"0"),
                ("Timeout", b"0"),
            ];
            return request(FILTERED, &encoded(&form));
        }
        let mut order = order(random);
        for _ in 0..random.below(3) {
            damage_json(&mut order, random);
        }
        let order = order.to_string();
        let form: [(&str, &[u8]); 2] = [("JobOrder", order.as_bytes()), ("Comment", b"[]")];
        request(CONTROL, &encoded(&form))
    })
    .await;
    assert_works(address).await;
    // Whatever was accepted can be read by every client.
    let stored = jobs.job_orders().unwrap();
    assert!(!stored.is_empty());
    for job in stored.iter() {
        let json = job.job_order.to_json();
        assert_eq!(JobOrder::from_json(json).unwrap(), job.job_order);
    }
}
