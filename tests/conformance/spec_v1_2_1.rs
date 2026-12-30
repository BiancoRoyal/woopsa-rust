//! Conformance suite for the WOOPSA protocol specification v1.2.1
//! (<https://woopsa.org/specifications/>).
//!
//! One module per chapter. Every test quotes the clause it proves and checks it
//! on the wire: plain HTTP requests against a real server, and the client
//! against a socket that records what was sent.

use std::collections::HashMap;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use woopsa::client::{SubscriptionChannel, WoopsaClient};
use woopsa::node::ArgumentInfo;
use woopsa::object::WoopsaObject;
use woopsa::server::{SubscriptionConfig, build_router};
use woopsa::value::{WoopsaValue, WoopsaValueType};
use woopsa::{WoopsaError, link::WoopsaLink};

const WAIT_TIMEOUT: Duration = Duration::from_millis(300);

const SAMPLES: [(&str, WoopsaValueType, &str); 10] = [
    ("Null", WoopsaValueType::Null, ""),
    ("Logical", WoopsaValueType::Logical, "true"),
    ("Integer", WoopsaValueType::Integer, "-9223372036854775808"),
    ("Real", WoopsaValueType::Real, "-0.125"),
    (
        "DateTime",
        WoopsaValueType::DateTime,
        "2026-12-28T10:20:30.456Z",
    ),
    ("TimeSpan", WoopsaValueType::TimeSpan, "-1.5"),
    ("Text", WoopsaValueType::Text, "Zürich \"日本\" \\ \n 100%"),
    (
        "WoopsaLink",
        WoopsaValueType::WoopsaLink,
        "http://other/woopsa#/Tank/Level",
    ),
    ("JsonData", WoopsaValueType::JsonData, r#"{"a":[1,null]}"#),
    (
        "ResourceUrl",
        WoopsaValueType::ResourceUrl,
        "ftp://host/a%20b?x=1#frag",
    ),
];

fn add_cell(object: &mut WoopsaObject, name: &str, value_type: WoopsaValueType, text: &str) {
    let cell = Arc::new(Mutex::new(WoopsaValue::new_unchecked(text, value_type)));
    let writer = Arc::clone(&cell);
    object.add_property(
        name,
        value_type,
        Box::new(move || cell.lock().unwrap().clone()),
        Box::new(move |v| {
            *writer.lock().unwrap() = v.clone();
            Ok(v)
        }),
    );
}

fn argument(name: &str, value_type: WoopsaValueType) -> ArgumentInfo {
    ArgumentInfo {
        name: name.into(),
        value_type,
    }
}

/// A tree with every value type and every kind of method, also on the root.
fn tree() -> WoopsaObject {
    let mut root = WoopsaObject::root();
    add_cell(&mut root, "Version", WoopsaValueType::Integer, "7");
    root.add_method(
        "Reset",
        WoopsaValueType::Null,
        vec![],
        Arc::new(|_| Ok(WoopsaValue::null())),
    );

    let mut tank = WoopsaObject::new("Tank");
    add_cell(&mut tank, "Level", WoopsaValueType::Real, "1.5");
    tank.add_property_const("Serial", "A-1".into());
    tank.add_property_const(
        "Stamped",
        WoopsaValue::from(5i64).with_timestamp("2026-12-28T10:20:30.5Z".parse().unwrap()),
    );
    tank.add_property_readonly(
        "Broken",
        WoopsaValueType::Real,
        Box::new(|| panic!("sensor")),
    );
    add_cell(
        &mut tank,
        "Flow ä? 50%#1",
        WoopsaValueType::Text,
        "odd name",
    );
    tank.add_method(
        "Fill",
        WoopsaValueType::Real,
        vec![
            argument("amount", WoopsaValueType::Real),
            argument("fast", WoopsaValueType::Logical),
        ],
        Arc::new(|args| Ok((args["amount"].as_f64()? * 2.0).into())),
    );
    tank.add_method(
        "Drain",
        WoopsaValueType::Null,
        vec![],
        Arc::new(|_| Ok(WoopsaValue::null())),
    );
    tank.add_method(
        "Fail",
        WoopsaValueType::Null,
        vec![],
        Arc::new(|_| Err(WoopsaError::other("valve stuck\r\nInjected: header"))),
    );
    tank.add_method(
        "Panic",
        WoopsaValueType::Null,
        vec![],
        Arc::new(|_| panic!("boom")),
    );
    tank.add_item(Arc::new(WoopsaObject::new("Empty")));

    let mut types = WoopsaObject::new("Types");
    for (name, value_type, text) in SAMPLES {
        add_cell(&mut types, name, value_type, text);
    }
    root.add_item(Arc::new(tank));
    root.add_item(Arc::new(types));
    root
}

async fn serve_with(config: SubscriptionConfig, subscriptions: bool, multi: bool) -> String {
    let (_state, router) = build_router(tree(), config, subscriptions, multi);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { woopsa::server::serve_http(listener, router).await });
    format!("http://{addr}/woopsa")
}

async fn serve() -> String {
    let mut config = SubscriptionConfig::default();
    config.wait_notification_timeout = WAIT_TIMEOUT;
    serve_with(config, true, true).await
}

async fn decode(response: reqwest::Response) -> (u16, Value) {
    let status = response.status().as_u16();
    let text = response.text().await.unwrap();
    let body = serde_json::from_str(&text).unwrap_or_else(|_| panic!("not JSON: {text:?}"));
    (status, body)
}

async fn get(base: &str, path: &str) -> (u16, Value) {
    decode(reqwest::get(format!("{base}{path}")).await.unwrap()).await
}

async fn post(base: &str, path: &str, form: &[(&str, &str)]) -> (u16, Value) {
    let request = reqwest::Client::new().post(format!("{base}{path}"));
    decode(request.form(form).send().await.unwrap()).await
}

/// Invoke that must succeed; returns the `Value` field.
async fn call(base: &str, method: &str, form: &[(&str, &str)]) -> Value {
    let (status, body) = post(base, &format!("/invoke/{method}"), form).await;
    assert_eq!(status, 200, "{method}: {body}");
    body["Value"].clone()
}

async fn multi(base: &str, requests: Value) -> Value {
    call(base, "MultiRequest", &[("Requests", &requests.to_string())]).await
}

/// Raw exchange, for what HTTP libraries hide. Returns the whole response.
async fn raw(base: &str, request: &str) -> String {
    let host = base
        .trim_start_matches("http://")
        .trim_end_matches("/woopsa");
    let mut stream = tokio::net::TcpStream::connect(host).await.unwrap();
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut response = Vec::new();
    stream.read_to_end(&mut response).await.unwrap();
    String::from_utf8_lossy(&response).into_owned()
}

