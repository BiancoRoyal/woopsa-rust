//! Weather station demo server — the reference WOOPSA example, in Rust.
//!
//! Mirrors the C# `WoopsaDemoServer`: a plain `WeatherStation` struct (no
//! inheritance!) is exposed through WOOPSA: live temperature, writable
//! thermostat, and a method to invoke. Start it with:
//!
//! ```text
//! cargo run --example weather_station --features server
//! ```
//!
//! Then open in your browser:
//! - `http://localhost:8081/woopsa/meta` — object structure
//! - `http://localhost:8081/woopsa/read/WeatherStation/Temperature`
//!
//! `WOOPSA_USER` and `WOOPSA_PASS` require HTTP Basic authentication. With the
//! feature `tls`, `WOOPSA_CA_FILE=<file>` serves HTTPS with a self-signed
//! certificate, which is written to that file for the clients.

use std::sync::{Arc, Mutex};

use woopsa::node::ArgumentInfo;
use woopsa::object::WoopsaObject;
use woopsa::server::{AuthConfig, SubscriptionConfig, build_router};
use woopsa::value::{WoopsaValue, WoopsaValueType};

/// The application model — a plain Rust struct, no library types involved.
#[derive(Debug, Clone)]
struct WeatherStation {
    is_raining: bool,
    altitude: i64,
    sensitivity: f64,
    city: String,
    thermostat: Thermostat,
}

#[derive(Debug, Clone)]
struct Thermostat {
    set_point: f64,
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let station = Arc::new(Mutex::new(WeatherStation {
        is_raining: false,
        altitude: 430,
        sensitivity: 0.5,
        city: String::from("Geneva"),
        thermostat: Thermostat { set_point: 24.0 },
    }));

    // Wire the tree: a dynamic object composes the struct into WOOPSA via
    // accessor closures — the "reflection-free adapter".
    let mut root = WoopsaObject::root();
    let mut weather = WoopsaObject::new("WeatherStation");

    // Live property backed by a closure (value drifts so subscriptions see changes).
    weather.add_property_readonly(
        "Temperature",
        WoopsaValueType::Real,
        Box::new(|| {
            // Drift between 24.2 and 25.1 °C so subscriptions see changes.
            let drift = (std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| (d.as_millis() / 100) % 10)
                .unwrap_or(0)) as f64
                * 0.1;
            WoopsaValue::new_unchecked((24.2 + drift).to_string(), WoopsaValueType::Real)
        }),
    );

    // Struct-backed read/write properties via accessor closures.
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
        "Sensitivity",
        WoopsaValueType::Real,
        Box::new(move || r.lock().unwrap().sensitivity.into()),
        Box::new(move |v| {
            w.lock().unwrap().sensitivity = v.as_f64()?;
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

    // Nested object: the thermostat.
    let mut thermostat = WoopsaObject::new("Thermostat");
    let r = Arc::clone(&station);
    thermostat.add_property(
        "SetPoint",
        WoopsaValueType::Real,
        Box::new(move || r.lock().unwrap().thermostat.set_point.into()),
        {
            let w = Arc::clone(&station);
            Box::new(move |v: WoopsaValue| {
                let set_point = v.as_f64()?;
                w.lock().unwrap().thermostat.set_point = set_point;
                Ok(v)
            })
        },
    );
    weather.add_item(Arc::new(thermostat));

    // A method, as in the C# demo: GetWeatherAtDate(date) -> Text.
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

    // Port override via CLI argument; default 8081 (8080 is commonly taken by
    // dev tools like SSH tunnels or proxies).
    let port: u16 = std::env::args()
        .nth(1)
        .and_then(|p| p.parse().ok())
        .unwrap_or(8081);
    let addr = std::net::SocketAddr::from(([127, 0, 0, 1], port));
    let certificate_file = std::env::var_os("WOOPSA_CA_FILE");
    let scheme = if certificate_file.is_some() {
        "https"
    } else {
        "http"
    };
    println!("Woopsa server listening on {scheme}://{addr}");
    println!("Some examples of what you can do directly from your browser:");
    println!(" * View the object hierarchy of the root object:");
    println!("   {scheme}://localhost:{port}/woopsa/meta");
    println!(" * Read the value of a property:");
    println!("   {scheme}://localhost:{port}/woopsa/read/WeatherStation/Temperature");
    println!();

    let runtime = tokio::runtime::Runtime::new()?;
    runtime.block_on(async move {
        let (_state, mut router) = build_router(root, SubscriptionConfig::default(), true, true);
        if let Ok(user) = std::env::var("WOOPSA_USER") {
            router = AuthConfig::credentials(user, std::env::var("WOOPSA_PASS")?).protect(router);
        }
        let listener = tokio::net::TcpListener::bind(addr).await?;
        println!("Serving … press Ctrl+C to stop.");
        match certificate_file {
            None => woopsa::server::serve_http(listener, router).await?,
            #[cfg(feature = "tls")]
            Some(file) => {
                let names = ["localhost", "127.0.0.1"];
                let (key, certificate) = woopsa::server::generate_self_signed_cert(&names)?;
                std::fs::write(file, &certificate)?;
                woopsa::server::serve_tls(listener, router, key.as_bytes(), certificate.as_bytes())
                    .await?;
            }
            #[cfg(not(feature = "tls"))]
            Some(_) => return Err("WOOPSA_CA_FILE needs the feature `tls`".into()),
        }
        Ok::<(), Box<dyn std::error::Error>>(())
    })
}
