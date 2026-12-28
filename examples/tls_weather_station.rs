//! Secure weather station demo: TLS + HTTP Basic Auth (features `server`, `tls`).
//!
//! The same weather-station model as `weather_station.rs`, served over HTTPS
//! with a self-signed certificate (generated on the fly via
//! `woopsa::server::generate_self_signed_cert`) and protected by HTTP Basic
//! Auth:
//!
//! ```text
//! cargo run --example tls_weather_station --features server,tls [-- <port>]
//! ```
//!
//! Then try (curl needs `-k` because the certificate is self-signed):
//!
//! ```text
//! curl -k https://localhost:8443/woopsa/meta                     # 401 + WWW-Authenticate
//! curl -k -u woopsa:secret https://localhost:8443/woopsa/read/WeatherStation/Temperature
//! curl -k -u woopsa:secret https://localhost:8443/woopsa/write/WeatherStation/IsRaining -d value=true
//! ```
//!
//! In production, terminate TLS with a real certificate (Let's Encrypt etc.)
//! or a reverse proxy, and keep the auth layer enabled.

use std::sync::{Arc, Mutex};

use woopsa::node::ArgumentInfo;
use woopsa::object::WoopsaObject;
use woopsa::server::{AuthConfig, generate_self_signed_cert, serve_tls};
use woopsa::value::WoopsaValueType;

#[derive(Debug, Clone)]
struct WeatherStation {
    is_raining: bool,
    altitude: i64,
    city: String,
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let station = Arc::new(Mutex::new(WeatherStation {
        is_raining: false,
        altitude: 430,
        city: String::from("Geneva"),
    }));

    let mut root = WoopsaObject::root();
    let mut weather = WoopsaObject::new("WeatherStation");

    weather.add_property_readonly(
        "Temperature",
        WoopsaValueType::Real,
        Box::new(|| 24.2.into()),
    );

    let r = Arc::clone(&station);
    let w = Arc::clone(&station);
    weather.add_property(
        "IsRaining",
        WoopsaValueType::Logical,
        Box::new(move || r.lock().unwrap().is_raining.into()),
        Box::new(move |v| {
            w.lock().unwrap().is_raining = v.as_logical()?;
            Ok(v)
        }),
    );

    let r = Arc::clone(&station);
    let w = Arc::clone(&station);
    weather.add_property(
        "Altitude",
        WoopsaValueType::Integer,
        Box::new(move || r.lock().unwrap().altitude.into()),
        Box::new(move |v| {
            w.lock().unwrap().altitude = v.as_i64()?;
            Ok(v)
        }),
    );

    let r = Arc::clone(&station);
    let w = Arc::clone(&station);
    weather.add_property(
        "City",
        WoopsaValueType::Text,
        Box::new(move || r.lock().unwrap().city.clone().into()),
        Box::new(move |v| {
            w.lock().unwrap().city = v.as_text().to_string();
            Ok(v)
        }),
    );

    weather.add_method(
        "GetWeatherAtDate",
        WoopsaValueType::Text,
        vec![ArgumentInfo {
            name: "date".into(),
            value_type: WoopsaValueType::Text,
        }],
        Arc::new(|args| {
            let _ = args;
            Ok("sunny".into())
        }),
    );

    root.add_item(Arc::new(weather));

    let port: u16 = std::env::args()
        .nth(1)
        .and_then(|p| p.parse().ok())
        .unwrap_or(8443);
    let addr = std::net::SocketAddr::from(([127, 0, 0, 1], port));

    println!("Generating self-signed certificate for localhost …");
    let (key, cert) = generate_self_signed_cert("localhost")?;

    println!("Woopsa TLS server listening on https://{addr}");
    println!("Authentication: Basic realm=\"WoopsaDemoServer\" — user 'woopsa', password 'secret'");
    println!("Try:");
    println!("  curl -k https://localhost:{port}/woopsa/meta   # 401 + WWW-Authenticate");
    println!(
        "  curl -k -u woopsa:secret https://localhost:{port}/woopsa/read/WeatherStation/Temperature"
    );

    let auth = AuthConfig::credentials("woopsa", "secret").with_realm("WoopsaDemoServer");
    let runtime = tokio::runtime::Runtime::new()?;
    runtime.block_on(serve_tls(root, addr, &key, &cert, Some(auth)))
}
