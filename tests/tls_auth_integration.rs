//! TLS + Basic-Auth integration (features `server`, `client`, `tls`).

#![cfg(all(feature = "server", feature = "client", feature = "tls"))]

use std::sync::Arc;

use woopsa::client::WoopsaClient;
use woopsa::object::WoopsaObject;
use woopsa::server::{AuthConfig, generate_self_signed_cert, serve_tls};
use woopsa::value::WoopsaValueType;

fn root() -> WoopsaObject {
    let mut root = WoopsaObject::root();
    let mut station = WoopsaObject::new("WeatherStation");
    station.add_property_const("Temperature", 24.2.into());
    root.add_item(Arc::new(station));
    root
}

async fn spawn_tls_server(auth: Option<AuthConfig>) -> String {
    let (key, cert) = generate_self_signed_cert("localhost").expect("self-signed cert");
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    drop(listener);

    let server_root = root();
    tokio::spawn(async move {
        if let Err(e) = serve_tls(server_root, addr, &key, &cert, auth).await {
            eprintln!("tls server error: {e}");
        }
    });

    format!("https://{addr}/woopsa")
}

/// Reqwest with relaxed certificate validation **for testing only**: the
/// connection is still TLS-encrypted; only the identity check is relaxed
/// because the certificate is self-signed. Production clients verify CAs.
fn test_http_client() -> reqwest::Client {
    reqwest::Client::builder()
        .danger_accept_invalid_certs(true)
        .build()
        .unwrap()
}

async fn wait_until_reachable(base: &str) -> reqwest::Response {
    for _ in 0..50 {
        if let Ok(response) = test_http_client().get(format!("{base}/meta")).send().await {
            return response;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    panic!("tls server never became reachable at {base}");
}

#[tokio::test]
async fn rejects_unauthenticated_requests_with_401() {
    let base = spawn_tls_server(Some(AuthConfig::credentials("woopsa", "secret"))).await;
    let response = wait_until_reachable(&base).await;

    assert_eq!(response.status().as_u16(), 401);
    let challenge = response
        .headers()
        .get("www-authenticate")
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_string();
    assert!(
        challenge.starts_with("Basic realm="),
        "unexpected challenge: {challenge}"
    );
}

#[tokio::test]
async fn authenticated_read_over_tls_and_rejection_of_wrong_password() {
    let base = spawn_tls_server(Some(AuthConfig::credentials("woopsa", "secret"))).await;

    // Build clients sharing the trust-relaxed http handle (test-only path:
    // swap the transport the same way the CTT does for self-signed setups).
    let client_ok = WoopsaClient::new(&base)
        .unwrap()
        .with_credentials("woopsa", "secret")
        .unwrap()
        .with_request_timeout(std::time::Duration::from_secs(10))
        .replace_http(test_http_client());

    // reachability loop: the 401 answers above only appear once the TLS
    // listener is up; the reads need the same patience.
    let mut meta = None;
    for _ in 0..50 {
        match client_ok.meta("WeatherStation").await {
            Ok(m) => {
                meta = Some(m);
                break;
            }
            Err(_) => tokio::time::sleep(std::time::Duration::from_millis(100)).await,
        }
    }
    let meta = meta.expect("authenticated meta never succeeded");
    assert_eq!(meta["Name"], "WeatherStation");

    // full read over TLS with correct credentials
    let temperature = client_ok
        .read("WeatherStation/Temperature")
        .await
        .expect("authenticated read");
    assert_eq!(temperature.value_type(), WoopsaValueType::Real);
    assert!((temperature.as_f64().unwrap() - 24.2).abs() < 1e-9);

    // wrong password must be rejected with 401 (surfacing as Other)
    let client_bad = WoopsaClient::new(&base)
        .unwrap()
        .with_credentials("woopsa", "wrong")
        .unwrap()
        .replace_http(test_http_client());
    let rejected = client_bad
        .read("WeatherStation/Temperature")
        .await
        .expect_err("wrong password must be rejected");
    assert!(rejected.to_string().contains("Unauthorized"));
}

#[tokio::test]
async fn tls_without_auth_serves_openly() {
    let base = spawn_tls_server(None).await;

    let client = WoopsaClient::new(&base)
        .unwrap()
        .replace_http(test_http_client());

    let mut ok = false;
    for _ in 0..50 {
        if client.read("WeatherStation/Temperature").await.is_ok() {
            ok = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert!(ok, "open TLS server never served a read");
}