/// Accepts one connection, answers with `body` and returns the request bytes.
async fn record(body: &'static str) -> (String, tokio::task::JoinHandle<String>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/woopsa", listener.local_addr().unwrap());
    let task = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut seen = String::new();
        let mut buffer = [0u8; 4096];
        loop {
            let n = stream.read(&mut buffer).await.unwrap();
            seen.push_str(&String::from_utf8_lossy(&buffer[..n]));
            let Some((head, sent)) = seen.split_once("\r\n\r\n") else {
                continue;
            };
            let expected = head
                .lines()
                .find_map(|l| {
                    l.to_lowercase()
                        .strip_prefix("content-length: ")?
                        .parse()
                        .ok()
                })
                .unwrap_or(0);
            if sent.len() >= expected {
                break;
            }
        }
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        stream.write_all(response.as_bytes()).await.unwrap();
        seen
    });
    (base, task)
}

mod the_woopsa_interface {
    use super::*;

    /// "There is a total of 10 different types of data that can be used in Woopsa."
    #[tokio::test]
    async fn ten_value_types_are_published_and_readable() {
        let base = serve().await;
        let (_, meta) = get(&base, "/meta/Types").await;
        let published: Vec<_> = meta["Properties"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| p["Type"].as_str().unwrap().to_string())
            .collect();
        let expected: Vec<_> = SAMPLES.iter().map(|s| s.0).collect();
        assert_eq!(published, expected);
        for (name, ..) in SAMPLES {
            let (status, body) = get(&base, &format!("/read/Types/{name}")).await;
            assert_eq!((status, &body["Type"]), (200, &json!(name)));
        }
    }

    /// "Everything in Woopsa is a IWoopsaElement, which means that everything in
    /// woopsa has a Name and thus a path." — includes members of the root object.
    #[tokio::test]
    async fn members_of_the_root_object_are_reachable() {
        let base = serve().await;
        let (_, meta) = get(&base, "/meta/").await;
        assert_eq!(meta["Properties"][0]["Name"], "Version");
        assert_eq!(get(&base, "/read/Version").await.1["Value"], 7);
        let written = post(&base, "/write/Version", &[("value", "8")]).await;
        assert_eq!(written.1["Value"], 8);
        assert_eq!(get(&base, "/read/Version").await.1["Value"], 8);
        assert_eq!(post(&base, "/invoke/Reset", &[]).await.0, 200);
    }

    /// "This representation should not change if the internal value hasn't changed."
    #[tokio::test]
    async fn representation_is_stable() {
        let base = serve().await;
        for (name, ..) in SAMPLES {
            let path = format!("/read/Types/{name}");
            assert_eq!(get(&base, &path).await, get(&base, &path).await);
        }
    }
}

mod transport {
    use super::*;

    /// "http://{server-address}/{route-prefix}/{woopsa-verb}/{woopsa-path}" and
    /// "The path separator is thus also the / character."
    #[tokio::test]
    async fn urls_consist_of_prefix_verb_and_path() {
        let base = serve().await;
        assert_eq!(get(&base, "/read/Tank/Level").await.0, 200);
        assert_eq!(get(&base, "/browse/Tank").await.0, 404);
    }

    /// "The Woopsa path is represented as a standard HTTP path URI." — reserved
    /// characters in names are percent-encoded, by the client as well.
    #[tokio::test]
    async fn names_with_reserved_characters_are_percent_encoded() {
        let base = serve().await;
        let encoded = "/read/Tank/Flow%20%C3%A4%3F%2050%25%231";
        assert_eq!(get(&base, encoded).await.1["Value"], "odd name");

        let client = WoopsaClient::new(&base).unwrap();
        let path = "/Tank/Flow ä? 50%#1";
        assert_eq!(client.read(path).await.unwrap().as_text(), "odd name");
        client.write(path, &"new".into()).await.unwrap();
        assert_eq!(client.read(path).await.unwrap().as_text(), "new");
    }

