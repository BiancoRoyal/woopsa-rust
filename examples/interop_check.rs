// Interop check: Rust client (woopsa crate) against a live C# reference
// demo server (WeatherStation from the reference `WoopsaDemoServer`).
//
// Not part of CI — it requires an external server. Run manually:
//
//   # terminal 1 — C# reference server on port 8899
//   # terminal 2:
//   WOOPSA_URL=http://127.0.0.1:8899/woopsa \
//     cargo run --example interop_check --features server,client
//
// WOOPSA_USER and WOOPSA_PASS add HTTP Basic authentication.

use std::collections::HashMap;

use woopsa::WoopsaError;
use woopsa::client::{SubscriptionChannel, WoopsaClient};
use woopsa::value::{WoopsaValue, WoopsaValueType};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let base =
        std::env::var("WOOPSA_URL").unwrap_or_else(|_| "http://127.0.0.1:8899/woopsa".into());
    let mut client = WoopsaClient::new(&base)?;
    if let Ok(user) = std::env::var("WOOPSA_USER") {
        let denied = client.read("/Temperature").await;
        assert!(
            matches!(denied, Err(WoopsaError::Unauthorized(_))),
            "{denied:?}"
        );
        client = client.with_credentials(&user, &std::env::var("WOOPSA_PASS")?)?;
        println!("access without credentials denied, continuing as {user}");
    }
    println!("Connecting to {base} …");

    // 1. meta — the C# demo root exposes WeatherStation
    let meta = client.meta("").await?;
    println!("meta WeatherStation: {meta}");
    assert_eq!(meta["Name"], "WeatherStation"); // adapter exposes type name as root name
    let property_names: Vec<&str> = meta["Properties"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["Name"].as_str().unwrap())
        .collect();
    println!("properties: {property_names:?}");
    assert!(property_names.contains(&"Temperature"));

    // 2. read — Temperature is Real 24.2 on the C# demo server
    let temperature = client.read("/Temperature").await?;
    println!(
        "Temperature: {} ({})",
        temperature.as_text(),
        temperature.value_type()
    );
    assert_eq!(temperature.value_type(), WoopsaValueType::Real);
    assert!((temperature.as_f64()? - 24.2).abs() < 1e-9);

    // 3. nested read
    let set_point = client.read("/Thermostat/SetPoint").await?;
    println!("Thermostat/SetPoint: {}", set_point.as_text());
    assert_eq!(set_point.value_type(), WoopsaValueType::Real);

    // 4. write + read back — proves the write reaches the C# model
    let applied = client.write("/Thermostat/SetPoint", &22.5.into()).await?;
    println!("wrote SetPoint: {}", applied.as_text());
    assert!((applied.as_f64()? - 22.5).abs() < 1e-9);
    let read_back = client.read("/Thermostat/SetPoint").await?;
    assert!(
        (read_back.as_f64()? - 22.5).abs() < 1e-9,
        "write did not stick on the C# server"
    );

    // 5. invoke — GetWeatherAtDate(date) -> Text
    let mut args = HashMap::new();
    args.insert(
        "date".to_string(),
        WoopsaValue::new_unchecked("2024-03-04T12:00:00Z", WoopsaValueType::DateTime),
    );
    let weather = client.invoke("/GetWeatherAtDate", &args).await?;
    println!("GetWeatherAtDate -> {}", weather.as_text());
    assert_eq!(weather.value_type(), WoopsaValueType::Text);

    // 6. MultiRequest through the C# server's own extension
    let requests = serde_json::json!([
        {"Id": 1, "Verb": "read", "Path": "/Temperature"},
        {"Id": 2, "Verb": "read", "Path": "/City"},
    ]);
    let results = client.multi_request(requests).await?;
    println!("multi-request results: {results:?}");
    assert_eq!(
        results[0]["Result"]["Value"],
        serde_json::json!(24.2),
        "multi-request read of Temperature must be 24.2"
    );
    assert_eq!(results[1]["Result"]["Value"], "Geneva");

    // 7. Subscription against the C# SubscriptionService
    let mut channel = SubscriptionChannel::create(&client, 10).await?;
    println!("subscription channel created");
    channel
        .register(
            "/Thermostat/SetPoint",
            std::time::Duration::from_millis(20),
            std::time::Duration::from_millis(20),
        )
        .await?;
    let batch = channel.wait_notifications().await?;
    println!("initial notification: {batch:?}");
    assert!(!batch.is_empty(), "C# server must send the initial value");

    // change the value → expect a follow-up notification
    client.write("/Thermostat/SetPoint", &25.0.into()).await?;
    let batch = channel.wait_notifications().await?;
    println!("change notification: {batch:?}");
    // Compare as f64: the C# server serializes 25.0 as JSON number "25"
    // (no trailing .0), so a structural json!(25.0) comparison would fail.
    assert!(
        batch
            .iter()
            .any(|n| n["Value"]["Value"].as_f64() == Some(25.0)),
        "expected a 25.0 notification after the write"
    );

    // 8. Characters outside ASCII, as a value and within JSON
    for city in ["Zürich & Genève", "21 °C, 5 m³, 日本, 🦀"] {
        client.write("/City", &city.into()).await?;
        assert_eq!(client.read("/City").await?.as_text(), city);
    }
    let requests = serde_json::json!([{"Id": 1, "Verb": "write", "Path": "/City", "Value": "Tür"}]);
    client.multi_request(requests).await?;
    assert_eq!(client.read("/City").await?.as_text(), "Tür");
    client.write("/City", &"Geneva".into()).await?;
    println!("characters outside ASCII came back the same");

    println!("\nALL INTEROP CHECKS PASSED — Rust client ↔ C# reference server");
    Ok(())
}
