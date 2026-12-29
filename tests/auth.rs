//! HTTP Basic authentication with real requests.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use woopsa::WoopsaError;
use woopsa::client::{SubscriptionChannel, WoopsaClient};
use woopsa::object::WoopsaObject;
use woopsa::server::{AuthConfig, SubscriptionConfig, build_router};
use woopsa::value::WoopsaValueType;

async fn serve(auth: AuthConfig) -> String {
    let speed = Arc::new(Mutex::new(1i64));
    let written = Arc::clone(&speed);
    let mut root = WoopsaObject::root();
    root.add_property(
        "Speed",
        WoopsaValueType::Integer,
        Box::new(move || (*speed.lock().unwrap()).into()),
        Box::new(move |v| {
            *written.lock().unwrap() = v.as_i64()?;
            Ok(v)
        }),
    );
    let (_state, router) = build_router(root, SubscriptionConfig::default(), true, true);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/woopsa", listener.local_addr().unwrap());
    tokio::spawn(async move { woopsa::server::serve_http(listener, auth.protect(router)).await });
    base
}

fn client(base: &str, username: &str, password: &str) -> WoopsaClient {
    let client = WoopsaClient::new(base).unwrap();
    client.with_credentials(username, password).unwrap()
}

#[tokio::test]
async fn data_flows_with_valid_credentials() {
    let base = serve(AuthConfig::credentials("jürg", "grün:1")).await;
    let client = client(&base, "jürg", "grün:1");
    client.write("/Speed", &42i64.into()).await.unwrap();
    assert_eq!(client.read("/Speed").await.unwrap().as_i64().unwrap(), 42);

    let ms = Duration::from_millis;
    let mut channel = SubscriptionChannel::create(&client, 10).await.unwrap();
    channel.register("/Speed", ms(10), ms(10)).await.unwrap();
    let batch = channel.wait_notifications().await.unwrap();
    assert_eq!(batch[0]["Value"]["Value"], 42);
}

#[tokio::test]
async fn nothing_works_without_valid_credentials() {
    let base = serve(AuthConfig::credentials("woopsa", "secret")).await;
    let anonymous = WoopsaClient::new(&base).unwrap();
    let attempts = [
        anonymous,
        client(&base, "woopsa", "wrong"),
        client(&base, "woopsa", ""),
        client(&base, "other", "secret"),
    ];
    let denied = |error| matches!(error, WoopsaError::Unauthorized(_));
    for attempt in &attempts {
        assert!(denied(attempt.meta("").await.unwrap_err()));
        assert!(denied(attempt.read("/Speed").await.unwrap_err()));
        assert!(denied(attempt.read("/Nope").await.unwrap_err()));
        let written = attempt.write("/Speed", &99i64.into()).await;
        assert!(denied(written.unwrap_err()));
        let invoked = attempt.invoke("/MultiRequest", &HashMap::new()).await;
        assert!(denied(invoked.unwrap_err()));
        let channel = SubscriptionChannel::create(attempt, 10).await;
        assert!(denied(channel.unwrap_err()));
    }
    let valid = client(&base, "woopsa", "secret");
    assert_eq!(valid.read("/Speed").await.unwrap().as_i64().unwrap(), 1);
}

#[tokio::test]
async fn rejection_is_a_challenge_with_a_json_error() {
    let auth = AuthConfig::credentials("woopsa", "secret").with_realm("Plant 1");
    let base = serve(auth).await;
    // A large body must not hide the answer behind a connection reset.
    let response = reqwest::Client::new()
        .post(format!("{base}/write/Speed"))
        .body("x".repeat(8 * 1024 * 1024))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 401);
    let headers = response.headers();
    assert_eq!(headers["www-authenticate"], "Basic realm=\"Plant 1\"");
    assert_eq!(headers["cache-control"], "no-cache, no-store");
    let body: serde_json::Value = response.json().await.unwrap();
    assert_eq!(body["Error"], true);
}

#[tokio::test]
async fn a_custom_check_decides() {
    let base = serve(AuthConfig::check(|username, _password| {
        username == "woopsa"
    }))
    .await;
    assert!(client(&base, "woopsa", "any").read("/Speed").await.is_ok());
    assert!(client(&base, "other", "any").read("/Speed").await.is_err());
}

#[test]
fn the_client_keeps_credentials_out_of_debug_output() {
    let client = client("http://localhost/woopsa", "woopsa", "secret");
    // base64 of "woopsa:secret"
    assert!(!format!("{client:?}").contains("d29vcHNhOnNlY3JldA"));
    let colon = WoopsaClient::new("http://localhost").unwrap();
    assert!(colon.with_credentials("a:b", "c").is_err());
}