    /// "When the client has no data to send to the server (read and meta),
    /// requests are made using GET".
    #[tokio::test]
    async fn read_and_meta_use_get() {
        let base = serve().await;
        assert_ne!(post(&base, "/read/Tank/Level", &[]).await.0, 200);
        assert_ne!(post(&base, "/meta/Tank", &[]).await.0, 200);

        let (base, seen) = record(r#"{"Value":1,"Type":"Integer"}"#).await;
        let client = WoopsaClient::new(&base).unwrap();
        client.read("/A/B").await.unwrap();
        assert!(
            seen.await
                .unwrap()
                .starts_with("GET /woopsa/read/A/B HTTP/1.1")
        );
    }

    /// "Only the GET and POST methods are used." — each verb with its own one.
    #[tokio::test]
    async fn other_http_methods_are_rejected() {
        let base = serve().await;
        for (method, path) in [
            ("GET", "/write/Tank/Level"),
            ("GET", "/invoke/Tank/Drain"),
            ("POST", "/read/Tank/Level"),
            ("POST", "/meta/Tank"),
            ("PUT", "/write/Tank/Level"),
            ("DELETE", "/read/Tank/Level"),
        ] {
            let request = reqwest::Client::new()
                .request(method.parse().unwrap(), format!("{base}{path}"))
                .form(&[("value", "9")]);
            let (status, body) = decode(request.send().await.unwrap()).await;
            assert_eq!(
                (status, &body["Error"]),
                (404, &json!(true)),
                "{method} {path}"
            );
        }
        assert_eq!(get(&base, "/read/Tank/Level").await.1["Value"], 1.5);
    }

    /// "requests are made using POST and the HTTP Content-Type must be
    /// application/x-www-form-urlencoded."
    #[tokio::test]
    async fn write_and_invoke_use_form_encoded_post() {
        let base = serve().await;
        assert_ne!(get(&base, "/write/Tank/Level?value=2").await.0, 200);
        assert_ne!(get(&base, "/invoke/Tank/Drain").await.0, 200);
        assert_eq!(get(&base, "/read/Tank/Level").await.1["Value"], 1.5);

        let (base, seen) = record(r#"{"Value":1.5,"Type":"Real"}"#).await;
        let client = WoopsaClient::new(&base).unwrap();
        client.write("/A", &1.5.into()).await.unwrap();
        let seen = seen.await.unwrap();
        assert!(seen.starts_with("POST /woopsa/write/A HTTP/1.1"), "{seen}");
        assert!(
            seen.to_lowercase()
                .contains("content-type: application/x-www-form-urlencoded")
        );
        assert!(seen.ends_with("\r\n\r\nvalue=1.5"), "{seen}");
    }

    /// The C# server reads forms as ISO-8859-1 unless they name the encoding.
    #[tokio::test]
    async fn the_client_names_the_encoding_of_forms() {
        for invoke in [false, true] {
            let (base, seen) = record(r#"{"Value":"","Type":"Text"}"#).await;
            let client = WoopsaClient::new(&base).unwrap();
            if invoke {
                let arguments = [("Name".to_string(), "Tür".into())].into();
                client.invoke("/A", &arguments).await.unwrap();
            } else {
                client.write("/A", &"Tür".into()).await.unwrap();
            }
            let seen = seen.await.unwrap();
            let types: Vec<_> = (seen.lines())
                .filter(|line| line.to_lowercase().starts_with("content-type:"))
                .collect();
            assert_eq!(types.len(), 1, "{seen}");
            assert!(
                types[0].ends_with("application/x-www-form-urlencoded; charset=utf-8"),
                "{seen}"
            );
            assert!(seen.ends_with("=T%C3%BCr"), "{seen}");
        }
    }

    /// "numbers need to use a "dot" (.) as the decimal separator, and must not
    /// have any thousand separators."
    #[tokio::test]
    async fn numbers_use_a_dot_and_no_thousand_separators() {
        let base = serve().await;
        for bad in ["1,5", "1'000", "1 000", "1,000.5"] {
            let (status, body) = post(&base, "/write/Tank/Level", &[("value", bad)]).await;
            assert_eq!(status, 400, "{bad}: {body}");
        }
        assert_eq!(get(&base, "/read/Tank/Level").await.1["Value"], 1.5);
    }
}

mod serialization {
    use super::*;

    async fn read(base: &str, name: &str) -> Value {
        get(base, &format!("/read/Types/{name}")).await.1["Value"].clone()
    }

    /// "Null: JSON null."
    #[tokio::test]
    async fn null_is_json_null() {
        let base = serve().await;
        assert_eq!(
            get(&base, "/read/Types/Null").await.1,
            json!({"Value": null, "Type": "Null"})
        );
        let value = WoopsaClient::new(&base)
            .unwrap()
            .read("/Types/Null")
            .await
            .unwrap();
        assert_eq!(value, WoopsaValue::null());
    }

    /// "Integer, Real: JSON number." — whatever notation the client used.
    #[tokio::test]
    async fn integer_and_real_are_json_numbers() {
        let base = serve().await;
        assert_eq!(read(&base, "Integer").await, json!(i64::MIN));
        assert_eq!(read(&base, "Real").await, json!(-0.125));
        for (name, text, number) in [
            ("Integer", "+5", 5.0),
            ("Integer", "007", 7.0),
            ("Real", ".5", 0.5),
            ("Real", "+1.5", 1.5),
            ("Real", "2.", 2.0),
            ("Real", "1e3", 1000.0),
            ("TimeSpan", "+.25", 0.25),
        ] {
            let (_, body) = post(&base, &format!("/write/Types/{name}"), &[("value", text)]).await;
            assert_eq!(
                body["Value"].as_f64(),
                Some(number),
                "{name} {text}: {body}"
            );
        }
        for text in ["NaN", "inf", "-infinity"] {
            let (status, body) = post(&base, "/write/Types/Real", &[("value", text)]).await;
            assert_eq!(status, 400, "{text} has no JSON number: {body}");
        }
    }

    /// "DateTime: JSON string, representing the date in ISO-8601 as described in
    /// section 15.9.1.15" of ECMAScript 5.1: time and seconds may be absent.
    #[tokio::test]
    async fn date_time_is_an_iso_8601_string() {
        let base = serve().await;
        assert_eq!(read(&base, "DateTime").await, "2026-12-28T10:20:30.456Z");
        for text in [
            "2026-12-28",
            "2026-12-28T10:20Z",
            "2026-12-28T10:20:30Z",
            "2026-12-28T10:20:30.456+02:00",
            "2026",
            "2026-12",
            "2026-12-28T10:20",
            "2026-12-28T24:00:00.000Z",
            "+002026-12-28T10:20:30Z",
        ] {
            let (status, body) = post(&base, "/write/Types/DateTime", &[("value", text)]).await;
            assert_eq!((status, &body["Value"]), (200, &json!(text)));
            let value = WoopsaValue::new_checked(text, WoopsaValueType::DateTime).unwrap();
            assert!(value.as_datetime().is_ok(), "{text}");
        }
        let instant = |text: &str| {
            WoopsaValue::new_checked(text, WoopsaValueType::DateTime)
                .and_then(|value| value.as_datetime())
                .unwrap()
        };
        assert_eq!(instant("2026"), instant("2026-01-01T00:00:00Z"));
        assert_eq!(instant("2026-12-28T24:00Z"), instant("2026-12-29"));
        assert_eq!(instant("+002026-12"), instant("2026-12-01"));
        assert_eq!(
            instant("2026-12-28T10:20+02:00"),
            instant("2026-12-28T08:20Z")
        );
        let rejected = [
            "28.12.2026",
            "2026-13-01",
            "2026-12-28T24:01Z",
            "yesterday",
            "",
        ];
        for text in rejected {
            let written = post(&base, "/write/Types/DateTime", &[("value", text)]).await;
            assert_eq!(written.0, 400, "{text}");
        }
    }

    /// "TimeSpan: JSON number, representing a time duration in seconds (can be
    /// fractional)."
    #[tokio::test]
    async fn time_span_is_a_number_of_seconds() {
        let base = serve().await;
        assert_eq!(read(&base, "TimeSpan").await, json!(-1.5));
        let value: WoopsaValue = Duration::from_millis(1250).into();
        assert_eq!(value.as_text(), "1.25");
    }

    /// "Text: JSON string." and "ResourceUrl: JSON string representing any URL".
    #[tokio::test]
    async fn text_and_resource_url_are_json_strings() {
        let base = serve().await;
        assert_eq!(read(&base, "Text").await, SAMPLES[6].2);
        assert_eq!(read(&base, "ResourceUrl").await, SAMPLES[9].2);
    }

    /// "WoopsaLink: {server-url}#{woopsa-path}" — the server URL "can be omitted
    /// if the element resides on the same server, in which case the # sign must
    /// also be omitted."
    #[tokio::test]
    async fn woopsa_link_separates_server_and_path() {
        let base = serve().await;
        assert_eq!(read(&base, "WoopsaLink").await, SAMPLES[7].2);
        let link = WoopsaLink::parse(SAMPLES[7].2).unwrap();
        assert_eq!(link.server_url.as_deref(), Some("http://other/woopsa"));
        assert_eq!(link.path, "/Tank/Level");
        assert_eq!(WoopsaLink::local("/Tank/Level").to_text(), "/Tank/Level");
        assert!(WoopsaLink::parse("#/Tank/Level").is_err());
    }

    /// "JsonData: JSON object, array or any other valid JSON construct."
    #[tokio::test]
    async fn json_data_is_embedded_json() {
        let base = serve().await;
        assert_eq!(read(&base, "JsonData").await, json!({"a": [1, null]}));
        for text in ["[1,2]", "\"x\"", "3", "null", "true"] {
            let (_, body) = post(&base, "/write/Types/JsonData", &[("value", text)]).await;
            assert_eq!(body["Value"], serde_json::from_str::<Value>(text).unwrap());
        }
    }

    /// All ten types survive client → server → client unchanged.
    #[tokio::test]
    async fn every_type_round_trips_through_the_client() {
        let base = serve().await;
        let client = WoopsaClient::new(&base).unwrap();
        for (name, value_type, text) in SAMPLES {
            let path = format!("/Types/{name}");
            let sent = WoopsaValue::new_checked(text, value_type).unwrap();
            assert_eq!(client.write(&path, &sent).await.unwrap(), sent);
            assert_eq!(client.read(&path).await.unwrap(), sent);
        }
    }
}

mod verb_meta {
    use super::*;

    /// "To get the root object, the path must be blank."
    #[tokio::test]
    async fn blank_path_is_the_root() {
        let base = serve().await;
        let (status, meta) = get(&base, "/meta/").await;
        assert_eq!(status, 200);
        assert_eq!(meta, get(&base, "/meta").await.1);
        assert_eq!(
            meta["Items"],
            json!(["Tank", "Types", "SubscriptionService"])
        );
    }

    /// Return value: Name, Items, Properties and Methods with their fields.
    /// "meta is not recursive": items are listed by name only.
    #[tokio::test]
    async fn result_has_the_specified_structure() {
        let base = serve().await;
        let (_, meta) = get(&base, "/meta/Tank").await;
        assert_eq!(meta["Name"], "Tank");
        assert_eq!(meta["Items"], json!(["Empty"]));
        assert_eq!(
            meta["Properties"][0],
            json!({"Name": "Level", "Type": "Real", "ReadOnly": false})
        );
        assert_eq!(meta["Properties"][1]["ReadOnly"], true);
        assert_eq!(
            meta["Methods"][0],
            json!({"Name": "Fill", "ReturnType": "Real", "ArgumentInfos": [
                {"Name": "amount", "Type": "Real"}, {"Name": "fast", "Type": "Logical"}]})
        );
        assert_eq!(
            meta["Methods"][1],
            json!({"Name": "Drain", "ReturnType": "Null", "ArgumentInfos": []})
        );
    }

    /// The structure has no optional fields: empty lists are still present.
    #[tokio::test]
    async fn empty_lists_are_present() {
        let base = serve().await;
        assert_eq!(
            get(&base, "/meta/Tank/Empty").await.1,
            json!({"Name": "Empty", "Items": [], "Properties": [], "Methods": []})
        );
    }
}

mod verbs_read_write_invoke {
    use super::*;

    /// "A JSON-serialized WoopsaValue"; "The TimeStamp field returned by the
    /// server is optional."
    #[tokio::test]
    async fn read_returns_a_woopsa_value() {
        let base = serve().await;
        let (_, plain) = get(&base, "/read/Tank/Level").await;
        assert_eq!(plain, json!({"Value": 1.5, "Type": "Real"}));
        let (_, stamped) = get(&base, "/read/Tank/Stamped").await;
        let time = stamped["TimeStamp"].as_str().unwrap();
        assert!(time.starts_with("2026-12-28T10:20:30.5") && time.ends_with('Z'));
    }

    /// "The server replies with the value that was written."
    #[tokio::test]
    async fn write_replies_with_the_written_value() {
        let base = serve().await;
        let (status, body) = post(&base, "/write/Tank/Level", &[("value", "2.25")]).await;
        assert_eq!(
            (status, body),
            (200, json!({"Value": 2.25, "Type": "Real"}))
        );
        assert_eq!(get(&base, "/read/Tank/Level").await.1["Value"], 2.25);
    }

    /// Changed in 1.2.1: "The last applied value" — which is not the sent one if
    /// the property adjusts it.
    #[tokio::test]
    async fn write_replies_with_the_applied_value() {
        let percent = Arc::new(AtomicI64::new(7));
        let reader = Arc::clone(&percent);
        let mut root = WoopsaObject::root();
        root.add_property(
            "Percent",
            WoopsaValueType::Integer,
            Box::new(move || reader.load(Ordering::SeqCst).into()),
            Box::new(move |v| {
                percent.store(v.as_i64()?.clamp(0, 100), Ordering::SeqCst);
                Ok(percent.load(Ordering::SeqCst).into())
            }),
        );
        let (_state, router) = build_router(root, SubscriptionConfig::default(), true, true);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}/woopsa", listener.local_addr().unwrap());
        tokio::spawn(async move { woopsa::server::serve_http(listener, router).await });
        let (_, body) = post(&base, "/write/Percent", &[("value", "250")]).await;
        assert_eq!(body, json!({"Value": 100, "Type": "Integer"}));
        let client = WoopsaClient::new(&base).unwrap();
        let applied = client.write("/Percent", &(-5i64).into()).await.unwrap();
        assert_eq!(applied.as_i64().unwrap(), 0);
        assert_eq!(client.read("/Percent").await.unwrap(), applied);
    }

    /// "The server replies with the return value of the function".
    #[tokio::test]
    async fn invoke_passes_arguments_and_returns_the_result() {
        let base = serve().await;
        let form = [("fast", "true"), ("amount", "1.25")];
        assert_eq!(call(&base, "Tank/Fill", &form).await, json!(2.5));
    }

    /// "In the case of a void function, no data is returned by the server." Our
    /// server sends `null` like the C# reference; the client takes both forms.
    #[tokio::test]
    async fn void_methods_return_no_data() {
        let base = serve().await;
        let response = post(&base, "/invoke/Tank/Drain", &[]).await;
        assert_eq!(response, (200, Value::Null));
        for body in ["null", ""] {
            let (base, _seen) = record(body).await;
            let client = WoopsaClient::new(&base).unwrap();
            let result = client.invoke("/Drain", &HashMap::new()).await.unwrap();
            assert_eq!(result, WoopsaValue::null());
        }
    }
}

mod error_handling {
    use super::*;

    fn assert_error(response: &(u16, Value), status: u16, kind: &str) {
        let (actual, body) = response;
        assert_eq!(*actual, status, "{body}");
        assert_eq!(body["Error"], true);
        assert_eq!(body["Type"], kind);
        assert!(!body["Message"].as_str().unwrap().is_empty());
        assert_eq!(body.as_object().unwrap().len(), 3);
    }

    /// "WoopsaNotFoundException: … non-existant property, method or item. HTTP
    /// status code will be set to 404 Not Found."
    #[tokio::test]
    async fn missing_elements_are_404_on_every_verb() {
        let base = serve().await;
        let kind = "WoopsaNotFoundException";
        for path in ["/meta/Nope", "/read/Tank/Nope", "/read/Nope/Level"] {
            assert_error(&get(&base, path).await, 404, kind);
        }
        for path in ["/write/Tank/Nope", "/invoke/Tank/Nope"] {
            assert_error(&post(&base, path, &[("value", "1")]).await, 404, kind);
        }
    }

    /// "WoopsaInvalidOperationException: … invoke a method with the wrong
    /// parameters or trying to write to a read-only property. … 400 Bad Request."
    #[tokio::test]
    async fn invalid_requests_are_400() {
        let base = serve().await;
        let kind = "WoopsaInvalidOperationException";
        for (path, form) in [
            ("/write/Tank/Serial", vec![("value", "x")]),
            ("/write/Tank/Level", vec![("value", "abc")]),
            ("/write/Tank/Level", vec![]),
            ("/write/Tank", vec![("value", "1")]),
            ("/invoke/Tank/Fill", vec![("amount", "1")]),
            ("/invoke/Tank/Fill", vec![("amount", "x"), ("fast", "true")]),
            (
                "/invoke/Tank/Fill",
                vec![("amount", "1"), ("fast", "true"), ("more", "1")],
            ),
            ("/invoke/Tank/Level", vec![]),
        ] {
            assert_error(&post(&base, path, &form).await, 400, kind);
        }
        assert_error(&get(&base, "/read/Tank").await, 400, kind);
    }

    /// "for example … when an invoked method throws an exception. Errors can
    /// happen on any verb" — also when user code panics.
    #[tokio::test]
    async fn failures_in_user_code_are_reported() {
        let base = serve().await;
        let kind = "WoopsaException";
        for method in ["Fail", "Panic"] {
            let path = format!("/invoke/Tank/{method}");
            assert_error(&post(&base, &path, &[]).await, 500, kind);
        }
        assert_error(&get(&base, "/read/Tank/Broken").await, 500, kind);
        assert_eq!(get(&base, "/read/Tank/Level").await.0, 200);
    }

    /// "The content of the response from the server is a JSON representation of
    /// the error" — even if the request never reaches a verb.
    #[tokio::test]
    async fn rejected_requests_carry_a_json_error() {
        let base = serve().await;
        let huge = "x".repeat(3 * 1024 * 1024);
        let written = post(&base, "/write/Types/Text", &[("value", &huge)]).await;
        assert_error(&written, 400, "WoopsaInvalidOperationException");
        let not_utf8 = get(&base, "/read/%FF").await;
        assert_error(&not_utf8, 400, "WoopsaInvalidOperationException");
        assert_error(&get(&base, "/nope").await, 404, "WoopsaNotFoundException");
    }

    /// A client that sends its whole request before it reads must receive the
    /// error too; closing early would reset the connection instead.
    #[tokio::test]
    async fn oversized_requests_are_answered_after_reading_them() {
        let base = serve().await;
        let length = 32 * 1024 * 1024;
        let head = format!(
            "POST /woopsa/write/Types/Text HTTP/1.1\r\nHost: x\r\n\
             Content-Length: {length}\r\nConnection: close\r\n\r\n"
        );
        let response = raw(&base, &(head + &"x".repeat(length))).await;
        assert!(response.starts_with("HTTP/1.1 400 "), "{response}");
        assert!(response.contains(r#""Error":true"#), "{response}");
    }

    /// "The HTTP status text should contain a detailed description of the
    /// problem." — which must not allow injecting headers.
    #[tokio::test]
    async fn status_text_describes_the_problem() {
        let base = serve().await;
        let request = "GET /woopsa/read/Tank/Nope HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n";
        let response = raw(&base, request).await;
        let status_line = response.lines().next().unwrap();
        assert!(status_line.starts_with("HTTP/1.1 404 "), "{status_line}");
        assert!(status_line.contains("Nope"), "{status_line}");

        let request = "POST /woopsa/invoke/Tank/Fail HTTP/1.1\r\nHost: x\r\n\
                       Content-Length: 0\r\nConnection: close\r\n\r\n";
        let response = raw(&base, request).await;
        let status_line = response.lines().next().unwrap();
        assert!(status_line.contains("valve stuck"), "{status_line}");
        assert!(!response.contains("\r\nInjected:"), "{response}");
    }

    /// "The user is free to create new error types." — the client keeps the name
    /// and the message, whatever the HTTP status is.
    #[tokio::test]
    async fn the_client_reports_user_defined_error_types() {
        let answer = || async {
            let body = json!({"Error": true, "Message": "too hot", "Type": "OvenException"});
            (axum::http::StatusCode::CONFLICT, axum::Json(body))
        };
        let router = axum::Router::new().fallback(answer);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}/woopsa", listener.local_addr().unwrap());
        tokio::spawn(async move { woopsa::server::serve_http(listener, router).await });
        let error = WoopsaClient::new(&base).unwrap().read("/Oven").await;
        let text = error.unwrap_err().to_string();
        assert!(
            text.contains("OvenException") && text.contains("too hot"),
            "{text}"
        );
    }

    /// "client libraries must handle these possible situations accordingly."
    #[tokio::test]
    async fn the_client_reports_typed_errors() {
        let base = serve().await;
        let client = WoopsaClient::new(&base).unwrap();
        let none = HashMap::new();
        assert!(matches!(
            client.read("/Nope").await,
            Err(WoopsaError::NotFound(_))
        ));
        assert!(matches!(
            client.write("/Tank/Serial", &"x".into()).await,
            Err(WoopsaError::InvalidOperation(_))
        ));
        assert!(matches!(
            client.invoke("/Tank/Fail", &none).await,
            Err(WoopsaError::Other(_))
        ));
    }
}

mod subscription_service {
    use super::*;

    const SERVICE: &str = "SubscriptionService";

    async fn invoke(base: &str, method: &str, form: &[(&str, &str)]) -> (u16, Value) {
        post(base, &format!("/invoke/{SERVICE}/{method}"), form).await
    }

    async fn channel(base: &str, size: &str) -> String {
        let form = [("NotificationQueueSize", size)];
        call(base, "SubscriptionService/CreateSubscriptionChannel", &form)
            .await
            .to_string()
    }

    async fn register(base: &str, ch: &str, link: &str, times: (&str, &str)) -> (u16, Value) {
        let form = [
            ("SubscriptionChannel", ch),
            ("PropertyLink", link),
            ("MonitorInterval", times.0),
            ("PublishInterval", times.1),
        ];
        invoke(base, "RegisterSubscription", &form).await
    }

    async fn wait(base: &str, ch: &str, last: i64) -> (u16, Value) {
        let last = last.to_string();
        let form = [("SubscriptionChannel", ch), ("LastNotificationId", &last)];
        invoke(base, "WaitNotification", &form).await
    }

    async fn write_level(base: &str, value: &str) {
        let written = post(base, "/write/Tank/Level", &[("value", value)]).await;
        assert_eq!(written.0, 200);
    }

    /// "It contains 4 Woopsa methods" with the signatures of the chapter.
    #[tokio::test]
    async fn publishes_the_four_methods_at_the_root() {
        let base = serve().await;
        let (_, meta) = get(&base, "/meta/SubscriptionService").await;
        let argument = |name: &str, kind: &str| json!({"Name": name, "Type": kind});
        let channel = argument("SubscriptionChannel", "Integer");
        assert_eq!(
            meta["Methods"],
            json!([
                {"Name": "CreateSubscriptionChannel", "ReturnType": "Integer",
                 "ArgumentInfos": [argument("NotificationQueueSize", "Integer")]},
                {"Name": "RegisterSubscription", "ReturnType": "Integer",
                 "ArgumentInfos": [channel, argument("PropertyLink", "WoopsaLink"),
                    argument("MonitorInterval", "TimeSpan"), argument("PublishInterval", "TimeSpan")]},
                {"Name": "UnregisterSubscription", "ReturnType": "Logical",
                 "ArgumentInfos": [channel, argument("SubscriptionId", "Integer")]},
                {"Name": "WaitNotification", "ReturnType": "JsonData",
                 "ArgumentInfos": [channel, argument("LastNotificationId", "Integer")]},
            ])
        );
    }

    /// "If a server does not implement notifications, it should simply not offer
    /// this object at the root." The same goes for MultiRequest.
    #[tokio::test]
    async fn extensions_are_absent_when_disabled() {
        let base = serve_with(SubscriptionConfig::default(), false, false).await;
        let (_, meta) = get(&base, "/meta/").await;
        assert_eq!(meta["Items"], json!(["Tank", "Types"]));
        let methods: Vec<_> = meta["Methods"].as_array().unwrap().iter().collect();
        assert!(methods.iter().all(|m| m["Name"] != "MultiRequest"));
    }

    /// Notification format, and "unique incremental number (Id)" from 1 on.
    #[tokio::test]
    async fn notifications_have_the_specified_format() {
        let base = serve().await;
        let ch = channel(&base, "10").await;
        let (_, id) = register(&base, &ch, "/Tank/Level", ("0.01", "0.01")).await;
        let (_, first) = wait(&base, &ch, 0).await;
        assert_eq!(first["Type"], "JsonData");
        let n = &first["Value"][0];
        assert_eq!(n["Value"]["Value"], 1.5);
        assert_eq!(n["Value"]["Type"], "Real");
        assert_eq!(n["SubscriptionId"], id["Value"]);
        let first_id = n["Id"].as_i64().unwrap();
        assert!((1..=1_000_000_000).contains(&first_id));

        write_level(&base, "2.5").await;
        let (_, second) = wait(&base, &ch, first_id).await;
        assert_eq!(second["Value"][0]["Value"]["Value"], 2.5);
        assert_eq!(second["Value"][0]["Id"], first_id + 1);
    }

    /// Properties of the root object can be watched like any other.
    #[tokio::test]
    async fn root_properties_can_be_subscribed() {
        let base = serve().await;
        let ch = channel(&base, "10").await;
        let registered = register(&base, &ch, "/Version", ("0.01", "0.01")).await;
        assert_eq!(registered.0, 200, "{}", registered.1);
        assert_eq!(wait(&base, &ch, 0).await.1["Value"][0]["Value"]["Value"], 7);
    }

    /// "PropertyLink: WoopsaLink" — a link to another server must not silently
    /// deliver the local property of the same path.
    #[tokio::test]
    async fn links_to_other_servers_are_rejected() {
        let base = serve().await;
        let ch = channel(&base, "10").await;
        let link = "http://other/woopsa#/Tank/Level";
        let (status, body) = register(&base, &ch, link, ("0.1", "0.1")).await;
        assert_eq!(status, 400, "{body}");
        assert_eq!(
            register(&base, &ch, "/Tank/Nope", ("0.1", "0.1")).await.0,
            404
        );
        assert_ne!(register(&base, &ch, "/Tank", ("0.1", "0.1")).await.0, 200);
    }

    /// "The complete URL of the server … Can be omitted if the element resides on
    /// the same server" — so it may also be given, once the server knows it.
    #[tokio::test]
    async fn links_to_the_own_server_are_accepted() {
        let mut config = SubscriptionConfig::default();
        config.server_urls = vec!["http://plant.example/woopsa".into()];
        let base = serve_with(config, true, true).await;
        let ch = channel(&base, "10").await;
        for link in [
            "http://plant.example/woopsa#/Tank/Level",
            "http://Plant.example/woopsa/#/Tank/Level",
        ] {
            assert_eq!(register(&base, &ch, link, ("0", "0")).await.0, 200);
        }
        assert_eq!(
            wait(&base, &ch, 0).await.1["Value"][0]["Value"]["Value"],
            1.5
        );
        let other = "http://plant.example/other#/Tank/Level";
        assert_eq!(register(&base, &ch, other, ("0", "0")).await.0, 400);
    }

    /// "a unique numerical identifier for this Subscription Channel".
    #[tokio::test]
    async fn channels_are_unique_and_independent() {
        let base = serve().await;
        let (a, b) = (channel(&base, "10").await, channel(&base, "10").await);
        assert_ne!(a, b);
        register(&base, &a, "/Tank/Level", ("0", "0")).await;
        assert_eq!(wait(&base, &b, 0).await.1["Value"], json!([]));
        assert_eq!(
            wait(&base, &a, 0).await.1["Value"][0]["Value"]["Value"],
            1.5
        );
    }

    /// "PublishInterval: … the maximum rate at which notifications can be
    /// published to the queue" — changes in between are collected, not dropped.
    #[tokio::test]
    async fn publish_interval_limits_the_rate() {
        let base = serve_with(SubscriptionConfig::default(), true, true).await;
        let ch = channel(&base, "10").await;
        let start = Instant::now();
        register(&base, &ch, "/Tank/Level", ("0.01", "0.6")).await;
        let (_, first) = wait(&base, &ch, 0).await;
        let id = first["Value"][0]["Id"].as_i64().unwrap();
        for value in ["2", "3"] {
            tokio::time::sleep(Duration::from_millis(100)).await;
            write_level(&base, value).await;
        }
        let (_, batch) = wait(&base, &ch, id).await;
        assert!(start.elapsed() >= Duration::from_millis(600));
        let values: Vec<_> = batch["Value"].as_array().unwrap().iter().collect();
        assert_eq!(values.len(), 2, "{batch}");
        assert_eq!(values[1]["Value"]["Value"], 3.0);
    }

    /// "When MonitorInterval is defined to 0, property is polled at the rate of
    /// PublishInterval, and only the latest value change is returned".
    #[tokio::test]
    async fn monitor_interval_zero_returns_only_the_latest_change() {
        let base = serve().await;
        let ch = channel(&base, "10").await;
        register(&base, &ch, "/Tank/Level", ("0", "0.05")).await;
        let mut last = wait(&base, &ch, 0).await.1["Value"][0]["Id"]
            .as_i64()
            .unwrap();
        for value in ["2", "3", "4"] {
            write_level(&base, value).await;
        }
        tokio::time::sleep(Duration::from_millis(150)).await;
        let mut seen = Vec::new();
        loop {
            let (_, body) = wait(&base, &ch, last).await;
            let batch = body["Value"].as_array().unwrap().clone();
            let Some(n) = batch.last() else { break };
            last = n["Id"].as_i64().unwrap();
            seen.extend(batch.iter().map(|n| n["Value"]["Value"].clone()));
        }
        // a poll may fall between two writes, but never yields a backlog
        assert_eq!(seen.last().unwrap(), &json!(4), "{seen:?}");
        assert!(seen.len() <= 2, "{seen:?}");
    }

    /// "When MonitorInterval and PublishInterval are both defined to 0, there
    /// will be only 1 notification at the time of the subscription".
    #[tokio::test]
    async fn both_intervals_zero_notify_exactly_once() {
        let base = serve().await;
        let ch = channel(&base, "10").await;
        register(&base, &ch, "/Tank/Level", ("0", "0")).await;
        let (_, first) = wait(&base, &ch, 0).await;
        assert_eq!(first["Value"].as_array().unwrap().len(), 1);
        write_level(&base, "9").await;
        let id = first["Value"][0]["Id"].as_i64().unwrap();
        assert_eq!(wait(&base, &ch, id).await.1["Value"], json!([]));
    }

    /// "Logical, true if the Subscription was unregistered successfully." and
    /// "This will stop notifications for that property".
    #[tokio::test]
    async fn unregister_stops_notifications() {
        let base = serve().await;
        let ch = channel(&base, "10").await;
        let (_, id) = register(&base, &ch, "/Tank/Level", ("0.01", "0.01")).await;
        let id = id["Value"].to_string();
        let form = [("SubscriptionChannel", &*ch), ("SubscriptionId", &*id)];
        let removed = invoke(&base, "UnregisterSubscription", &form).await;
        assert_eq!(removed.1, json!({"Value": true, "Type": "Logical"}));
        let again = invoke(&base, "UnregisterSubscription", &form).await;
        assert_eq!(again.1["Value"], false);
        write_level(&base, "9").await;
        assert_eq!(wait(&base, &ch, 0).await.1["Value"], json!([]));
    }

    /// "has a default timeout of 5 seconds"; "In case no Notifications have
    /// appeared in the queue, this function returns an empty value".
    #[tokio::test]
    async fn wait_returns_empty_after_the_timeout() {
        let defaults = SubscriptionConfig::default();
        assert_eq!(defaults.wait_notification_timeout, Duration::from_secs(5));
        let base = serve().await;
        let ch = channel(&base, "10").await;
        let start = Instant::now();
        let (status, body) = wait(&base, &ch, 0).await;
        assert_eq!((status, &body["Value"]), (200, &json!([])));
        assert!(start.elapsed() >= WAIT_TIMEOUT);
    }

    /// "As soon as one or more Notifications are available …, the function
    /// returns them."
    #[tokio::test]
    async fn wait_returns_as_soon_as_a_value_changes() {
        let base = serve_with(SubscriptionConfig::default(), true, true).await;
        let ch = channel(&base, "10").await;
        register(&base, &ch, "/Tank/Level", ("0.01", "0.01")).await;
        let id = wait(&base, &ch, 0).await.1["Value"][0]["Id"]
            .as_i64()
            .unwrap();
        let start = Instant::now();
        let (waited, ()) = tokio::join!(wait(&base, &ch, id), async {
            tokio::time::sleep(Duration::from_millis(200)).await;
            write_level(&base, "3").await;
        });
        assert_eq!(waited.1["Value"][0]["Value"]["Value"], 3.0);
        let elapsed = start.elapsed();
        assert!(elapsed >= Duration::from_millis(200) && elapsed < Duration::from_secs(3));
    }

    /// "Only then will the notifications be removed from the queue": "all
    /// Notifications that have an Id less than or equal to this Id."
    #[tokio::test]
    async fn notifications_stay_queued_until_acknowledged() {
        let base = serve().await;
        let ch = channel(&base, "10").await;
        for _ in 0..3 {
            register(&base, &ch, "/Tank/Level", ("0", "0")).await;
        }
        let (_, all) = wait(&base, &ch, 0).await;
        let ids: Vec<i64> = all["Value"]
            .as_array()
            .unwrap()
            .iter()
            .map(|n| n["Id"].as_i64().unwrap())
            .collect();
        assert_eq!(ids.len(), 3);
        assert_eq!(wait(&base, &ch, 0).await.1, all);
        let (_, rest) = wait(&base, &ch, ids[1]).await;
        assert_eq!(rest["Value"], json!([all["Value"][2]]));
    }

    /// "If this number is a valid reference to a Notification in the current
    /// queue": an id the client never received must not delete anything.
    #[tokio::test]
    async fn undelivered_ids_acknowledge_nothing() {
        let base = serve().await;
        let ch = channel(&base, "10").await;
        register(&base, &ch, "/Tank/Level", ("0", "0")).await;
        for wrong in [1, 5, 1_000_000_000, 1_000_000_001, -1] {
            let (_, body) = wait(&base, &ch, wrong).await;
            assert_eq!(body["Value"].as_array().unwrap().len(), 1, "{wrong}");
            // each answer delivers id 1, so the next ids stay unknown
            if wrong == 1 {
                assert_eq!(wait(&base, &ch, 1).await.1["Value"], json!([]));
                register(&base, &ch, "/Tank/Level", ("0", "0")).await;
            }
        }
    }

    /// "the maximum amount of notifications a server can store" also covers
    /// changes that still wait for the publish interval.
    #[tokio::test]
    async fn collected_changes_respect_the_queue_size() {
        let base = serve().await;
        let ch = channel(&base, "2").await;
        register(&base, &ch, "/Tank/Level", ("0.005", "3600")).await;
        let id = wait(&base, &ch, 0).await.1["Value"][0]["Id"]
            .as_i64()
            .unwrap();
        for value in ["2", "3", "4", "5"] {
            write_level(&base, value).await;
            tokio::time::sleep(Duration::from_millis(60)).await;
        }
        let (_, body) = wait(&base, &ch, id).await;
        assert_eq!(body["Type"], "WoopsaNotificationsLostException", "{body}");
    }

    /// "The first call to this method by a client should also have the
    /// LastNotificationId value of 0", later ones the id "it was last able to
    /// process", and 0 again after WoopsaNotificationsLostException.
    #[tokio::test]
    async fn the_client_acknowledges_as_specified() {
        let acknowledged = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&acknowledged);
        let mut service = WoopsaObject::new(SERVICE);
        service.add_method(
            "CreateSubscriptionChannel",
            WoopsaValueType::Integer,
            vec![argument("NotificationQueueSize", WoopsaValueType::Integer)],
            Arc::new(|_| Ok(1i64.into())),
        );
        service.add_method(
            "WaitNotification",
            WoopsaValueType::JsonData,
            vec![
                argument("SubscriptionChannel", WoopsaValueType::Integer),
                argument("LastNotificationId", WoopsaValueType::Integer),
            ],
            Arc::new(move |args| {
                let mut seen = seen.lock().unwrap();
                seen.push(args["LastNotificationId"].as_i64()?);
                match seen.len() {
                    3 => Err(WoopsaError::notifications_lost("full")),
                    n => WoopsaValue::from_json_value(json!([
                        {"Id": n * 10, "SubscriptionId": 1, "Value": {"Value": 1, "Type": "Integer"}}
                    ])),
                }
            }),
        );
        let mut root = WoopsaObject::root();
        root.add_item(Arc::new(service));
        let (_state, router) = build_router(root, SubscriptionConfig::default(), false, false);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}/woopsa", listener.local_addr().unwrap());
        tokio::spawn(async move { woopsa::server::serve_http(listener, router).await });

        let client = WoopsaClient::new(&base).unwrap();
        let mut channel = SubscriptionChannel::create(&client, 5).await.unwrap();
        for call in 1..=4 {
            let result = channel.wait_notifications().await;
            assert_eq!(result.is_err(), call == 3, "{result:?}");
        }
        assert_eq!(*acknowledged.lock().unwrap(), [0, 10, 20, 0]);
    }

    /// "the server will delete old notifications and this method will throw a
    /// WoopsaNotificationsLostException. The client must acknowledge this error
    /// … with a LastNotificationId value of 0."
    #[tokio::test]
    async fn overflow_is_reported_until_acknowledged() {
        let base = serve().await;
        let ch = channel(&base, "2").await;
        for _ in 0..3 {
            register(&base, &ch, "/Tank/Level", ("0", "0")).await;
        }
        for _ in 0..2 {
            let (status, body) = wait(&base, &ch, 1).await;
            assert_ne!(status, 200);
            assert_eq!(body["Type"], "WoopsaNotificationsLostException");
        }
        let (_, kept) = wait(&base, &ch, 0).await;
        let ids: Vec<_> = kept["Value"].as_array().unwrap().iter().collect();
        assert_eq!(ids.len(), 2);
        assert_eq!(ids[0]["Id"], 2, "the oldest is deleted");
    }

    /// "WoopsaInvalidSubscriptionChannelException: … unexisting or invalid
    /// subscription channel."
    #[tokio::test]
    async fn unknown_channels_are_reported() {
        let base = serve().await;
        let form = [("SubscriptionChannel", "99"), ("SubscriptionId", "1")];
        for (status, body) in [
            wait(&base, "99", 0).await,
            register(&base, "99", "/Tank/Level", ("0.1", "0.1")).await,
            invoke(&base, "UnregisterSubscription", &form).await,
        ] {
            assert_ne!(status, 200);
            assert_eq!(body["Type"], "WoopsaInvalidSubscriptionChannelException");
        }
    }

    /// "If a Subscription Channel is unused for more than 20 minutes, the server
    /// deletes it".
    #[tokio::test]
    async fn unused_channels_are_deleted() {
        let defaults = SubscriptionConfig::default();
        assert_eq!(defaults.channel_lifetime, Duration::from_secs(20 * 60));
        let mut config = defaults;
        config.wait_notification_timeout = Duration::from_millis(10);
        config.channel_lifetime = Duration::from_millis(100);
        config.channel_lifetime_check_interval = Duration::from_millis(20);
        let base = serve_with(config, true, true).await;
        let ch = channel(&base, "10").await;
        assert_eq!(wait(&base, &ch, 0).await.0, 200);
        tokio::time::sleep(Duration::from_millis(400)).await;
        let (_, body) = wait(&base, &ch, 0).await;
        assert_eq!(body["Type"], "WoopsaInvalidSubscriptionChannelException");
    }
}

mod multi_request {
    use super::*;

