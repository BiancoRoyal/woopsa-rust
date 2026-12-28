# woopsa-rust

[![Crates.io version](https://img.shields.io/crates/v/woopsa.svg)](https://crates.io/crates/woopsa)
[![Docs](https://docs.rs/woopsa/badge.svg)](https://docs.rs/woopsa/)
[![CI](https://github.com/BiancoRoyal/woopsa-rust/actions/workflows/ci.yml/badge.svg)](https://github.com/BiancoRoyal/woopsa-rust/actions/workflows/ci.yml)

A pure Rust implementation of the [WOOPSA](https://woopsa.org) protocol —
*Web Object-Oriented Protocol for Software and Automation* — implementing
**specification v1.2.1** completely, including the native extensions
(SubscriptionService publish/subscribe and MultiRequest batching).

<img src="./assets/Logos/PNG/Black/WoopsaLogo.png" width="320">

WOOPSA publishes an application's object model over plain HTTP and JSON: four
verbs (`meta`, `read`, `write`, `invoke`), ten value types, and two native
extensions. It is fully RESTful — you can explore a WOOPSA server with your
browser.

## The Rust answer to "but WOOPSA needs inheritance!"

The reference implementations model `IWoopsaElement → IWoopsaContainer →
IWoopsaObject` with class inheritance and `Owner` back-references. On the wire,
however, only flat JSON exists and only objects are ever instantiated. This
crate collapses that hierarchy into **one trait** — no inheritance, no
parent pointers; paths resolve top-down from the root:

```rust
use woopsa::object::WoopsaObject;
use woopsa::value::{WoopsaValue, WoopsaValueType};
use std::sync::{Arc, Mutex};

let counter = Arc::new(Mutex::new(0i64));
let read = Arc::clone(&counter);
let write = Arc::clone(&counter);

let mut root = WoopsaObject::root();
let mut device = WoopsaObject::new("MyDevice");
device.add_property(
    "Count",
    WoopsaValueType::Integer,
    Box::new(move || (*read.lock().unwrap()).into()),
    Box::new(move |v| { *write.lock().unwrap() = v.as_i64()?; Ok(v) }),
);
root.add_item(Arc::new(device));
```

## Feature flags

| Feature  | Default | Brings                              |
|----------|---------|-------------------------------------|
| `server` | off     | axum-based WOOPSA server, subscriptions, multi-request |
| `client` | off     | reqwest-based async client          |
| `tls`    | off     | HTTPS serving (rustls), self-signed certificate helper — implies `server` |
| —        | ✓       | protocol core: types, values, paths, links, JSON envelopes |

## Security: HTTP Basic Auth & TLS

Protect a server with HTTP Basic authentication, as in the C# reference, and
serve it over HTTPS (feature `tls`):

```rust,no_run
use woopsa::object::WoopsaObject;
use woopsa::server::{AuthConfig, SubscriptionConfig, build_router, serve_tls};

# async fn go() -> Result<(), Box<dyn std::error::Error>> {
let root = WoopsaObject::root();
// … build your tree …
let (_state, router) = build_router(root, SubscriptionConfig::default(), true, true);
let router = AuthConfig::credentials("operator", "secret").protect(router);

let listener = tokio::net::TcpListener::bind("0.0.0.0:8443").await?;
let key = std::fs::read("server.key")?;
let certificate_chain = std::fs::read("server.pem")?;
serve_tls(listener, router, &key, &certificate_chain).await?;
# Ok(())
# }
```

`AuthConfig::check` takes a closure for several users or your own password
store. Basic credentials are readable on the wire, so use them only with HTTPS
or in a trusted network. `axum::serve` behind a reverse proxy that terminates
TLS works as well.

The client always verifies certificates. For a private CA or a self-signed
certificate (`generate_self_signed_cert`), hand it over explicitly:

```rust,no_run
use woopsa::client::WoopsaClient;

# async fn go() -> Result<(), Box<dyn std::error::Error>> {
let client = WoopsaClient::new("https://plant.example:8443/woopsa")?
    .with_credentials("operator", "secret")?
    .with_root_certificate(&std::fs::read("ca.pem")?)?;
let value = client.read("WeatherStation/Temperature").await?;
# let _ = value;
# Ok(())
# }
```

Try it: `WOOPSA_USER=operator WOOPSA_PASS=secret WOOPSA_CA_FILE=ca.pem cargo run
--example weather_station --features tls` writes its certificate to `ca.pem`.

## Quickstart (server)

```toml
[dependencies]
woopsa = { version = "0.3", features = ["server"] }
```

```rust,no_run
use woopsa::object::WoopsaObject;
use woopsa::server::{build_router, SubscriptionConfig};

# async fn go() -> Result<(), Box<dyn std::error::Error>> {
let mut root = WoopsaObject::root();
// … build your tree …
let (state, router) = build_router(root, SubscriptionConfig::default(), true, true);
let listener = tokio::net::TcpListener::bind("0.0.0.0:8081").await?;
axum::serve(listener, router).await?;
# Ok(())
# }
```

Try the full example (a weather station, mirroring the C# demo):
`cargo run --example weather_station --features server` — then open:

- `http://localhost:8081/woopsa/meta` — the object structure
- `http://localhost:8081/woopsa/read/WeatherStation/Temperature`
- `http://localhost:8081/woopsa/write/WeatherStation/Thermostat/SetPoint` (POST)
- `http://localhost:8081/woopsa/invoke/MultiRequest` (POST, batched verbs)

## Quickstart (client)

```rust
use woopsa::client::WoopsaClient;

# async fn go() -> Result<(), woopsa::WoopsaError> {
let client = WoopsaClient::new("http://localhost:8081/woopsa")?;
let temperature = client.read("WeatherStation/Temperature").await?;
println!("{}", temperature.as_text());
# Ok(())
# }
```

Subscriptions reconnect on their own when the connection breaks or the server
restarts. If notifications may be missing, `wait_notifications` says so once:

```rust,no_run
use std::time::Duration;
use woopsa::WoopsaError;
use woopsa::client::{SubscriptionChannel, WoopsaClient};

# async fn go(client: WoopsaClient) -> Result<(), WoopsaError> {
let mut channel = SubscriptionChannel::create(&client, 1000).await?;
let interval = Duration::from_millis(100);
channel.register("/WeatherStation/Temperature", interval, interval).await?;
loop {
    match channel.wait_notifications().await {
        Ok(batch) => println!("{batch:?}"),
        Err(WoopsaError::NotificationsLost(why)) => eprintln!("gap: {why}"),
        Err(error) => return Err(error),
    }
}
# }
```

## Protocol coverage

- **Verbs**: `meta`, `read`, `write`, `invoke` (`GET`/`POST`, form-urlencoded
  bodies, `Cache-Control: no-cache, no-store` responses)
- **Value types**: all ten (`Null` … `ResourceUrl`), encoded as specified
- **Errors**: `WoopsaNotFoundException` → HTTP 404,
  `WoopsaInvalidOperationException` → HTTP 400, `WoopsaException` → HTTP 500,
  JSON body `{"Error":true,"Message":…,"Type":…}`, message in the status line
- **SubscriptionService**: channels, subscriptions with monitor/publish
  intervals, immediate initial-value notification, notification-id
  acknowledge (`LastNotificationId`, `0` acknowledges overflow), queue
  overflow reporting (`WoopsaNotificationsLostException`), channel lifetime
- **MultiRequest**: batched verbs with per-request embedded results and errors

## Interoperability

`tests/conformance/spec_v1_2_1.rs` checks the specification clause by clause.
The crate exchanges data with the C# and JavaScript reference implementations;
the few places where a reference deviates from the specification are listed in
[docs/COMPATIBILITY.md](docs/COMPATIBILITY.md).

## Roadmap

The version line targets **spec conformance**: a `woopsa` release `1.2.x`
implements WOOPSA specification v1.2.x completely (every normative clause,
including both native extensions, authenticated and unauthenticated operation).

- **0.3** (released) — conformance test suite, compliance test tool, checks
  against the C# and JavaScript reference servers
- **1.2.1** (next) — authentication, TLS, reconnecting client, a test for every
  normative clause, and the feature `machinery` with the information models of
  OPC UA for Machinery

See [docs/ROADMAP-v1.2.x.md](docs/ROADMAP-v1.2.x.md) for the steps.

## Contributing

See [CONTRIBUTING.md](CONTRIBUTING.md) — in short: branch from `master`,
Conventional Commits, and `cargo fmt`, `cargo clippy --all-features
--all-targets -- -D warnings`, `cargo test --all-features` green before you
push. Protocol changes should be reflected in `woopsa-ctt` and
[`docs/COMPATIBILITY.md`](docs/COMPATIBILITY.md).

## Authors

[Klaus Landsdorf (biancode)](https://github.com/biancode)

## License

[MPL-2.0](LICENSE)
