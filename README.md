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
| `machinery` | off  | machines as in OPC UA for Machinery: jobs, process values, energy, results — combine with `server` or `client` |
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
or in a trusted network. `serve_http` behind a reverse proxy that terminates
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
woopsa = { version = "1.2", features = ["server"] }
```

```rust,no_run
use woopsa::object::WoopsaObject;
use woopsa::server::{SubscriptionConfig, build_router, serve_http};

# async fn go() -> Result<(), Box<dyn std::error::Error>> {
let mut root = WoopsaObject::root();
// … build your tree …
let (state, router) = build_router(root, SubscriptionConfig::default(), true, true);
let listener = tokio::net::TcpListener::bind("0.0.0.0:8081").await?;
serve_http(listener, router).await?;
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
        // A value is `Null` when its property cannot be read.
        Ok(batch) => println!("{batch:?}"),
        Err(WoopsaError::NotificationsLost(why)) => eprintln!("gap: {why}"),
        Err(error) => return Err(error),
    }
}
# }
```

## Misbehaving clients and slow getters

The server is meant to run for months next to a machine, so one client or one
slow getter must not stop the others:

| Limit | Default | Changed by |
|---|---|---|
| Subscription channels | 10 000 | `SubscriptionConfig::max_channels` |
| Subscriptions | 100 000 | `SubscriptionConfig::max_subscriptions` |
| Memory for queued values | 256 MiB, then values are dropped and reported as lost | `SubscriptionConfig::max_memory` |
| … of one channel | 32 MiB | `SubscriptionConfig::max_channel_memory` |
| Request body | 2 MB, received within 60 s | |
| Answer of a `MultiRequest` | 16 MiB, later requests are not executed | |
| Clients that send no complete request, or read no answer | closed after 30 s, or 60 s | use `serve_http` or `serve_tls` |
| Levels of a `JsonData` property | written 100, read 120 | |
| Comment of a command for a job order | the first 1 KiB is kept | |
| Client: time per request | 60 s | `WoopsaClient::with_request_timeout` |
| Client: size of an answer | 64 MiB | `WoopsaClient::with_max_response_size`, at least 17 MiB for subscriptions |

- Dropping the future of `serve_http` or `serve_tls`, for example in `select!`
  with `tokio::signal::ctrl_c()`, stops the server and closes all connections.
  After that, no command is begun any more, not even the rest of a
  `MultiRequest`. One that is running just then is completed, but the client does
  not get the answer.
- The same holds when a client gives up or disconnects: what has not begun by
  then is not executed.
- A subscriber receives `Null` when a getter fails or panics, and the value once
  it can be read again. A getter that hangs reports nothing, so give device
  access a timeout.

- Getters, setters and methods may block; they run on threads of their own.
  tokio provides 512 of them, and subscriptions use at most 256. A getter that
  never returns occupies its thread for good, so give device access a timeout.
  To end a program in spite of it, use `Runtime::shutdown_timeout`.
  If more than 256 subscribed getters hang at the same time, all notifications
  wait until one of them returns.
- Waiting clients need no thread.
- Browsers may only write and invoke from pages of the same origin. Allow others
  with `allow_origins(router, ["https://hmi.example"])`. A reverse proxy must
  forward the original `Host` header, or its public address must be listed.
- Without authentication, anyone who reaches the server can operate the machine.
  Use `AuthConfig` unless the network is closed.
- Without `AuthConfig`, pages of the server itself may only write and invoke if
  it is reached by an address or a local name (`press`, `press.local`,
  `.internal`, `.home.arpa`). Any website could let its own public name point to
  the server (DNS rebinding), so list such names with `allow_origins`.
- A page of the same host may write over HTTPS although it was loaded over plain
  HTTP. Do not serve pages over HTTP next to it.
- The server speaks HTTP/1.1.
- The number of connections is not limited; the operating system or a reverse
  proxy has to do that. When they are used up, those that exist go on; new ones
  are accepted again when the silent ones have been closed after 30 s.
- Every subscription costs processor time, at most 200 readings per second. Lower
  `SubscriptionConfig::max_subscriptions` if clients are not trusted.
- The client never follows redirects, because they could lead a write command
  or the credentials to another server.
- The client uses the proxy that the environment names (`HTTP_PROXY` and others).
  Over plain HTTP that proxy sees commands and credentials;
  `WoopsaClient::without_proxy` connects directly.
- The client evaluates answers above 64 KiB on a thread of its own, so they do
  not hold up other tasks.
- Parsed JSON needs up to 60 times the memory of its text. Lower
  `with_max_response_size` for servers that are not trusted.

## Machines as in OPC UA for Machinery

The feature `machinery` describes a machine with the names, fields, methods,
states and return codes of the OPC UA companion specifications: ISA-95 job
orders and their responses, process values, energy and results.

```rust,no_run
# #[cfg(all(feature = "server", feature = "machinery"))]
# async fn go() -> Result<(), Box<dyn std::error::Error>> {
use std::sync::Arc;
use woopsa::WoopsaObject;
use woopsa::machinery::{Identification, JobManagement, Machine, machines};

let jobs = Arc::new(JobManagement::default()); // the machine takes its orders from here
let press = Machine::new("Press", &Identification::default())?.with_jobs(jobs.clone());
let mut root = WoopsaObject::root();
root.add_item(Arc::new(machines([press])));
woopsa::server::serve(root, "127.0.0.1:8080".parse()?).await?;
# Ok(())
# }
```

`MachineClient` is the other side. Two examples show a complete job, from the
order to the acknowledged result:

```text
cargo run --example machinery_server --features server,machinery
cargo run --example machinery_client --features client,machinery
```

A third one works off ten orders for wooden products, from a dowel without any
details to a log house with 400 kinds of material, and checks every answer:

```text
cargo run --example woodworking --features server,client,machinery
```

This is the same information over WOOPSA, not an OPC UA server: OPC UA clients
cannot connect to it. What is covered and what is not is listed in
[docs/COMPATIBILITY.md](docs/COMPATIBILITY.md#machines).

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

- **1.2.1** — authentication, TLS, reconnecting client, a test for every
  normative clause, and the feature `machinery` with the information models of
  OPC UA for Machinery. [CHANGELOG.md](CHANGELOG.md) lists what changes for
  users of 0.3.
- **1.3 and later** — a derive macro, a blocking client, tracing, benchmarks

See [docs/ROADMAP-v1.2.x.md](docs/ROADMAP-v1.2.x.md).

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