    /// "MultiRequest(JsonData Requests) : JsonData" on the root object.
    #[tokio::test]
    async fn is_published_on_the_root() {
        let base = serve().await;
        let (_, meta) = get(&base, "/meta/").await;
        let methods = meta["Methods"].as_array().unwrap();
        assert!(methods.contains(&json!({
            "Name": "MultiRequest", "ReturnType": "JsonData",
            "ArgumentInfos": [{"Name": "Requests", "Type": "JsonData"}]
        })));
    }

    /// "Execute the requests … sequentially"; each result is "the complete
    /// serialization of the response" with "the unique ID specified by the client".
    #[tokio::test]
    async fn executes_all_verbs_in_order() {
        let base = serve().await;
        let results = multi(
            &base,
            json!([
                {"Id": 30, "Verb": "write", "Path": "/Tank/Level", "Value": "4.5"},
                {"Id": 10, "Verb": "read", "Path": "/Tank/Level"},
                {"Id": 20, "Verb": "invoke", "Path": "/Tank/Fill",
                 "Arguments": {"amount": 1.5, "fast": true}},
                {"Id": 40, "Verb": "meta", "Path": "/Tank/Empty"},
                {"Id": 50, "Verb": "write", "Path": "/Version", "Value": 9},
            ]),
        )
        .await;
        let level = json!({"Value": 4.5, "Type": "Real"});
        assert_eq!(results[0], json!({"Id": 30, "Result": level}));
        assert_eq!(results[1], json!({"Id": 10, "Result": level}));
        assert_eq!(results[2]["Result"]["Value"], 3.0);
        assert_eq!(results[3]["Result"], get(&base, "/meta/Tank/Empty").await.1);
        assert_eq!(get(&base, "/read/Version").await.1["Value"], 9);
    }

