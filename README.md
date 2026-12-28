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

Wire-level security follows the C# reference model:

**Server-side authentication** — reject requests with `401 Unauthorized` and a
`WWW-Authenticate: Basic realm="…"` challenge:

```rust,no_run
# #[cfg(feature = "server")] {
use woopsa::object::WoopsaObject;
use woopsa::server::{build_router_with_auth, AuthConfig, SubscriptionConfig};

let root = WoopsaObject::root();
// … build your tree …
let (state, router) = build_router_with_auth(
    root,
    SubscriptionConfig::default(),
    true,
    true,
    Some(AuthConfig::credentials("user", "password")),
);
# }
```

**HTTPS** (feature `tls`) — serve the same router over TLS, either with your
own PEM key/certificate pair or a generated self-signed one for internal and
test deployments:

```rust,no_run
# #[cfg(feature = "server")] {
# async fn go() -> Result<(), Box<dyn std::error::Error>> {
use woopsa::object::WoopsaObject;
use woopsa::server::{generate_self_signed_cert, serve_tls, AuthConfig};

let root = WoopsaObject::root();
// … build your tree …
let (key, cert) = generate_self_signed_cert("localhost")?;
serve_tls(
    root,
    "127.0.0.1:8443".parse()?,
    &key,
    &cert,
    Some(AuthConfig::credentials("user", "password")),
).await?;
# Ok(())
# } }
```

**Client-side credentials** — like `WoopsaClient.Username/.Password` in the
C# reference:

```rust,no_run
# #[cfg(feature = "client")] {
# async fn go() -> Result<(), woopsa::WoopsaError> {
use woopsa::client::WoopsaClient;

let client = WoopsaClient::new("https://localhost:8443/woopsa")?
    .with_credentials("user", "password")?;
let value = client.read("WeatherStation/Temperature").await?;
# let _ = value;
# Ok(())
# } }
```

A complete example combining both — TLS with an on-the-fly self-signed
certificate plus Basic Auth — ships as
`cargo run --example tls_weather_station --features server,tls`.

For production, terminate TLS with a real certificate (Let's Encrypt, or a
reverse proxy) and keep authentication enabled; see
[`docs/COMPATIBILITY.md`](docs/COMPATIBILITY.md) for how the references compare.

## Quickstart (server)

```toml
[dependencies]
woopsa = { version = "0.2", features = ["server"] }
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

## Protocol coverage

- **Verbs**: `meta`, `read`, `write`, `invoke` (`GET`/`POST`, form-urlencoded
  bodies, `Cache-Control: no-cache, no-store` responses)
- **Value types**: all ten (`Null` … `ResourceUrl`), quoted/raw JSON encoding
  exactly matching the C# reference (`WoopsaFormat.cs`)
- **Errors**: `WoopsaNotFoundException` → HTTP 404,
  `WoopsaInvalidOperationException` → HTTP 400, `WoopsaException` → HTTP 500,
  JSON body `{"Error":true,"Message":…,"Type":…}`
- **SubscriptionService**: channels, subscriptions with monitor/publish
  intervals, immediate initial-value notification, notification-id
  acknowledge (`LastNotificationId`, `0` acknowledges overflow), queue
  overflow reporting (`WoopsaNotificationsLostException`), channel lifetime
- **MultiRequest**: batched verbs with per-request embedded results and errors

## Interoperability

The wire format is byte-compatible with the C# and JavaScript reference
implementations (field order, envelope shapes, notification batches). The
regression tests assert the exact JSON layout of the reference.

## Roadmap

The version line targets **spec conformance**: a `woopsa` release `1.2.x`
implements WOOPSA specification v1.2.x completely (every normative clause,
including both native extensions, authenticated and unauthenticated operation).

- **v0.3** — conformance completion: spec-section test suite, CTT
  (compliance test tool), interop harness against the C#/JS reference servers,
  interop fixes (negative TimeSpan, JS default intervals)
- **v0.4** — HTTP Basic Auth + TLS + client resilience (timeouts, reconnect)
- **v0.5** — ergonomics: `woopsa-derive` proc-macro (compile-time struct
  exposure), blocking client, subscribe-callback API
- **v1.0** — production hardening: soak tests, tracing, benchmarks, stable API
- **v1.2.0/v1.2.1** — full spec-parity release with a formal compatibility
  matrix (`docs/COMPATIBILITY.md`); afterwards maintenance mode

See [docs/ROADMAP-v1.2.x.md](docs/ROADMAP-v1.2.x.md) for the complete plan
with acceptance criteria per milestone.

## Contributing

See [CONTRIBUTING.md](CONTRIBUTING.md) — in short: branch from `develop`,
Conventional Commits, and `cargo fmt`, `cargo clippy --all-features
--all-targets -- -D warnings`, `cargo test --all-features` green before you
push. Protocol changes should be reflected in `woopsa-ctt` and
[`docs/COMPATIBILITY.md`](docs/COMPATIBILITY.md).

## Authors

[Klaus Landsdorf (biancode)](https://github.com/biancode)

## License

[MPL-2.0](LICENSE)
