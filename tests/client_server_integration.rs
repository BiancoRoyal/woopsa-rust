//! Rust client ↔ Rust server round-trip tests (features `server` + `client`).

#![cfg(all(feature = "server", feature = "client"))]

use std::sync::{Arc, Mutex};
use std::time::Duration;

use woopsa::client::{SubscriptionChannel, WoopsaClient};
use woopsa::object::WoopsaObject;
use woopsa::server::{SubscriptionConfig, build_router};
use woopsa::value::{WoopsaValue, WoopsaValueType};

fn root() -> WoopsaObject {
    let state = Arc::new(Mutex::new(430i64));
    let r = Arc::clone(&state);
    let w = Arc::clone(&state);

    let mut root = WoopsaObject::root();
    let mut station = WoopsaObject::new("WeatherStation");
    station.add_property_const("Temperature", 24.2.into());
    station.add_property(
        "Altitude",
        WoopsaValueType::Integer,
        Box::new(move || (*r.lock().unwrap()).into()),
        Box::new(move |v| {
            *w.lock().unwrap() = v.as_i64()?;
            Ok(v)
        }),
    );
    root.add_item(Arc::new(station));
    root
}

async fn spawn() -> String {
    let (_state, router) = build_router(
        root(),
        {
            let mut config = SubscriptionConfig::default();
            config.wait_notification_timeout = Duration::from_millis(300);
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

#[tokio::test]
async fn client_reads_writes_and_invokes() {
    let base = spawn().await;
    let client = WoopsaClient::new(&base).unwrap();

    let v = client.read("WeatherStation/Temperature").await.unwrap();
    assert_eq!(v.as_text(), "24.2");
    assert_eq!(v.value_type(), WoopsaValueType::Real);

    let meta = client.meta("WeatherStation").await.unwrap();
    assert_eq!(meta["Name"], "WeatherStation");

    let written = client
        .write(
            "WeatherStation/Altitude",
            &WoopsaValue::new_unchecked("700", WoopsaValueType::Integer),
        )
        .await
        .unwrap();
    assert_eq!(written.as_text(), "700");

    let reread = client.read("WeatherStation/Altitude").await.unwrap();
    assert_eq!(reread.as_text(), "700");

    let err = client.read("WeatherStation/Nope").await.unwrap_err();
    // typed errors: the server's WoopsaNotFoundException maps to NotFound
    assert!(matches!(err, woopsa::WoopsaError::NotFound(_)));
}

#[tokio::test]
async fn client_multi_request_round_trip() {
    let base = spawn().await;
    let client = WoopsaClient::new(&base).unwrap();

    let requests = serde_json::json!([
        {"Id": 1, "Verb": "read", "Path": "WeatherStation/Temperature"},
        {"Id": 2, "Verb": "write", "Path": "WeatherStation/Altitude", "Value": 123},
    ]);
    let results = client.multi_request(requests).await.unwrap();
    assert_eq!(results[0]["Result"]["Value"], 24.2);
    assert_eq!(results[1]["Result"]["Value"], 123);

    let check = client.read("WeatherStation/Altitude").await.unwrap();
    assert_eq!(check.as_text(), "123");
}

#[tokio::test]
async fn client_subscription_lifecycle() {
    let base = spawn().await;
    let client = WoopsaClient::new(&base).unwrap();

    let mut channel = SubscriptionChannel::create(&client, 10).await.unwrap();
    channel
        .register(
            "WeatherStation/Altitude",
            Duration::from_millis(20),
            Duration::from_millis(20),
        )
        .await
        .unwrap();

    // Initial value arrives as the first notification.
    let batch = channel.wait_notifications().await.unwrap();
    assert_eq!(batch.len(), 1);
    assert_eq!(batch[0]["Value"]["Value"], 430);

    client
        .write(
            "WeatherStation/Altitude",
            &WoopsaValue::new_unchecked("999", WoopsaValueType::Integer),
        )
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;

    let batch = channel.wait_notifications().await.unwrap();
    assert!(!batch.is_empty());
    assert_eq!(batch[0]["Value"]["Value"], 999);
}

#[tokio::test]
async fn client_recovers_from_lost_notifications() {
    let base = spawn().await;
    let client = WoopsaClient::new(&base).unwrap();
    let mut channel = SubscriptionChannel::create(&client, 1).await.unwrap();
    let interval = Duration::from_millis(10);
    let path = "WeatherStation/Altitude";
    channel.register(path, interval, interval).await.unwrap();
    assert_eq!(channel.wait_notifications().await.unwrap().len(), 1);

    // queue size 1: the additional initial values overflow it
    for _ in 0..3 {
        channel.register(path, interval, interval).await.unwrap();
    }
    let err = channel.wait_notifications().await.unwrap_err();
    assert!(matches!(err, woopsa::WoopsaError::NotificationsLost(_)));
    assert_eq!(channel.wait_notifications().await.unwrap().len(), 1);
}
