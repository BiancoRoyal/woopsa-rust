//! End-to-end server tests over real HTTP (feature `server`).

#![cfg(feature = "server")]

use std::sync::{Arc, Mutex};

use serde_json::{Value, json};

use woopsa::object::WoopsaObject;
use woopsa::server::{SubscriptionConfig, build_router};
use woopsa::value::WoopsaValueType;

fn weather_root() -> WoopsaObject {
    let counter = Arc::new(Mutex::new(430i64));
    let r = Arc::clone(&counter);
    let w = Arc::clone(&counter);

    let mut root = WoopsaObject::root();
    let mut station = WoopsaObject::new("WeatherStation");
    station.add_property_const("Temperature", 24.2.into());
    station.add_property_readonly("City", WoopsaValueType::Text, Box::new(|| "Geneva".into()));
    station.add_property(
        "Altitude",
        WoopsaValueType::Integer,
        Box::new(move || (*r.lock().unwrap()).into()),
        Box::new(move |v| {
            *w.lock().unwrap() = v.as_i64()?;
            Ok(v)
        }),
    );
    station.add_method(
        "Add",
        WoopsaValueType::Integer,
        vec![
            woopsa::node::ArgumentInfo {
                name: "a".into(),
                value_type: WoopsaValueType::Integer,
            },
            woopsa::node::ArgumentInfo {
                name: "b".into(),
                value_type: WoopsaValueType::Integer,
            },
        ],
        Arc::new(|args| {
            let a = args
                .get("a")
                .ok_or_else(|| woopsa::WoopsaError::invalid_operation("Missing argument a"))?
                .as_i64()?;
            let b = args
                .get("b")
                .ok_or_else(|| woopsa::WoopsaError::invalid_operation("Missing argument b"))?
                .as_i64()?;
            Ok((a + b).into())
        }),
    );
    root.add_item(Arc::new(station));
    root
}

async fn spawn_server() -> String {
    let (_state, router) = build_router(
        weather_root(),
        {
            let mut config = SubscriptionConfig::default();
            config.wait_notification_timeout = std::time::Duration::from_millis(300);
            config
        },
        true,
        true,
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = woopsa::server::serve_http(listener, router).await;
    });
    format!("http://{addr}/woopsa")
}

async fn http_get(url: &str) -> (u16, Value) {
    let response = reqwest::get(url).await.unwrap();
    let status = response.status().as_u16();
    let text = response.text().await.unwrap();
    (status, serde_json::from_str(&text).unwrap_or(Value::Null))
}

async fn http_post_form(url: &str, form: &[(&str, &str)]) -> (u16, Value) {
    let client = reqwest::Client::new();
    let response = client.post(url).form(form).send().await.unwrap();
    let status = response.status().as_u16();
    let text = response.text().await.unwrap();
    (status, serde_json::from_str(&text).unwrap_or(Value::Null))
}

#[tokio::test]
async fn meta_lists_structure() {
    let base = spawn_server().await;
    let (status, body) = http_get(&format!("{base}/meta/WeatherStation")).await;
    assert_eq!(status, 200);
    assert_eq!(body["Name"], "WeatherStation");
    assert_eq!(
        body["Properties"],
        json!([
            {"Name": "Temperature", "Type": "Real", "ReadOnly": true},
            {"Name": "City", "Type": "Text", "ReadOnly": true},
            {"Name": "Altitude", "Type": "Integer", "ReadOnly": false},
        ])
    );
    assert_eq!(body["Methods"][0]["Name"], "Add");
    assert_eq!(
        body["Methods"][0]["ArgumentInfos"],
        json!([{"Name": "a", "Type": "Integer"}, {"Name": "b", "Type": "Integer"}])
    );
}

#[tokio::test]
async fn read_returns_envelope() {
    let base = spawn_server().await;
    let (status, body) = http_get(&format!("{base}/read/WeatherStation/Temperature")).await;
    assert_eq!(status, 200);
    assert_eq!(body, json!({"Value": 24.2, "Type": "Real"}));
}