    /// "For methods returning void, "Result" contains the value null."
    #[tokio::test]
    async fn void_methods_yield_null() {
        let base = serve().await;
        let request = json!([{"Id": 1, "Verb": "invoke", "Path": "/Tank/Drain", "Arguments": {}}]);
        assert_eq!(
            multi(&base, request).await,
            json!([{"Id": 1, "Result": null}])
        );
    }

    /// "or an Error otherwise": a failure affects its own result only.
    #[tokio::test]
    async fn failures_are_embedded_per_request() {
        let base = serve().await;
        let results = multi(
            &base,
            json!([
                {"Id": 1, "Verb": "read", "Path": "/Nope"},
                {"Id": 2, "Verb": "write", "Path": "/Tank/Level"},
                {"Id": 3, "Verb": "invoke", "Path": "/Tank/Fill", "Arguments": {"amount": 1}},
                {"Id": 4, "Verb": "invoke", "Path": "/Tank/Drain", "Arguments": {"extra": 1}},
                {"Id": 5, "Verb": "invoke", "Path": "/Tank/Panic", "Arguments": {}},
                {"Id": 6, "Verb": "destroy", "Path": "/Tank"},
                {"Id": 7, "Verb": "read", "Path": "/Tank/Level"},
            ]),
        )
        .await;
        let kinds = [
            "WoopsaNotFoundException",
            "WoopsaInvalidOperationException",
            "WoopsaInvalidOperationException",
            "WoopsaInvalidOperationException",
            "WoopsaException",
            "WoopsaInvalidOperationException",
        ];
        for (i, kind) in kinds.into_iter().enumerate() {
            assert_eq!(results[i]["Result"]["Error"], true, "{}", results[i]);
            assert_eq!(results[i]["Result"]["Type"], kind);
        }
        assert_eq!(results[6]["Result"]["Value"], 1.5);
    }

