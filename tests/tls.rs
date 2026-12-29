//! HTTPS with real certificates; the client always verifies them.

use std::time::Duration;

use rcgen::{BasicConstraints, CertificateParams, IsCa, Issuer, KeyPair, date_time_ymd};
use woopsa::WoopsaError;
use woopsa::client::{SubscriptionChannel, WoopsaClient};
use woopsa::object::WoopsaObject;
use woopsa::server::{
    AuthConfig, SubscriptionConfig, build_router, generate_self_signed_cert, serve_tls,
};

/// Serves on 127.0.0.1 and returns the port.
async fn serve(key: String, chain: String) -> u16 {
    let mut root = WoopsaObject::root();
    root.add_property_const("Text", "Zürich 日本".into());
    let (_state, router) = build_router(root, SubscriptionConfig::default(), true, true);
    let router = AuthConfig::credentials("woopsa", "secret").protect(router);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        serve_tls(listener, router, key.as_bytes(), chain.as_bytes())
            .await
            .unwrap();
    });
    port
}

fn client(port: u16, root: &str) -> WoopsaClient {
    WoopsaClient::new(format!("https://127.0.0.1:{port}/woopsa"))
        .unwrap()
        .with_credentials("woopsa", "secret")
        .unwrap()
        .with_root_certificate(root.as_bytes())
        .unwrap()
}

struct Ca {
    issuer: Issuer<'static, KeyPair>,
    certificate: rcgen::Certificate,
}

impl Ca {
    fn new() -> Self {
        let mut params = CertificateParams::new(vec![]).unwrap();
        params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        let key = KeyPair::generate().unwrap();
        let certificate = params.self_signed(&key).unwrap();
        let issuer = Issuer::new(params, key);
        Ca {
            issuer,
            certificate,
        }
    }

    /// Key and certificate of a server called `name`, valid until `year`.
    fn issue(&self, name: &str, year: i32) -> (String, String) {
        let mut params = CertificateParams::new(vec![name.to_string()]).unwrap();
        params.not_before = date_time_ymd(2020, 1, 1);
        params.not_after = date_time_ymd(year, 1, 1);
        let key = KeyPair::generate().unwrap();
        let certificate = params.signed_by(&key, &self.issuer);
        (key.serialize_pem(), certificate.unwrap().pem())
    }
}

/// The connection must fail because of the certificate, for the given reason.
async fn assert_rejected(client: WoopsaClient, reason: &str) {
    match client.read("/Text").await {
        Err(WoopsaError::Connection(message)) => {
            assert!(message.contains(reason), "{message}");
        }
        other => panic!("expected a connection error, got {other:?}"),
    }
}

#[tokio::test]
async fn data_flows_over_tls_with_a_private_ca() {
    let ca = Ca::new();
    let (key, certificate) = ca.issue("127.0.0.1", 2100);
    let port = serve(key, certificate).await;
    let client = client(port, &ca.certificate.pem());
    assert_eq!(client.read("/Text").await.unwrap().as_text(), "Zürich 日本");

    let ms = Duration::from_millis;
    let mut channel = SubscriptionChannel::create(&client, 10).await.unwrap();
    channel.register("/Text", ms(10), ms(10)).await.unwrap();
    let batch = channel.wait_notifications().await.unwrap();
    assert_eq!(batch[0]["Value"]["Value"], "Zürich 日本");

    // Encryption does not replace the credentials.
    let anonymous = WoopsaClient::new(format!("https://127.0.0.1:{port}/woopsa"))
        .unwrap()
        .with_root_certificate(ca.certificate.pem().as_bytes())
        .unwrap();
    let denied = anonymous.read("/Text").await;
    assert!(matches!(denied, Err(WoopsaError::Unauthorized(_))));
}

#[tokio::test]
async fn a_self_signed_certificate_works_when_trusted() {
    let (key, certificate) = generate_self_signed_cert(&["localhost", "127.0.0.1"]).unwrap();
    let port = serve(key, certificate.clone()).await;
    assert!(client(port, &certificate).read("/Text").await.is_ok());

    let untrusting = WoopsaClient::new(format!("https://127.0.0.1:{port}/woopsa")).unwrap();
    assert!(matches!(
        untrusting.read("/Text").await,
        Err(WoopsaError::Connection(_))
    ));
}

#[tokio::test]
async fn wrong_certificates_are_rejected() {
    let ca = Ca::new();
    let root = ca.certificate.pem();

    let (key, certificate) = ca.issue("127.0.0.1", 2100);
    let port = serve(key, certificate).await;
    assert_rejected(client(port, &Ca::new().certificate.pem()), "certificate").await;

    let (key, certificate) = ca.issue("other.example", 2100);
    let port = serve(key, certificate).await;
    assert_rejected(client(port, &root), "not valid for name").await;

    let (key, certificate) = ca.issue("127.0.0.1", 2021);
    let port = serve(key, certificate).await;
    assert_rejected(client(port, &root), "expired").await;
}

#[tokio::test]
async fn plain_http_is_not_answered_on_the_tls_port() {
    let (key, certificate) = generate_self_signed_cert(&["127.0.0.1"]).unwrap();
    let port = serve(key, certificate).await;
    let plain = WoopsaClient::new(format!("http://127.0.0.1:{port}/woopsa")).unwrap();
    assert!(plain.read("/Text").await.is_err());
}

#[tokio::test]
async fn unusable_pem_data_is_reported() {
    let (key, certificate) = generate_self_signed_cert(&["127.0.0.1"]).unwrap();
    let (other_key, _) = generate_self_signed_cert(&["127.0.0.1"]).unwrap();
    for (key, chain) in [
        ("", certificate.as_str()),
        (key.as_str(), ""),
        (key.as_str(), "no certificate"),
        (other_key.as_str(), certificate.as_str()),
    ] {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let router = axum::Router::new();
        let served = serve_tls(listener, router, key.as_bytes(), chain.as_bytes());
        let error = tokio::time::timeout(Duration::from_secs(5), served).await;
        let kind = error.expect("must fail at once").unwrap_err().kind();
        assert_eq!(kind, std::io::ErrorKind::InvalidInput);
    }
    let client = WoopsaClient::new("https://localhost/woopsa").unwrap();
    assert!(client.with_root_certificate(b"nothing").is_err());
}