#[tokio::test]
async fn write_round_trips_and_readonly_rejects() {
    let base = spawn_server().await;
    let (status, body) = http_post_form(
        &format!("{base}/write/WeatherStation/Altitude"),
        &[("value", "500")],
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(body, json!({"Value": 500, "Type": "Integer"}));

    let (status, _body) = http_post_form(
        &format!("{base}/write/WeatherStation/Temperature"),
        &[("value", "1.0")],
    )
    .await;
    assert_eq!(status, 400);
}

#[tokio::test]
async fn invoke_computes_and_reports_errors() {
    let base = spawn_server().await;
    let (status, body) = http_post_form(
        &format!("{base}/invoke/WeatherStation/Add"),
        &[("a", "2"), ("b", "3")],
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(body, json!({"Value": 5, "Type": "Integer"}));

    // missing argument → 400 InvalidOperation
    let (status, body) =
        http_post_form(&format!("{base}/invoke/WeatherStation/Add"), &[("a", "2")]).await;
    assert_eq!(status, 400);
    assert_eq!(body["Type"], "WoopsaInvalidOperationException");

    // unknown path → 404 NotFound
    let (status, body) = http_get(&format!("{base}/read/WeatherStation/Nope")).await;
    assert_eq!(status, 404);
    assert_eq!(body["Type"], "WoopsaNotFoundException");
}

#[tokio::test]
async fn multi_request_batches_verbs() {
    let base = spawn_server().await;
    let requests = json!([
        {"Id": 1, "Verb": "read", "Path": "WeatherStation/Temperature"},
        {"Id": 2, "Verb": "meta", "Path": "WeatherStation"},
        {"Id": 3, "Verb": "write", "Path": "WeatherStation/Altitude", "Value": 600},
        {"Id": 4, "Verb": "invoke", "Path": "WeatherStation/Add", "Arguments": {"a": 10, "b": 20}},
        {"Id": 5, "Verb": "read", "Path": "WeatherStation/NoSuchThing"},
    ]);
    let client = reqwest::Client::new();
    let response = client
        .post(format!("{base}/invoke/MultiRequest"))
        .form(&[("Requests", serde_json::to_string(&requests).unwrap())])
        .send()
        .await
        .unwrap();
    assert_eq!(response.status().as_u16(), 200);
    let body: Value = response.json().await.unwrap();

    // Invoke always answers with a value envelope; MultiRequest's payload is
    // the JsonData array inside "Value" (matches the C# wire behaviour).
    let results = &body["Value"];
    assert_eq!(results[0]["Id"], 1);
    assert_eq!(results[0]["Result"]["Value"], 24.2);
    assert_eq!(results[1]["Result"]["Name"], "WeatherStation");
    assert_eq!(results[2]["Result"]["Value"], 600);
    assert_eq!(results[3]["Result"]["Value"], 30);
    assert_eq!(results[4]["Result"]["Error"], true);
    assert_eq!(results[4]["Result"]["Type"], "WoopsaNotFoundException");
}

#[tokio::test]
async fn subscription_lifecycle_over_http() {
    let base = spawn_server().await;
    let client = reqwest::Client::new();

    // Create a channel
    let response = client
        .post(format!(
            "{base}/invoke/SubscriptionService/CreateSubscriptionChannel"
        ))
        .form(&[("NotificationQueueSize", "10")])
        .send()
        .await
        .unwrap();
    assert_eq!(response.status().as_u16(), 200);
    let channel: Value = response.json().await.unwrap();
    let channel_id = channel["Value"].as_i64().unwrap();

    // Register a live property
    let response = client
        .post(format!(
            "{base}/invoke/SubscriptionService/RegisterSubscription"
        ))
        .form(&[
            ("SubscriptionChannel", channel_id.to_string().as_str()),
            ("PropertyLink", "WeatherStation/Altitude"),
            ("MonitorInterval", "0.02"),
            ("PublishInterval", "0.02"),
        ])
        .send()
        .await
        .unwrap();
    assert_eq!(response.status().as_u16(), 200);
    let register: Value = response.json().await.unwrap();
    assert_eq!(register["Value"], 1);

    // First WaitNotification gets the initial value (430)
    let response = client
        .post(format!(
            "{base}/invoke/SubscriptionService/WaitNotification"
        ))
        .form(&[
            ("SubscriptionChannel", channel_id.to_string().as_str()),
            ("LastNotificationId", "0"),
        ])
        .send()
        .await
        .unwrap();
    assert_eq!(response.status().as_u16(), 200);
    let body: Value = response.json().await.unwrap();
    let batch = body["Value"].as_array().unwrap();
    assert_eq!(batch.len(), 1);
    let first_id = batch[0]["Id"].as_i64().unwrap();
    assert_eq!(batch[0]["Value"]["Value"], 430);

    // Change the value and expect a notification
    http_post_form(
        &format!("{base}/write/WeatherStation/Altitude"),
        &[("value", "900")],
    )
    .await;
    tokio::time::sleep(std::time::Duration::from_millis(400)).await;

    let response = client
        .post(format!(
            "{base}/invoke/SubscriptionService/WaitNotification"
        ))
        .form(&[
            ("SubscriptionChannel", channel_id.to_string().as_str()),
            ("LastNotificationId", first_id.to_string().as_str()),
        ])
        .send()
        .await
        .unwrap();
    assert_eq!(response.status().as_u16(), 200);
    let body: Value = response.json().await.unwrap();
    let batch = body["Value"].as_array().unwrap();
    assert!(!batch.is_empty());
    assert_eq!(batch[0]["Value"]["Value"], 900);
}

/// The C# reference client posts `Value=…`, the JavaScript one `value=…`.
#[tokio::test]
async fn write_accepts_the_field_name_of_every_reference_client() {
    let base = spawn_server().await;
    for (field, sent) in [("value", 1), ("Value", 2)] {
        let url = format!("{base}/write/WeatherStation/Altitude");
        let (status, body) = http_post_form(&url, &[(field, &sent.to_string())]).await;
        assert_eq!((status, &body["Value"]), (200, &json!(sent)), "{field}");
        let (_, body) = http_get(&format!("{base}/read/WeatherStation/Altitude")).await;
        assert_eq!(body["Value"], sent, "{field}");
    }
}

/// The C# client dereferences the content type of every error response.
#[tokio::test]
async fn unroutable_requests_get_a_woopsa_error() {
    let base = spawn_server().await;
    for path in [
        "nonsense/x",
        "readWeatherStation",
        "write/WeatherStation/Altitude",
    ] {
        let (status, body) = http_get(&format!("{base}/{path}")).await;
        assert_eq!(status, 404, "{path}");
        assert_eq!(body["Type"], "WoopsaNotFoundException", "{path}");
    }
}