    /// "The server should not try to do this verification" (of unique Ids).
    #[tokio::test]
    async fn duplicate_ids_are_not_rejected() {
        let base = serve().await;
        let read = json!({"Id": 1, "Verb": "read", "Path": "/Version"});
        let results = multi(&base, json!([read, read])).await;
        assert_eq!(results.as_array().unwrap().len(), 2);
    }
}

mod matrix {
    /// `docs/COMPATIBILITY.md` lists every test of this suite, and no other.
    #[test]
    fn lists_every_test() {
        let mut module = "";
        let mut is_test = false;
        let mut tests = Vec::new();
        for line in include_str!("spec_v1_2_1.rs").lines() {
            if let Some(name) = line.strip_prefix("mod ") {
                module = name.trim_end_matches(" {");
            } else if line.trim().starts_with("#[tokio::test") {
                is_test = true;
            } else if let Some((_, name)) = line.split_once("async fn ").filter(|_| is_test) {
                is_test = false;
                tests.push(format!("{module}::{}", name.split('(').next().unwrap()));
            }
        }
        let document = include_str!("../../docs/COMPATIBILITY.md");
        let mut listed: Vec<_> = document
            .lines()
            .filter_map(|line| line.strip_suffix("` |")?.rsplit_once("| `"))
            .map(|(_, name)| name.to_string())
            .collect();
        tests.sort();
        listed.sort();
        assert_eq!(listed, tests);
    }
}
